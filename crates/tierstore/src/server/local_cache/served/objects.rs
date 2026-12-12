//! The whole objects a tree of folder records mounted lazily at `trees/<digest>` reads
//! (`treefs/core/lazy.rs`), read from the read path: its folder records `trees/<digest>` and its
//! files' bytes `<prefix>l/<sha256>`. An [`ObjectSession`] is the tree's session, as a tree
//! served from its L2 list has one ([`super::Session`]): a holder of its own, whose holds keep the
//! entries of the files it has open, and a client of its own, whose waits are its demand.
//!
//! Such a tree has no L2 list: a record names a file's digest and size and no pack, so no cell
//! digest is known. Each object is read as the S3 front reads a large object
//! (`docs/design/fetch-cache-serve.md`, section 9): one entry of the read path's store whose
//! `PackId` is the object's key and the generation its `locate` (a HEAD of the cold store) gave,
//! with no cell digests (`digest=none`), filled by the engine with `If-Match` on every part. The
//! object is checked whole instead, against the digest that names it: a record's bytes against the
//! record's digest, a file's against the SHA-256 its directory's record gives, hashed one cell
//! after another as they are read from the entry, never held whole. An object that does not hash
//! to its digest is not kept: its entry is removed, so the next read asks the cold store again.
//! An object is named by its content, so the bytes of its key are the same whatever generation
//! the cold store gives them: an entry of the store that holds every cell of the key, by any
//! generation, is read with no request to the cold store (and checked all the same), and that
//! is how a tree that shares records or files with one read before reads them from the node.
//!
//! - A record ([`ObjectSession::record`]) is read whole, at most [`RECORD_LIMIT`] bytes, held
//!   only while it is read: the reader of the tree keeps the records it read in memory.
//! - An object's entry is admitted with its bytes, as one request of the process's resource
//!   manager: the bytes reserved from the evictor's admission, and the descriptors and memory of
//!   the entry's open, which the open then draws on ([`EntryStore::open_as`]). A request that does
//!   not fit once unused entries were let go of is refused at once with the manager's numbers
//!   ([`ObjectError::Admit`], or [`ObjectError::Refused`] for want of the bytes), before any part
//!   of the object is asked of the cold store. One object of a session is admitted and opened at
//!   a time: the pool is the session's holder's.
//! - A file ([`ObjectSession::file`]) is read whole at its open, every cell demanded at once, and
//!   checked; the [`ObjectFile`] then reads its bytes from the entry, held (and its bytes
//!   reserved from the evictor's admission) while the file is open or among the
//!   [`FILES_KEPT`] files the session keeps checked, so a read again finds its cells. A cell the
//!   evictor took meanwhile is read again from the cold store on demand, as any served read is.
//! - An object the cold store does not have is [`ObjectError::Absent`]; a file whose object is
//!   not of the size its record says is [`ObjectError::Size`], before any byte is read.
//!
//! [`EntryStore::open_as`]: tierstore_fetch_api::entry::EntryStore::open_as

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest as _, Sha256};
use tierstore_entry::inproc::{self, InProcEntry, InProcStore, open_charge};
use tierstore_evict::{Admission, Reservation, ReserveError};
use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::engine::{Engine, PackSpec, WaitOutcome};
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{
    ByteRange, CellRun, Class, ClientId, HolderId, PackId, PackKey, PackRoot, Rank,
};
use tierstore_fetch_api::page::CELL_SHIFT;
use tierstore_fetch_api::upstream::{Located, Upstream};
use tierstore_limits::{Refusal, Resource};

/// The most bytes a folder record may have: what the node's cache kept whole of an object
/// before (`local_cache.whole_fill_limit`'s default).
pub(in crate::server) const RECORD_LIMIT: u64 = 64 << 20;

/// The checked files a session keeps held past their last close: the most recent ones.
pub(in crate::server) const FILES_KEPT: usize = 1024;

/// The bytes read at a time when an object is checked: one cell.
const CHECK_BYTES: u64 = 1 << CELL_SHIFT;

/// Why an object of a tree of folder records gave no bytes.
#[derive(Debug, thiserror::Error)]
pub(in crate::server) enum ObjectError {
    /// The cold store has no object of the key.
    #[error("the cold store has no object {0}")]
    Absent(String),
    /// The object could not be located now: the cold store did not answer, or answered with no
    /// size.
    #[error("the object {key} could not be located: {why}")]
    Unlocated {
        /// The object's key.
        key: String,
        /// What the cold store said.
        why: String,
    },
    /// The object is not of the size its record says.
    #[error("the object {key} is {size} bytes, and its record says {expected}")]
    Size {
        /// The object's key.
        key: String,
        /// Its size, as the cold store says it.
        size: u64,
        /// The size its record says.
        expected: u64,
    },
    /// A folder record over [`RECORD_LIMIT`].
    #[error("the record {key} is {size} bytes, over the {RECORD_LIMIT} bytes a record may have")]
    TooLarge {
        /// The record's key.
        key: String,
        /// Its size.
        size: u64,
    },
    /// The evictor's admission refused the object's bytes.
    #[error("the cache cannot hold the object {key}: {why}")]
    Refused {
        /// The object's key.
        key: String,
        /// Why.
        why: ReserveError,
    },
    /// The resource manager did not admit the object's entry with its bytes for want of a
    /// resource other than the bytes: the descriptors or the memory of its open.
    #[error("the object {key} was not admitted: {why}")]
    Admit {
        /// The object's key.
        key: String,
        /// The manager's refusal: the resource, its budget, what is held and what was needed.
        why: Refusal,
    },
    /// The object's entry could not be opened, filled or read.
    #[error("the object {key}: {why}")]
    Read {
        /// The object's key.
        key: String,
        /// What failed.
        why: String,
    },
    /// The object's bytes do not hash to the digest that names it: not kept.
    #[error("the {size} bytes of the object {key} do not hash to {digest}")]
    Mismatch {
        /// The object's key.
        key: String,
        /// Its size.
        size: u64,
        /// The digest, in hex.
        digest: String,
    },
}

/// What a session reads its objects through: the read path's cold store, engine and store.
#[derive(Clone)]
pub(in crate::server) struct ObjectParts {
    /// The cold store, as the engine reads it: what locates an object.
    pub upstream: Arc<dyn Upstream>,
    /// The engine that fills the entries.
    pub engine: Arc<dyn Engine>,
    /// The store of the entries, in this process.
    pub store: Arc<InProcStore>,
    /// The admission a file's bytes are reserved from.
    pub admission: Admission,
    /// The clock the reads touch the cells they read at (the evictor's).
    pub clock: Arc<dyn Clock>,
}

/// The session of one tree of folder records (see the module).
pub(in crate::server) struct ObjectSession {
    parts: ObjectParts,
    holder: HolderId,
    client: ClientId,
    /// The files checked, most recent last, at most `most`.
    files: Mutex<VecDeque<Arc<ObjectFile>>>,
    /// The most files kept checked: [`FILES_KEPT`], or a test's.
    most: usize,
    /// Held while an object is admitted and its entry opened: the pool its open draws on is the
    /// session's holder's, one object's at a time.
    opening: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for ObjectSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectSession")
            .field("holder", &self.holder)
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

/// A file of a tree of folder records, checked whole: its entry held by its session's holder,
/// and its bytes reserved, until the last reference to it is dropped.
pub(in crate::server) struct ObjectFile {
    key: String,
    entry: Option<Held>,
    size: u64,
    client: ClientId,
    engine: Arc<dyn Engine>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ObjectFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectFile")
            .field("key", &self.key)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// The admission of an object while its entry is opened: the session's opening lock and the
/// pool of its holder, released together when it is dropped.
struct Opening<'a> {
    /// Dropped first: what the pool still holds goes back before another object is admitted.
    _pool: super::reserve::Pooled,
    _lock: tokio::sync::MutexGuard<'a, ()>,
}

/// An entry held, the spec its waits name and the reservation of its bytes.
struct Held {
    entry: Arc<InProcEntry>,
    spec: PackSpec,
    holder: HolderId,
    _reserved: Reservation,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.entry.release(self.holder);
    }
}

/// The lock of a mutex whose data stays consistent across a panic of its holder.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ObjectSession {
    /// A session reading through `parts`, holding for `holder` and waiting as `client`.
    pub(in crate::server) fn new(parts: ObjectParts, holder: HolderId, client: ClientId) -> Self {
        Self {
            parts,
            holder,
            client,
            files: Mutex::new(VecDeque::new()),
            most: FILES_KEPT,
            opening: tokio::sync::Mutex::new(()),
        }
    }

    /// This session, keeping at most `most` files checked.
    #[cfg(test)]
    fn keeping(mut self, most: usize) -> Self {
        self.most = most;
        self
    }

    /// The folder record `key`, which `digest` names: its bytes, read whole through the read
    /// path, once they hash to `digest`.
    ///
    /// # Errors
    /// [`ObjectError::Absent`] when the cold store has none; [`ObjectError::TooLarge`] over
    /// [`RECORD_LIMIT`]; [`ObjectError::Mismatch`] for bytes that are not the digest's; and what
    /// locating, holding and reading it gives.
    pub(in crate::server) async fn record(
        &self,
        key: &str,
        digest: &[u8; 32],
    ) -> Result<Vec<u8>, ObjectError> {
        let (id, size, whole) = self.found(key).await?;
        if size > RECORD_LIMIT {
            return Err(ObjectError::TooLarge {
                key: key.to_owned(),
                size,
            });
        }
        let Some(held) = self.fetch(key, (id, size), whole).await? else {
            return checked(key, Vec::new(), digest);
        };
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        let hashed = self
            .each_cell(key, &held, |cell| bytes.extend_from_slice(cell))
            .await?;
        drop(self.kept_if(key, held, (&hashed, digest)).await?);
        Ok(bytes)
    }

    /// The file whose bytes are the object `key`, `size` bytes that hash to `sha256` as its
    /// record says: checked whole the first time, and the one checked after. A file of no bytes
    /// reads nothing.
    ///
    /// # Errors
    /// [`ObjectError::Absent`] when the cold store has none; [`ObjectError::Size`] for an
    /// object of another size; [`ObjectError::Refused`] when the admission refuses its bytes;
    /// [`ObjectError::Mismatch`] for bytes that are not its digest's; what reading it gives.
    pub(in crate::server) async fn file(
        &self,
        key: &str,
        size: u64,
        sha256: &[u8; 32],
    ) -> Result<Arc<ObjectFile>, ObjectError> {
        if let Some(file) = self.kept(key) {
            return Ok(file);
        }
        let file = if size == 0 {
            self.file_of(key, None, 0)
        } else {
            let (id, found, whole) = self.found(key).await?;
            if found != size {
                return Err(ObjectError::Size {
                    key: key.to_owned(),
                    size: found,
                    expected: size,
                });
            }
            let held = match self.fetch(key, (id, size), whole).await? {
                Some(held) => {
                    let hashed = self.each_cell(key, &held, |_| {}).await?;
                    Some(self.kept_if(key, held, (&hashed, sha256)).await?)
                }
                None => None,
            };
            self.file_of(key, held, size)
        };
        let file = Arc::new(file);
        self.keep(&file);
        Ok(file)
    }

    /// The file `key` this session keeps, checked, made the most recent.
    pub(in crate::server) fn kept(&self, key: &str) -> Option<Arc<ObjectFile>> {
        let mut files = lock(&self.files);
        let at = files.iter().position(|file| file.key == key)?;
        let file = files.remove(at)?;
        files.push_back(Arc::clone(&file));
        Some(file)
    }

    /// Keeps `file` as the most recent, and lets go of the oldest past the most kept
    /// ([`FILES_KEPT`]): a file checked twice at once is kept once.
    fn keep(&self, file: &Arc<ObjectFile>) {
        let mut files = lock(&self.files);
        if files.iter().any(|kept| kept.key == file.key) {
            return;
        }
        files.push_back(Arc::clone(file));
        while files.len() > self.most {
            files.pop_front();
        }
    }

    /// The file `key` of `size` bytes, read from `held`.
    fn file_of(&self, key: &str, held: Option<Held>, size: u64) -> ObjectFile {
        ObjectFile {
            key: key.to_owned(),
            entry: held,
            size,
            client: self.client,
            engine: Arc::clone(&self.parts.engine),
            clock: Arc::clone(&self.parts.clock),
        }
    }

    /// The entry id and the size of the object `key`, and whether the store holds every cell of
    /// it: an entry the store holds whole ([`Self::stored`]), else what the cold store says now.
    async fn found(&self, key: &str) -> Result<(PackId, u64, bool), ObjectError> {
        if let Some((id, size)) = self.stored(key) {
            return Ok((id, size, true));
        }
        let (id, size) = self.locate(key).await?;
        Ok((id, size, false))
    }

    /// The entry the store holds every cell of for the object `key`, by any generation, and its
    /// size; none when it holds none whole.
    fn stored(&self, key: &str) -> Option<(PackId, u64)> {
        let entries = self.parts.store.entries_of(&PackKey(key.to_owned()));
        entries.iter().find_map(|entry| {
            let size = entry.size();
            // The store opens no entry of more cells than a `u32` counts; a run past its end is
            // not ready.
            let count = u32::try_from(size.div_ceil(CHECK_BYTES)).unwrap_or(u32::MAX);
            let whole = matches!(entry.pack().root, PackRoot::Etag(_))
                && entry.state().ready(CellRun { first: 0, count });
            whole.then(|| (entry.pack().clone(), size))
        })
    }

    /// The entry id and the size of the object `key`, as the cold store says them now.
    async fn locate(&self, key: &str) -> Result<(PackId, u64), ObjectError> {
        let pack = PackKey(key.to_owned());
        let unlocated = |why: String| ObjectError::Unlocated {
            key: key.to_owned(),
            why,
        };
        let location = match self.parts.upstream.locate(&pack).await {
            Ok(Located::Found(location)) => location,
            Ok(Located::DefinitiveMiss) => return Err(ObjectError::Absent(key.to_owned())),
            Ok(Located::NotDefinitive(why)) => return Err(unlocated(format!("{why:?}"))),
            Err(why) => return Err(unlocated(why.to_string())),
        };
        let size = location
            .size
            .ok_or_else(|| unlocated("no size".to_owned()))?;
        let root = PackRoot::Etag(location.generation);
        Ok((PackId { key: pack, root }, size))
    }

    /// The entry `id` of the object `key`, `size` bytes, held and its bytes reserved (admitted
    /// with the entry's descriptors and memory, see the module), once the engine has filled every
    /// cell of it (with no demand when the store held it `whole`: a cell
    /// the evictor takes meanwhile is read again on demand by the read of it); none for an object
    /// of no bytes, which has no entry.
    async fn fetch(
        &self,
        key: &str,
        (id, size): (PackId, u64),
        whole: bool,
    ) -> Result<Option<Held>, ObjectError> {
        if size == 0 {
            return Ok(None);
        }
        let failed = |why: String| ObjectError::Read {
            key: key.to_owned(),
            why,
        };
        let (reserved, pool) = self.admit(key, size).await?;
        let (store, holder) = (Arc::clone(&self.parts.store), self.holder);
        let spec_id = id.clone();
        let entry = crate::blocking::work(move || {
            store.open_as(
                &EntrySpec {
                    pack: spec_id.clone(),
                    size,
                },
                holder,
            )?;
            let entry = store.entry(&spec_id);
            if let Some(entry) = &entry {
                entry.hold(holder);
            }
            Ok::<_, tierstore_fetch_api::entry::EntryError>(entry)
        })
        .await
        .map_err(|error| failed(error.to_string()))?
        .map_err(|error| failed(error.to_string()))?
        .ok_or_else(|| failed("the store has no entry of it".to_owned()))?;
        // What the pool holds past the open (all of it for an entry open already) goes back.
        drop(pool);
        let held = Held {
            entry,
            spec: PackSpec {
                id,
                size,
                digests: None,
            },
            holder,
            _reserved: reserved,
        };
        if whole {
            return Ok(Some(held));
        }
        let cells = size.div_ceil(CHECK_BYTES);
        let run = CellRun {
            first: 0,
            count: u32::try_from(cells).map_err(|_| failed("too many cells".to_owned()))?,
        };
        let engine = &self.parts.engine;
        engine.ensure(&held.spec, &[run], Class::Demand, self.client, Rank(0));
        let range = ByteRange {
            offset: 0,
            len: size,
        };
        match engine.wait(&held.spec, range, self.client).await {
            WaitOutcome::Ready => Ok(Some(held)),
            WaitOutcome::Eio { cell } => Err(failed(format!("cell {cell} failed"))),
            WaitOutcome::Lost => Err(failed("no copy of it could be read".to_owned())),
        }
    }

    /// The object `key` of `size` bytes admitted as one request of the manager (see the module):
    /// its bytes reserved, and checked against the cache device (`Admission::adopt`), and the
    /// charge of its entry's open in the pool of the session's holder until the guard is dropped,
    /// with the session's opening lock held until then. Each step that may block runs on a
    /// thread of the wait lane.
    ///
    /// # Errors
    /// [`ObjectError::Refused`] for want of the bytes (or the device's room);
    /// [`ObjectError::Admit`] for want of the entry's descriptors or memory; [`ObjectError::Read`]
    /// when a thread gave no answer.
    async fn admit(&self, key: &str, size: u64) -> Result<(Reservation, Opening<'_>), ObjectError> {
        let refused = |why| ObjectError::Refused {
            key: key.to_owned(),
            why,
        };
        let failed = |why: String| ObjectError::Read {
            key: key.to_owned(),
            why,
        };
        let admission = self.parts.admission.clone();
        let charge = admission.charge(size).map_err(refused)?;
        let charge = charge.saturating_add(&open_charge(size));
        let opening = self.opening.lock().await;
        let manager = self.parts.store.limits().clone();
        let reserve = manager.clone();
        let mut admitted = crate::blocking::wait(move || reserve.reserve(&charge))
            .await
            .map_err(|error| failed(error.to_string()))?
            .map_err(|refusal| self.refusal(key, refusal))?;
        let bytes = admitted.take(Resource::CacheReserved);
        let pool = super::reserve::Pooled::of(manager, self.holder, admitted);
        // The device check may ask the room beside it, which removes files and waits for its pass.
        let reserved = crate::blocking::wait(move || admission.adopt(bytes))
            .await
            .map_err(|error| failed(error.to_string()))?
            .map_err(refused)?;
        Ok((
            reserved,
            Opening {
                _pool: pool,
                _lock: opening,
            },
        ))
    }

    /// The error of the object `key` the manager refused for `refusal`, counted by the admission:
    /// a refusal of the bytes is the admission's (`budget`), as a reservation of them alone is
    /// refused; any other is the manager's own.
    fn refusal(&self, key: &str, refusal: Refusal) -> ObjectError {
        self.parts.admission.count_refusal(&refusal);
        let key = key.to_owned();
        if refusal.resource == Resource::CacheReserved {
            ObjectError::Refused {
                key,
                why: ReserveError::Budget(refusal),
            }
        } else {
            ObjectError::Admit { key, why: refusal }
        }
    }

    /// Reads `held` one cell after another, giving each to `each`; the SHA-256 of its bytes.
    async fn each_cell(
        &self,
        key: &str,
        held: &Held,
        mut each: impl FnMut(&[u8]),
    ) -> Result<[u8; 32], ObjectError> {
        let mut hasher = Sha256::new();
        let mut offset = 0;
        while offset < held.spec.size {
            let len = (held.spec.size - offset).min(CHECK_BYTES);
            let cell = read(held, (&*self.parts.engine, &*self.parts.clock), self.client)
                .at(offset, len)
                .await
                .map_err(|why| ObjectError::Read {
                    key: key.to_owned(),
                    why: why.to_string(),
                })?;
            hasher.update(&cell);
            each(&cell);
            offset += len;
        }
        Ok(hasher.finalize().into())
    }

    /// `held`, the object `key`, if `hashed` is the `digest` that names it; else its entry is
    /// removed once no one holds it, so the next read of its key asks the cold store again (an
    /// entry another session holds stays, and goes at the evictor's turn).
    ///
    /// # Errors
    /// [`ObjectError::Mismatch`] when `hashed` is not `digest`.
    async fn kept_if(
        &self,
        key: &str,
        held: Held,
        (hashed, digest): (&[u8; 32], &[u8; 32]),
    ) -> Result<Held, ObjectError> {
        if hashed == digest {
            return Ok(held);
        }
        let (size, id) = (held.spec.size, held.spec.id.clone());
        drop(held);
        let store = Arc::clone(&self.parts.store);
        let removed = crate::blocking::work(move || store.remove(&id)).await;
        if let Ok(Err(error)) = removed {
            tracing::warn!("tierstore fs: cannot remove the entry of {key}: {error}");
        }
        Err(mismatch(key, size, digest))
    }
}

/// The bytes of a record that has no entry (no bytes), once they hash to `digest`.
fn checked(key: &str, bytes: Vec<u8>, digest: &[u8; 32]) -> Result<Vec<u8>, ObjectError> {
    let hashed: [u8; 32] = Sha256::digest(&bytes).into();
    if hashed == *digest {
        Ok(bytes)
    } else {
        Err(mismatch(key, bytes.len() as u64, digest))
    }
}

/// The mismatch of the object `key` of `size` bytes, which `digest` names.
fn mismatch(key: &str, size: u64, digest: &[u8; 32]) -> ObjectError {
    ObjectError::Mismatch {
        key: key.to_owned(),
        size,
        digest: hex::encode(digest),
    }
}

/// A read of `held` through the engine and on the clock given, for `client`.
fn read<'a>(
    held: &'a Held,
    (engine, clock): (&'a dyn Engine, &'a dyn Clock),
    client: ClientId,
) -> Reading<'a> {
    Reading {
        held,
        engine,
        clock,
        client,
    }
}

/// What [`read`] reads with.
struct Reading<'a> {
    held: &'a Held,
    engine: &'a dyn Engine,
    clock: &'a dyn Clock,
    client: ClientId,
}

impl Reading<'_> {
    /// The `len` bytes at `offset`, once their cells are present (a demand of them while they are
    /// not), with the cells read touched.
    async fn at(&self, offset: u64, len: u64) -> Result<Vec<u8>, inproc::ReadError> {
        // `len` is at most a READ's count or one cell: it fits a `usize`.
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        inproc::read(
            &self.held.entry,
            self.engine,
            &self.held.spec,
            self.clock,
            offset,
            len,
            self.client,
        )
        .await
    }
}

impl ObjectFile {
    /// The file's size.
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server) fn size(&self) -> u64 {
        self.size
    }

    /// Whether every cell the `size` bytes at `offset` cover is present now, so a read of them
    /// waits for nothing; true for bytes at or past the end.
    #[cfg(any(target_os = "linux", test))]
    pub(in crate::server) fn ready(&self, offset: u64, size: u64) -> bool {
        let len = self.size.saturating_sub(offset).min(size);
        let Some(held) = self.entry.as_ref().filter(|_| len > 0) else {
            return true;
        };
        ByteRange { offset, len }
            .cells(CELL_SHIFT)
            .is_some_and(|run| held.entry.state().ready(run))
    }

    /// At most `size` bytes at `offset`, none at or past the end: once their cells are present,
    /// a cell the evictor took being read again from the cold store on demand.
    ///
    /// # Errors
    /// What the read gives: a `bad` cell, a wait answered `eio` or `lost`, a failed `pread`.
    pub(in crate::server) async fn read(
        &self,
        offset: u64,
        size: u64,
    ) -> Result<Vec<u8>, inproc::ReadError> {
        let len = self.size.saturating_sub(offset).min(size);
        let Some(held) = self.entry.as_ref().filter(|_| len > 0) else {
            return Ok(Vec::new());
        };
        read(held, (&*self.engine, &*self.clock), self.client)
            .at(offset, len)
            .await
    }
}

#[cfg(test)]
#[path = "objects_tests.rs"]
mod tests;
