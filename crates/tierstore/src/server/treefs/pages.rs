//! What this process vouches for of the pages the kernel keeps of the files of the node's mount
//! (`docs/design/tsfuse-kernel-findings.md`, K27).
//!
//! An open answered with `FOPEN_KEEP_CACHE` keeps the pages the kernel read before, and with
//! attributes valid for a year (`TREE_TTL`) nothing else drops them: a page that once held wrong
//! bytes (a READ an earlier release answered short, or from a pack file that lost its cells) holds
//! them for every later job, and a READ answered short leaves the file's size short too. So a
//! process vouches only for what it served itself, and for no file a read of which it could not
//! answer whole:
//!
//! - A file is *vouched for* once this process answers an open of it without `KEEP_CACHE`, which
//!   drops its pages (the kernel does so in the opener, before any of its reads), after it had the
//!   kernel drop the file's attributes, so that a size a short READ left is asked again
//!   ([`Pages::drop_attrs`], a `FUSE_NOTIFY_INVAL_INODE` of the attributes alone: it waits on no
//!   page, so it is written inline, on the thread that answers the open). It is vouched for before
//!   the answer is written, since the opener may open the file again as soon as the kernel has it,
//!   and no longer if the kernel does not take the answer ([`Pages::unvouch`]). Every later open of
//!   it keeps the cache. A process starts vouching for none: what the kernel kept from the process
//!   before (a restart, a hand-over, a cache that lost its index) is dropped at the first open of
//!   each file.
//! - A file is *doubted* once a read or an open of it is answered `EIO` ([`Pages::doubt`]): it is
//!   no longer vouched for, and the kernel is told to drop its pages and its attributes, from a
//!   thread of its own ([`Notifier`]: the notification waits on the lock of every page it drops,
//!   which a READ in flight holds until it is answered, so no thread that answers READs sends
//!   it). The first doubt of a file since it was last vouched for says so ([`Pages::doubt`]
//!   answers true; the core says the line).
//! - A file read through a handle the process before this one gave out ([`Pages::distrust`]): the
//!   kernel is told to drop its pages and attributes, unless this process vouches for it.
//!
//! A notification of a file's pages is not written while a READ of the file is parked in this
//! process ([`Pages::hold`]): it would wait on that READ's page for as long as the READ waits (its
//! parked-read bound), and every notification queued behind it would too. It is written once the
//! last such READ is answered. Once the process leaves its parked READs to a hand-over's successor
//! ([`Pages::leave`]) it writes none: a notification waiting on the page of a READ the successor
//! answers keeps this process from ending, and the successor cannot open a pack this process holds
//! until it ends, so neither would answer (the successor's own reads of its earlier handles drop
//! the pages again). Those kept are written if the hand-over does not complete. A notification
//! already being written when a READ of its file arrives still waits for that READ.
//!
//! The marks are a map by inode split in [`SHARDS`], each at most [`MOST_PER_SHARD`] inodes; a
//! shard that is full is emptied, which only makes the next open of each of its files drop pages
//! that were right.

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::io;
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::sync::{Condvar, mpsc};

#[cfg(target_os = "linux")]
use tsfuse::ReplyDevice;

use super::locked;

/// How many maps the marks are split in.
const SHARDS: usize = 16;

/// The most inodes one map holds: 65,536 of 16 bytes (and the table's own overhead) is about
/// 2 MiB, so the marks of a million files are about 32 MiB.
const MOST_PER_SHARD: usize = 1 << 16;

/// What this process knows of the pages the kernel keeps of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    /// This process had the kernel drop them, and served every page since.
    Vouched,
    /// A read or an open of it was answered `EIO` since it was last vouched for.
    Doubted,
}

/// The marks of the files, and what has the kernel drop what it kept of one.
#[derive(Default)]
pub(super) struct Pages {
    shards: [Mutex<HashMap<u64, Mark>>; SHARDS],
    teller: Arc<Teller>,
}

/// What has the kernel drop what it kept of a file: the thread that writes it, and the
/// notifications that wait.
#[derive(Default)]
struct Teller {
    waits: Arc<Waits>,
    #[cfg(target_os = "linux")]
    notifier: Mutex<Option<Notifier>>,
}

/// The READs of each file parked in this process, and whether the process left its requests to a
/// hand-over's successor (module docs).
#[derive(Default)]
struct Waits {
    state: Mutex<WaitState>,
}

/// [`Waits`]: a file is in `files` only while a READ of it is parked, or while a notification of it
/// waits for a hand-over that did not complete.
#[derive(Default)]
struct WaitState {
    files: HashMap<u64, Held>,
    leaving: bool,
}

/// A file's READs parked, and whether a notification of it waits for them.
#[derive(Default)]
struct Held {
    parked: u32,
    waits: bool,
}

impl Waits {
    /// Whether the notification of `ino` waits rather than be written now: while a READ of it is
    /// parked, or while the process leaves its requests to a successor. One that waits is kept.
    fn defers(&self, ino: u64) -> bool {
        let state = &mut *locked(&self.state);
        match state.files.get_mut(&ino) {
            Some(held) => {
                held.waits = true;
                true
            }
            None if state.leaving => {
                let held = Held {
                    parked: 0,
                    waits: true,
                };
                let _ = state.files.insert(ino, held);
                true
            }
            None => false,
        }
    }

    /// A READ of `ino` parks.
    fn hold(&self, ino: u64) {
        locked(&self.state).files.entry(ino).or_default().parked += 1;
    }

    /// A READ of `ino` is no longer parked: whether the notification that waited for it is to be
    /// written now (the last one, and the process does not leave its requests).
    fn release(&self, ino: u64) -> bool {
        let state = &mut *locked(&self.state);
        let Some(held) = state.files.get_mut(&ino) else {
            return false;
        };
        held.parked = held.parked.saturating_sub(1);
        if held.parked > 0 || state.leaving {
            return false;
        }
        state.files.remove(&ino).is_some_and(|held| held.waits)
    }

    /// Leaves the requests to a successor (`on`), or serves on: the notifications to write now,
    /// those kept of files with no READ parked, by inode.
    fn leave(&self, on: bool) -> Vec<u64> {
        let state = &mut *locked(&self.state);
        state.leaving = on;
        let mut written = Vec::new();
        if !on {
            state.files.retain(|&ino, held| {
                if held.parked == 0 && held.waits {
                    written.push(ino);
                }
                held.parked > 0
            });
            written.sort_unstable();
        }
        written
    }
}

impl Teller {
    /// Has the thread drop the pages and the attributes of `ino` unless that waits.
    fn queue(&self, ino: u64) {
        if !self.waits.defers(ino) {
            self.write(ino);
        }
    }

    /// Has the thread drop the pages and the attributes of `ino`, if there is one.
    #[cfg(target_os = "linux")]
    fn write(&self, ino: u64) {
        if let Some(notifier) = locked(&self.notifier).as_ref() {
            notifier.queue(ino);
        }
    }

    /// Off Linux there is no FUSE connection to tell: macOS serves NFS, and only the marks are
    /// kept.
    #[cfg(not(target_os = "linux"))]
    fn write(&self, _ino: u64) {}
}

/// Holds the notifications of the pages of files whose READs park ([`Pages::holds`]), for the
/// parked READs of served trees (`tree_fs.rs`).
#[derive(Clone)]
pub(super) struct Holds(Arc<Teller>);

impl Holds {
    /// A READ of `ino` parks: no notification of its pages is written until the one this returns
    /// is dropped (when the READ was answered, or left to a successor).
    pub(super) fn hold(&self, ino: u64) -> Hold {
        self.0.waits.hold(ino);
        Hold {
            teller: Arc::clone(&self.0),
            ino,
        }
    }
}

/// A READ of a file parked in this process ([`Holds::hold`]).
#[must_use = "the notifications of the file wait only while it lives"]
pub(super) struct Hold {
    teller: Arc<Teller>,
    ino: u64,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if self.teller.waits.release(self.ino) {
            self.teller.write(self.ino);
        }
    }
}

impl std::fmt::Debug for Pages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pages").finish_non_exhaustive()
    }
}

/// The notifications not written yet, which [`Pages::settled`] waits for.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Pending {
    count: Mutex<u64>,
    none: Condvar,
}

/// Writes `FUSE_NOTIFY_INVAL_INODE` to the connection: of the attributes alone inline, and of the
/// pages and attributes from a thread of its own, which ends when the notifier is dropped.
#[cfg(target_os = "linux")]
struct Notifier {
    device: Arc<dyn ReplyDevice>,
    queue: mpsc::Sender<u64>,
    pending: Arc<Pending>,
}

/// Has the kernel drop what `device`'s connection keeps of the inode `ino` from `off` (a negative
/// `off`: its attributes alone). A connection that holds no such inode answers `ENOENT`, and one
/// that is gone fails: there is nothing to drop either way.
#[cfg(target_os = "linux")]
fn inval(device: &dyn ReplyDevice, ino: u64, off: i64) {
    let _ = device.send(&[&tsfuse::abi::inval_inode(ino, off, 0)]);
}

#[cfg(target_os = "linux")]
impl Notifier {
    /// A notifier writing to `device`, whose thread is started; a notification `waits` keeps is
    /// not written.
    fn start(device: Arc<dyn ReplyDevice>, waits: Arc<Waits>) -> io::Result<Self> {
        let (queue, inodes) = mpsc::channel::<u64>();
        let pending = Arc::new(Pending::default());
        let (writer, done) = (Arc::clone(&device), Arc::clone(&pending));
        std::thread::Builder::new()
            .name("tierstore-inval".to_owned())
            .spawn(move || {
                for ino in inodes {
                    // Looked at again here: a READ of the file may have parked since it was asked.
                    if !waits.defers(ino) {
                        inval(writer.as_ref(), ino, 0);
                    }
                    let mut count = locked(&done.count);
                    *count = count.saturating_sub(1);
                    done.none.notify_all();
                }
            })?;
        Ok(Self {
            device,
            queue,
            pending,
        })
    }

    /// Has the thread drop the pages and the attributes of `ino`.
    fn queue(&self, ino: u64) {
        *locked(&self.pending.count) += 1;
        // The thread ends only once this sender is dropped, so it takes what is sent.
        let _ = self.queue.send(ino);
    }
}

impl Pages {
    /// Has the kernel be told through `device` (a descriptor of the connection) to drop what it
    /// keeps of a file, from now on; before this, nothing is told.
    ///
    /// # Errors
    /// What the system said when the thread could not be started.
    #[cfg(target_os = "linux")]
    pub(super) fn notify_through(&self, device: Arc<dyn ReplyDevice>) -> io::Result<()> {
        let notifier = Notifier::start(device, Arc::clone(&self.teller.waits))?;
        *locked(&self.teller.notifier) = Some(notifier);
        Ok(())
    }

    /// What holds the notifications of a file while a READ of it is parked, for the READs that
    /// park on a task of their own.
    pub(super) fn holds(&self) -> Holds {
        Holds(Arc::clone(&self.teller))
    }

    /// A READ of `ino` is parked, or about to be: as [`Holds::hold`].
    pub(super) fn hold(&self, ino: u64) -> Hold {
        self.holds().hold(ino)
    }

    /// Leaves the requests to a hand-over's successor (`on`: no notification of pages is written
    /// from now on, and the READs that end are not waited for), or serves on after a hand-over that
    /// did not complete (the notifications kept are written).
    pub(super) fn leave(&self, on: bool) {
        for ino in self.teller.waits.leave(on) {
            self.teller.write(ino);
        }
    }

    /// The map that holds the mark of `ino`.
    fn shard(&self, ino: u64) -> &Mutex<HashMap<u64, Mark>> {
        // The low bits of an inode number are the entry's index in its tree (`ino.rs`).
        &self.shards[(ino as usize) % SHARDS]
    }

    /// Marks `ino` with `mark`; the mark it had.
    fn mark(&self, ino: u64, mark: Mark) -> Option<Mark> {
        let mut shard = locked(self.shard(ino));
        if shard.len() >= MOST_PER_SHARD && !shard.contains_key(&ino) {
            shard.clear();
        }
        shard.insert(ino, mark)
    }

    /// Whether this process vouches for the pages the kernel keeps of `ino`: an open of it keeps
    /// them (`FOPEN_KEEP_CACHE`).
    pub(super) fn keeps(&self, ino: u64) -> bool {
        locked(self.shard(ino)).get(&ino) == Some(&Mark::Vouched)
    }

    /// Has the kernel drop the attributes of `ino`, now, on this thread: before the answer to an
    /// open of it that does not keep its pages. It waits on no page.
    #[cfg(target_os = "linux")]
    pub(super) fn drop_attrs(&self, ino: u64) {
        let device = locked(&self.teller.notifier)
            .as_ref()
            .map(|notifier| Arc::clone(&notifier.device));
        if let Some(device) = device {
            inval(device.as_ref(), ino, -1);
        }
    }

    /// An answer to an open of `ino` that does not keep its pages is about to be written, after
    /// [`Pages::drop_attrs`]: once the kernel takes it, it drops them, and every page of it from
    /// then on is one this process served. Another open of it answered from now on keeps its
    /// pages, even one whose answer the kernel takes before this one's: what it reads before the
    /// opener of this one has the pages dropped may be what the kernel kept, as when the other
    /// open is answered after this one is taken and before that opener drops them.
    pub(super) fn vouch(&self, ino: u64) {
        self.mark(ino, Mark::Vouched);
    }

    /// The kernel did not take the answer to the open of `ino` [`Pages::vouch`] was for: it dropped
    /// nothing, and this process vouches for its pages no longer. A doubt since is kept.
    pub(super) fn unvouch(&self, ino: u64) {
        let mut shard = locked(self.shard(ino));
        if shard.get(&ino) == Some(&Mark::Vouched) {
            let _ = shard.remove(&ino);
        }
    }

    /// A read or an open of `ino` was answered `EIO`: this process vouches for its pages no
    /// longer, and the kernel is told to drop them and its attributes. Whether this is the first
    /// doubt since it was last vouched for (once a process, for a file never vouched for).
    pub(super) fn doubt(&self, ino: u64) -> bool {
        let first = self.mark(ino, Mark::Doubted) != Some(Mark::Doubted);
        if first {
            self.queue(ino);
        }
        first
    }

    /// `ino` is read through a handle the process before this one gave out: the kernel is told to
    /// drop what it kept of it, unless this process vouches for it.
    pub(super) fn distrust(&self, ino: u64) {
        if !self.keeps(ino) {
            self.queue(ino);
        }
    }

    /// Has the thread drop the pages and the attributes of `ino`, now or once that does not wait.
    fn queue(&self, ino: u64) {
        self.teller.queue(ino);
    }

    /// Returns once every notification asked for has been written.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn settled(&self) {
        let Some(pending) = locked(&self.teller.notifier)
            .as_ref()
            .map(|n| Arc::clone(&n.pending))
        else {
            return;
        };
        let count = locked(&pending.count);
        let _settled = pending
            .none
            .wait_while(count, |count| *count > 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

// The tests tell through a `tsfuse` descriptor, which is Linux's alone. `cfg(test)` stands alone,
// as in `treefs/mod.rs`, so that clippy takes the module for tests.
#[cfg(test)]
#[cfg(target_os = "linux")]
#[path = "pages_tests.rs"]
mod tests;
