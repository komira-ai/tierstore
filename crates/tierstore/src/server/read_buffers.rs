//! A bounded pool of read buffers ([`ReadBuffers`]): the buffers the S3 front reads present cells
//! into (`local_cache/large/cells.rs`) and the FUSE front replies to a READ of a cache file from
//! (`treefs/core.rs`). A read takes a buffer of the pool and gives it back when its bytes are
//! dropped, and the buffer is used again by the next read: the pool holds at most its size of
//! buffers, whatever the reads in flight, and allocates one only when no buffer it made is free.
//!
//! **Waits, never a fallback.** When every buffer is held, a reader waits for one to be given back:
//! there is no buffer of its own and no refusal. Waiters are served first come first served (a
//! `tokio` semaphore). [`ReadBuffers::waits`] counts the readers that had to wait and
//! [`ReadBuffers::in_use`] the buffers held now; the fronts show both on `/metricz`.
//!
//! **Lanes, so a streaming reader never waits holding a buffer.** A reader takes the buffers it
//! holds while its bytes stream in one step, a [`Lane`] of them, and then takes its buffers from
//! its lane. A reader that held one buffer of the pool and waited on the pool for a second could
//! wait for ever once every buffer were held by such readers; a lane is all or nothing, so a
//! reader whose consumer gives each piece back before it asks for the one after next holds no part
//! of the pool while it waits on the pool. The S3 front's body holds back the piece it was given
//! last until the next one comes (`server/reply.rs`), so a read of the S3 front holds two buffers
//! at once: its lane is two. A FUSE READ holds one, from its `pread` to its reply.
//!
//! **A consumer that keeps more pieces.** A consumer may keep more pieces of a read than its lane
//! has (one that collects a body before it looks at it). Its reader, every buffer of its lane
//! held, then takes the first buffer that comes free, of its lane or of the pool: the reader
//! never waits on its own consumer alone, which would wait on the reader for ever. The buffers
//! such reads hold are still the pool's, so the bound holds; such reads wait for one another
//! only when they hold the whole pool, and a body kept whole that is larger than the pool waits
//! until another read gives a buffer back.
//!
//! **Sizes.** A buffer keeps the allocation it grew to: a read asks for the length it may fill
//! ([`ReadBuffer::fill`]), and a buffer that held a cell of 1 MiB holds the next one with no
//! allocation and no zeroing. The memory of the pool is its size times the largest read, a cell or a
//! READ of the kernel's `max_pages`.

use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use futures::future::{self, Either};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};

/// The pool.
pub(crate) struct ReadBuffers {
    /// One permit for each buffer of the pool not held by a lane.
    slots: Arc<Semaphore>,
    /// How many buffers the pool has.
    size: usize,
    /// The buffers given back, ready to be used again.
    free: Mutex<Vec<Vec<u8>>>,
    /// The lanes that had to wait for their buffers, and the takes that had to wait for one.
    waits: AtomicU64,
}

impl ReadBuffers {
    /// A pool of `size` buffers (at least one).
    pub(crate) fn new(size: usize) -> Arc<Self> {
        let size = size.max(1);
        Arc::new(Self {
            slots: Arc::new(Semaphore::new(size)),
            size,
            free: Mutex::new(Vec::new()),
            waits: AtomicU64::new(0),
        })
    }

    /// The buffers held now by the lanes.
    pub(crate) fn in_use(&self) -> usize {
        self.size.saturating_sub(self.slots.available_permits())
    }

    /// The lanes that had to wait for their buffers, and the takes that had to wait for one, since
    /// the pool was made.
    pub(crate) fn waits(&self) -> u64 {
        self.waits.load(Ordering::Relaxed)
    }

    /// A lane of `n` buffers (at least one, at most the pool's size), taken at once: waits while
    /// the pool has fewer free.
    pub(crate) async fn lane(self: &Arc<Self>, n: usize) -> Lane {
        let n = n.clamp(1, self.size);
        // At most the pool's size, which a semaphore of that many permits holds.
        let need = u32::try_from(n).unwrap_or(u32::MAX);
        let held = match Arc::clone(&self.slots).try_acquire_many_owned(need) {
            Ok(held) => held,
            Err(_) => {
                self.waits.fetch_add(1, Ordering::Relaxed);
                acquired(Arc::clone(&self.slots).acquire_many_owned(need).await).await
            }
        };
        Lane {
            inner: Arc::new(LaneInner {
                pool: Arc::clone(self),
                own: Arc::new(Semaphore::new(n)),
                _held: held,
            }),
        }
    }

    /// A buffer for one FUSE READ, a lane of one: blocks the calling thread while the pool has
    /// none free. Called on the threads that serve the kernel's requests and on the blocking
    /// threads of the opens that wait, never on a thread of a runtime.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn take_blocking(self: &Arc<Self>) -> ReadBuffer {
        futures::executor::block_on(async { self.lane(1).await.take().await })
    }

    /// A buffer the pool made before, or a new one.
    fn reuse(&self) -> Vec<u8> {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        free.pop().unwrap_or_default()
    }

    /// Takes back `buf`, to be used again.
    fn give_back(&self, buf: Vec<u8>) {
        // Never more than the pool's size: a buffer is made only when none is free, and at most
        // that many are taken at once.
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        free.push(buf);
    }
}

/// The permits of a semaphore the pool never closes. Were it closed, there would be no buffer to
/// give: the reader would wait for ever, as it waits for a buffer that does not come back.
async fn acquired(acquired: Result<OwnedSemaphorePermit, AcquireError>) -> OwnedSemaphorePermit {
    match acquired {
        Ok(held) => held,
        Err(_) => std::future::pending().await,
    }
}

/// What a lane holds, shared by its buffers: the pool's permits come back when the lane and every
/// buffer taken from it are gone.
struct LaneInner {
    pool: Arc<ReadBuffers>,
    /// One permit for each buffer of the lane not taken.
    own: Arc<Semaphore>,
    /// The lane's buffers of the pool.
    _held: OwnedSemaphorePermit,
}

/// The buffers one reader may hold at once (see the module).
pub(crate) struct Lane {
    inner: Arc<LaneInner>,
}

impl Lane {
    /// A buffer of the lane, or, while the reader holds all of them, of the pool past the lane
    /// (see the module): the first that is free. A take that finds none free waits and is
    /// counted.
    pub(crate) async fn take(&self) -> ReadBuffer {
        let pool = &self.inner.pool;
        let held = match Arc::clone(&self.inner.own).try_acquire_owned() {
            Ok(held) => held,
            Err(_) => match Arc::clone(&pool.slots).try_acquire_owned() {
                Ok(held) => held,
                Err(_) => {
                    pool.waits.fetch_add(1, Ordering::Relaxed);
                    let own = std::pin::pin!(Arc::clone(&self.inner.own).acquire_owned());
                    let past = std::pin::pin!(Arc::clone(&pool.slots).acquire_owned());
                    // The lane's own first, when both are free.
                    match future::select(own, past).await {
                        Either::Left((held, _)) | Either::Right((held, _)) => acquired(held).await,
                    }
                }
            },
        };
        ReadBuffer {
            buf: pool.reuse(),
            len: 0,
            _held: held,
            lane: Arc::clone(&self.inner),
        }
    }
}

/// A buffer of the pool, given back when it is dropped (or when the last [`Bytes`] made of it with
/// [`ReadBuffer::into_bytes`] is).
pub(crate) struct ReadBuffer {
    buf: Vec<u8>,
    /// The bytes of `buf` read: its first `len`.
    len: usize,
    /// Its place in its lane, or in the pool past the lane. Dropped after the buffer is given
    /// back, so the reader that takes the place finds the buffer free.
    _held: OwnedSemaphorePermit,
    lane: Arc<LaneInner>,
}

impl ReadBuffer {
    /// `want` bytes to read into, which the buffer holds from now on: what they hold is what a
    /// read before left (zeros in a buffer grown for them). The buffer grows only when it is
    /// shorter than `want`, and then keeps that allocation.
    pub(crate) fn fill(&mut self, want: usize) -> &mut [u8] {
        if self.buf.len() < want {
            self.buf.resize(want, 0);
        }
        self.len = want;
        &mut self.buf[..want]
    }

    /// Keeps the first `len` bytes of the buffer only (all of them when it holds fewer).
    pub(crate) fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }

    /// The bytes read, as [`Bytes`] that give the buffer back once the last of them is dropped.
    pub(crate) fn into_bytes(self) -> Bytes {
        Bytes::from_owner(self)
    }
}

impl Deref for ReadBuffer {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl AsRef<[u8]> for ReadBuffer {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl std::fmt::Debug for ReadBuffer {
    /// The bytes read, as a slice shows them.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

impl<T: AsRef<[u8]> + ?Sized> PartialEq<T> for ReadBuffer {
    /// Whether the bytes read are those of `other`.
    fn eq(&self, other: &T) -> bool {
        **self == *other.as_ref()
    }
}

impl Drop for ReadBuffer {
    fn drop(&mut self) {
        self.lane.pool.give_back(std::mem::take(&mut self.buf));
    }
}

/// The two families of a pool in the Prometheus text format: `in_use`, a gauge of the buffers
/// held now, and `waits`, a counter of the readers that waited for theirs.
pub(crate) fn render(pool: &ReadBuffers, in_use: &str, waits: &str) -> String {
    format!(
        "# TYPE {in_use} gauge\n{in_use} {}\n# TYPE {waits} counter\n{waits} {}\n",
        pool.in_use(),
        pool.waits()
    )
}

#[cfg(test)]
#[path = "read_buffers_tests.rs"]
mod tests;
