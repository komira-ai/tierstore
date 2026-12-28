//! The lock of the cache directory, and the mode it decides.
//!
//! Two processes may have one cache directory open at once: a new release is started beside the
//! one that runs, and the old one exits when it has drained. Only one of them may write to the
//! directory. The one that holds the exclusive lock on `<path>/.lock` is read-write; the other is
//! read-only until the kernel frees the lock (the holder exited or crashed) and it takes it
//! itself. Nothing tells it to: [`LocalCache::tick`] tries the lock, and [`LocalCache::hold`]
//! calls it on an interval until it is halted.
//!
//! A read-only cache serves from `obj/` the hits its scan found, or the objects of the saved index
//! it loaded (module `saved_index`), each checked against its files; it sends every miss and every
//! write to the upstream, and starts no fill, no keep, no eviction pass and no write of file times.
//! It creates, changes and removes nothing in the directory; one that handed its lock over writes
//! the saved index once, when its writes have ended (`handing.rs`). An object the holder publishes
//! after the scan, or after the last write of the saved index, is not in the index of the
//! read-only cache: it is a miss, answered from the upstream.
//!
//! A write-through delete or put sent to a read-only cache goes to the upstream, and the cache
//! forgets the object in its index, so a read of it goes to the upstream too. The holder's files
//! for it stay: the cache notes the name (at most `CacheConfig::forget_limit` names, 65536 by
//! default; past that it notes only that there were too many). When it takes the lock it removes
//! those files after it has listed the objects, before it is read-write, or, if there were too many, removes
//! every object file and starts with an empty index. What remains: the holder itself still
//! serves its cached copy of such an object, on the connections it is draining, until it exits.
//! That window ends with its drain, and a read-only cache cannot shorten it.
//!
//! Taking the lock runs what a start of a lone cache runs: it empties `.stage/` (the fills of
//! the one that held the lock are not kept), loads the saved index the holder wrote as it gave
//! the directory up (module `saved_index`) or, where that file is not loaded, reads `obj/` again
//! with deletes (a sidecar whose data file was never linked is the middle of a publish that did
//! not finish), and replaces the index; only then does the cache say it is read-write. The first
//! take after a read-only open that read `obj/` and that loads no saved index reads again only
//! the directories of `obj/` that changed since the open read them, and keeps
//! the open's reading of the others (`rescan.rs`), so that the take of a large cache is as long
//! as the holder's changes since the open, not as the cache. The holder checks, at every tick, that
//! `.lock` still leads to the file it holds: a file that was replaced is a lock that nothing
//! else looks at, so the cache lets it go, is read-only again, and takes the new file when it
//! can. A fill that is running then writes nothing more: it remembers the number of times the
//! cache lost the lock when it started (the generation), and asks before it makes its staging
//! file, before each chunk, inside the publish before the first change to the directory and
//! before the rename, and before the index. The names of the staging files start with a prefix of
//! the cache, so a cache never removes the staging file of another. The loss is noticed by a
//! tick, once a second at most: until then the cache still believes it holds the lock. A fill
//! that linked its object into the directory and then finds the lock lost removes the data file
//! and the sidecar it linked (the one delete a cache makes in a directory it does not own: the
//! names are its own). What is left of the window is a whole, valid object that is on the disk
//! for the moments until that removal, and the staging file of a fill, which is its own.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Notify, watch};

use crate::server::lock::{self, LockFile};

use super::evict::joined;
use super::extents;
use super::index::Index;
use super::layout::Whole;
use super::metrics::add;
use super::rescan::{self, Listing, Snapshot};
use super::{Inner, LocalCache, layout, locked, pins, saved_index};

/// The rounds a take makes at most to remove the files of the names noted while it ran.
const MAX_ROUNDS: u32 = 8;

/// The name of the lock file in the cache directory.
pub(super) const LOCK: &str = ".lock";

/// Whether a cache may write to its directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// It holds the lock, or takes none: it fills, keeps, evicts and stamps files.
    ReadWrite,
    /// Another process holds the lock: it serves hits from the directory and writes nothing to
    /// it.
    ReadOnly,
}

impl Mode {
    /// The word `/readyz` says: `read-write` or `read-only`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::ReadWrite => "read-write",
            Mode::ReadOnly => "read-only",
        }
    }
}

/// What one [`LocalCache::tick`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    /// The cache holds the lock and the lock file is the one at the path, or it takes no lock.
    Held,
    /// The cache found the lock free and took it: it read the directory again (what changed since
    /// its open, at its first take) and is now read-write.
    Took,
    /// Another process holds the lock; the cache is read-only.
    Waiting,
    /// The lock file at the path is not the file the cache holds: it let the lock go and is
    /// read-only until it takes the lock again.
    Lost,
}

/// How a cache stands to the lock of its directory.
pub(super) enum Standing {
    /// The cache takes no lock and is read-write.
    Lockless,
    /// Another process holds the lock: the cache is read-only and tries it at every tick.
    Waiting,
    /// The cache holds the lock and is read-write.
    Holding(LockFile),
    /// The cache handed its writes to a successor (`handing.rs`): it is read-only for good and
    /// never tries the lock again. A lock it held is kept, disarmed, so that it is closed and not
    /// unlocked when the cache is dropped.
    Handed(Option<LockFile>),
}

/// The objects a read-only cache was told, by a write-through delete or put, are gone or
/// replaced at the upstream, by the name of their files. The files are the holder's and stay
/// where they are, so the cache must not trust them when it takes the lock.
#[derive(Default)]
struct Forgotten {
    names: HashSet<String>,
    /// More names than the limit were noted: the cache does not know which, so it trusts no
    /// file.
    overflowed: bool,
}

impl Forgotten {
    /// Notes `hex`, or, if `limit` names are noted already, that there are too many to note.
    fn note(&mut self, hex: &str, limit: usize) {
        if self.overflowed {
            return;
        }
        if self.names.len() >= limit {
            self.overflowed = true;
            self.names.clear();
        } else {
            let _ = self.names.insert(hex.to_owned());
        }
    }

    /// Whether nothing is noted.
    fn is_empty(&self) -> bool {
        // Both are looked at: an overflow has no names, and no names is not nothing noted.
        self.names.is_empty() & !self.overflowed
    }

    /// Notes what `other` notes as well.
    fn merge(&mut self, other: Forgotten) {
        self.overflowed |= other.overflowed;
        if self.overflowed {
            self.names.clear();
        } else {
            self.names.extend(other.names);
        }
    }
}

/// What a take of the write role read of the directory: the saved index, or the objects listed
/// and the entries by extents scanned, with why the saved index was not loaded.
enum Read {
    Loaded(Vec<saved_index::Saved>),
    Listed(Box<(Listing, Vec<Whole>, Vec<extents::files::Found>, String)>),
}

/// What a take says of how it read the directory: the saved index loaded, or what it listed and
/// why it did not load the saved index.
type Said = Result<(), (Listing, String)>;

impl Read {
    /// Keeps the entries of the names `keep` says yes to, and leaves out the others.
    fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        match self {
            Read::Loaded(entries) => entries.retain(|saved| keep(saved_index::name_of(saved))),
            Read::Listed(listed) => listed.1.retain(|found| keep(&found.hex)),
        }
    }

    /// Whether no object is left (entries by extents are not counted, as the take never counted
    /// them).
    fn is_empty(&self) -> bool {
        match self {
            Read::Loaded(entries) => !entries.iter().any(saved_index::is_whole),
            Read::Listed(listed) => listed.1.is_empty(),
        }
    }

    /// The index the take makes of what it read, without what `distrust` says no to (the files of
    /// such an entry by extents are removed); and what it says. It has no pins: the take carries
    /// the cache's own into it (`pins::carry`).
    fn index(self, inner: &Inner, removed: u64, distrust: &dyn Fn(&str) -> bool) -> (Index, Said) {
        let root = &inner.config.path;
        match self {
            Read::Loaded(entries) => {
                let (gone, entries): (Vec<_>, Vec<_>) = entries
                    .into_iter()
                    .partition(|saved| distrust(saved_index::name_of(saved)));
                for saved in gone {
                    extents::files::remove(root, saved_index::name_of(&saved));
                }
                add(&inner.counters.discarded_at_start, removed);
                (saved_index::index_of(entries, true), Ok(()))
            }
            Read::Listed(listed) => {
                let (listing, found, partials, why) = *listed;
                add(
                    &inner.counters.discarded_at_start,
                    listing.discarded + removed,
                );
                let index = extents::build_index(root, found, partials, distrust);
                (index, Err((listing, why)))
            }
        }
    }
}

/// The lock a cache holds, if any, and the mode that follows from it.
pub(super) struct Hold {
    standing: Mutex<Standing>,
    /// Read on every request, so it is not behind the mutex that a scan holds for its length.
    read_write: AtomicBool,
    /// Counts the times the cache lost the lock. A fill remembers the number it started under
    /// and gives up when it is not the number now, so that a fill of a time the cache held the
    /// directory does not write to it after another cache holds it.
    generation: AtomicU64,
    /// Taken before `read_write` is read by whoever acts on it, and held by [`Inner::promote`]
    /// from its last look at the notes until `read_write` is set: a delete is noted before the
    /// promotion looks at the notes, or finds the cache read-write and removes the files itself.
    forgotten: Mutex<Forgotten>,
    /// The mode, for whoever acts when it changes (the put ingest serves while the cache is
    /// read-write, and the mount provider's socket as `LocalCache::provider_socket` says): set by
    /// the tick that changes `read_write`.
    mode: watch::Sender<Mode>,
    /// Whether the process this cache's lock was handed over from still holds a descriptor of
    /// it: until it is gone the lock is offered to no successor (`handing.rs`).
    inherited: AtomicBool,
    /// Whether a predecessor handed this cache its lock at `ready` and this cache takes the
    /// write role at the predecessor's `written` (`LocalCache::promise_write_role`): the mount
    /// provider's socket is served from then on, read-only as the cache still is. Cleared once
    /// the cache is read-write (`Inner::promote`).
    pub(super) promised: AtomicBool,
    /// What the read-only open saw of each directory of objects, for the first take of the write
    /// role, which reads again only the directories that changed since (`rescan`); taken by it.
    snapshot: Mutex<Option<Snapshot>>,
    /// The lock a cache took at its open and left for its first tick, which takes the write role
    /// with it (`CacheConfig::defer_take`): the cache is read-only until then, and no other
    /// process takes the directory meanwhile.
    pub(super) deferred: Mutex<Option<LockFile>>,
    /// What [`Inner::promote`] calls once the cache holds the directory and before it says
    /// read-write on `mode` ([`LocalCache::before_read_write`]): one for each tree store opened
    /// over the cache; a call that answers false (its store is gone) is let go.
    readying: Mutex<Vec<Readying>>,
    /// Calls a test makes at fixed points of the take and of a delete, to order them.
    #[cfg(test)]
    pub(super) trace: Mutex<Trace>,
    /// What the last take read, for a test: the directories of objects, those read again, and
    /// the objects read again.
    #[cfg(test)]
    pub(super) taken: Mutex<Option<Taken>>,
}

/// What a take read: the directories of objects there were, the directories it read again, and
/// the objects whose sidecars it read again.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct Taken {
    pub dirs: usize,
    pub read_dirs: usize,
    pub read_objects: usize,
}

/// A call [`Inner::promote`] makes before the cache says read-write: whether it is to be made
/// again at the next promotion.
pub(in crate::server) type Readying = Box<dyn Fn() -> bool + Send + Sync>;

/// A call a test asks to be made at a point.
#[cfg(test)]
pub(super) type Hook = Arc<dyn Fn() + Send + Sync>;

/// The points of [`Trace`].
#[cfg(test)]
#[derive(Default)]
pub(super) struct Trace {
    /// In `drop_entry`, between asking whether the files may be removed and removing the index
    /// entry.
    pub(super) between_delete_steps: Option<Hook>,
    /// In a fill, after the object was published and before the cache asks whether it still
    /// owns the directory.
    pub(super) after_publish: Option<Hook>,
    /// In `promote`, in each round, after the files to remove were chosen and before they are
    /// removed.
    pub(super) promote_round: Option<Hook>,
    /// In `hold`, after each tick of the loop.
    pub(super) after_tick: Option<Hook>,
    /// In `hold`, once the loop was halted, before the last write of the saved index.
    pub(super) at_halt: Option<Hook>,
    /// In a read that found the file of an entry gone or short, before it drops the entry.
    pub(super) before_lost_drop: Option<Hook>,
}

impl Hold {
    /// A receiver of the mode: it holds the mode now, and is woken at each change.
    pub(super) fn subscribe(&self) -> watch::Receiver<Mode> {
        self.mode.subscribe()
    }

    /// The receivers of the mode now.
    #[cfg(test)]
    pub(super) fn watchers(&self) -> usize {
        self.mode.receiver_count()
    }

    pub(super) fn new(standing: Standing, snapshot: Option<Snapshot>) -> Self {
        let read_write = !matches!(standing, Standing::Waiting);
        Self {
            standing: Mutex::new(standing),
            snapshot: Mutex::new(snapshot),
            deferred: Mutex::new(None),
            read_write: AtomicBool::new(read_write),
            generation: AtomicU64::new(0),
            forgotten: Mutex::new(Forgotten::default()),
            mode: watch::channel(if read_write {
                Mode::ReadWrite
            } else {
                Mode::ReadOnly
            })
            .0,
            inherited: AtomicBool::new(false),
            promised: AtomicBool::new(false),
            readying: Mutex::new(Vec::new()),
            #[cfg(test)]
            trace: Mutex::new(Trace::default()),
            #[cfg(test)]
            taken: Mutex::new(None),
        }
    }
}

/// Removes the file at `path`; one that is not there is removed already.
pub(super) fn remove_if_there(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => Err(why),
        _ => Ok(()),
    }
}

impl Inner {
    /// Whether the cache may write to its directory.
    pub(super) fn read_write(&self) -> bool {
        self.hold.read_write.load(Ordering::SeqCst)
    }

    /// The number of times the cache lost the lock; a fill takes it when it starts.
    pub(super) fn generation(&self) -> u64 {
        self.hold.generation.load(Ordering::SeqCst)
    }

    /// Whether a fill that started when [`generation`](Self::generation) was `generation` may
    /// still write to the directory: the cache is read-write and has not lost the lock since.
    /// The lock is noticed lost by a tick, once a second at most, so a write that is under way
    /// when the lock file is replaced can still finish: the window is one tick and the step of
    /// the fill that is running.
    pub(super) fn owns(&self, generation: u64) -> bool {
        self.read_write() && self.generation() == generation
    }

    /// The lock file of the directory.
    fn lock_path(&self) -> PathBuf {
        self.config.path.join(LOCK)
    }

    /// One try of the lock, and the write of the saved index if the cache holds the lock and it is
    /// due; see [`LocalCache::tick`].
    pub(super) fn tick(&self) -> io::Result<Tick> {
        let outcome = self.try_lock();
        if matches!(outcome, Ok(Tick::Held | Tick::Took)) {
            self.save_index(false);
        }
        outcome
    }

    /// One try of the lock.
    fn try_lock(&self) -> io::Result<Tick> {
        let mut standing = locked(&self.hold.standing);
        if let Standing::Holding(file) = &*standing {
            if file.is_current() {
                return Ok(Tick::Held);
            }
            *standing = Standing::Waiting;
            // The generation first: a fill that sees the cache read-only has the old number.
            let _ = self.hold.generation.fetch_add(1, Ordering::SeqCst);
            self.hold.read_write.store(false, Ordering::SeqCst);
            let _ = self.hold.mode.send_replace(Mode::ReadOnly);
            return Ok(Tick::Lost);
        }
        match *standing {
            Standing::Lockless => return Ok(Tick::Held),
            // Handed over for good: the lock is the successor's.
            Standing::Handed(_) => return Ok(Tick::Waiting),
            Standing::Waiting | Standing::Holding(_) => {}
        }
        // A lock taken at the open is used if its file is still the one at the path.
        let deferred = locked(&self.hold.deferred).take();
        let file = match deferred.filter(LockFile::is_current) {
            Some(file) => file,
            None => match lock::try_take(&self.lock_path())? {
                Some(file) => file,
                None => return Ok(Tick::Waiting),
            },
        };
        // The lock is held from here, and dropped with `file` if the directory cannot be made
        // ready: the next tick tries again.
        self.promote()?;
        *standing = Standing::Holding(file);
        Ok(Tick::Took)
    }

    /// Whether the files of `hex` may be removed now: the cache is read-write. A read-only cache
    /// notes the name instead, for [`promote`](Self::promote), and removes nothing.
    ///
    /// The holder of the directory may go on serving its copy on the connections it is
    /// draining, until it exits; that window ends with its drain, and nothing here can end it.
    pub(super) fn may_delete(&self, hex: &str) -> bool {
        let mut forgotten = locked(&self.hold.forgotten);
        if self.read_write() {
            return true;
        }
        forgotten.note(hex, self.config.forget_limit);
        false
    }

    /// What taking the lock does to the directory and the index, and then makes the cache
    /// read-write: the flag first, then the calls of [`LocalCache::before_read_write`] (the tree
    /// store reads the directory again), then the mode, which the requests that wait for the
    /// write role watch. [`LocalCache::mode`] says read-write from the flag on.
    ///
    /// It empties `.stage/` and lists the whole objects of `obj/`, deleting what is not whole: the
    /// first take after a read-only open reads again only the directories that changed since the
    /// open and takes the objects of the others from the index (`rescan`); any other take reads
    /// every directory. It reads `extents-v1/` with deletes. Then it removes the files of the
    /// objects a delete or put through this cache, while it was read-only, said are gone or
    /// replaced at the upstream, and leaves them out of the index; if more were noted than the
    /// limit holds, it removes every object and the index starts empty. Nothing is trusted that
    /// the holder left for a name that was deleted. It says on stderr what it read and how long
    /// it took.
    ///
    /// The notes are taken out of the cache first and the files are removed without holding the
    /// lock on them, since a delete on a request waits for that lock. What was noted meanwhile
    /// is taken and removed in the next round, and the round that finds nothing noted flips the
    /// mode while it holds the lock.
    fn promote(&self) -> io::Result<()> {
        let root = &self.config.path;
        let started = self.clock.now();
        // Looked at before `.stage/` is emptied, which changes it.
        let stage = saved_index::stage_stamp(root);
        let saved = saved_index::load_held(root, stage);
        saved_index::remove_leftovers(root, false);
        pins::remove_earlier_file(root);
        let removed = layout::clear_stage(root)?;
        let snapshot = locked(&self.hold.snapshot).take();
        let mut read = match saved {
            Ok(entries) => Read::Loaded(entries),
            Err(why) => {
                let mut listing = match &snapshot {
                    Some(snapshot) => self.list_changed(snapshot)?,
                    None => Listing::of(layout::scan(root, &self.config.content_addressed)?),
                };
                let found = std::mem::take(&mut listing.listed);
                let partials = extents::scan(&self.config, &self.counters, &found, true);
                Read::Listed(Box::new((listing, found, partials, why)))
            }
        };
        drop(snapshot);
        let mut pending = std::mem::take(&mut *locked(&self.hold.forgotten));
        let mut rounds = 0;
        loop {
            rounds += 1;
            read.retain(|hex| !(pending.overflowed || pending.names.contains(hex)));
            #[cfg(test)]
            self.trace_promote_round();
            if let Err(why) = self.remove_noted(&pending) {
                // The names are noted again, so that the next try removes what is left.
                locked(&self.hold.forgotten).merge(pending);
                return Err(why);
            }
            let mut forgotten = locked(&self.hold.forgotten);
            // Nothing noted, or nothing left that a note could be about: flip.
            if forgotten.is_empty() || read.is_empty() {
                let distrust = |hex: &str| pending.overflowed || pending.names.contains(hex);
                let (index, said) = read.index(self, removed, &distrust);
                let held = (index.len(), index.partials.len());
                let loaded = said.is_ok();
                let stood = loaded.then_some(stage);
                *locked(&self.saved) = rescan::written_after(&index, stood, self.clock.now());
                pins::carry(&mut locked(&self.index), index);
                *forgotten = Forgotten::default();
                let _ = self.hold.read_write.swap(true, Ordering::SeqCst);
                self.reconcile_due.store(loaded, Ordering::SeqCst);
                // A delete from here on finds the cache read-write and removes the files itself.
                drop(forgotten);
                let listed = self.clock.now();
                // What reads the directory beside the cache (the tree store) reads it now, so
                // that whoever waits for the mode finds it as the holder left it. A call that
                // panics is kept and the take goes on, so the flag set above never stays true
                // with the lock let go.
                locked(&self.hold.readying).retain(|call| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).unwrap_or_else(
                        |_| {
                            tracing::warn!(
                                "tierstore: a call before the cache said read-write panicked"
                            );
                            true
                        },
                    )
                });
                // A hand-over's promise ends here: a lock lost later closes the provider's
                // socket, as on any cache that is not read-write.
                self.hold.promised.store(false, Ordering::SeqCst);
                let _ = self.hold.mode.send_replace(Mode::ReadWrite);
                self.say_taken(&said, held, (started, listed));
                return Ok(());
            }
            pending = std::mem::take(&mut *forgotten);
            // Deletes that keep arriving do not keep the take waiting: after the last round
            // the rest is treated as an overflow, which removes every object that is left,
            // and the round after it has no object left and flips. That is the safe side of
            // the same rule as a full list: a cache that is emptied is cold, not wrong.
            if rounds >= MAX_ROUNDS {
                pending.overflowed = true;
            }
        }
    }

    /// Removes the files of the names `noted`, or of every object if more were noted than the
    /// limit holds. A name's files are removed whether the take listed the object or not: the
    /// index a read-only open made, which the take keeps the objects of a directory that did not
    /// change from, no longer has the names it forgot.
    fn remove_noted(&self, noted: &Forgotten) -> io::Result<()> {
        let root = &self.config.path;
        if noted.overflowed {
            // The saved index names the objects removed: a start after a crash must not load it.
            saved_index::remove_leftovers(root, true);
            return layout::clear_objects(root);
        }
        for hex in &noted.names {
            remove_if_there(&layout::data_path(root, hex))?;
            remove_if_there(&layout::meta_path(root, hex))?;
        }
        Ok(())
    }

    /// Says on stderr what the take read and how long it took: `held` objects and entries by
    /// extents in the index it made, and the clock when it began and when it had listed them
    /// (the rest is the calls before the cache said read-write).
    fn say_taken(&self, said: &Said, held: (usize, usize), (started, listed): (u64, u64)) {
        let now = self.clock.now();
        let (took, beside) = (now.saturating_sub(started), now.saturating_sub(listed));
        let path = self.config.path.display();
        let listing = match said {
            Ok(()) => {
                tracing::info!(
                    "tierstore: local cache at {path}: took the write role in {took} ms: loaded \
                     the saved index, {} objects, {} entries by extents; the stores beside it \
                     read the directory in {beside} ms of that",
                    held.0,
                    held.1,
                );
                return;
            }
            Err(listed) => listed,
        };
        let (listing, why) = (&listing.0, &listing.1);
        #[cfg(test)]
        {
            *locked(&self.hold.taken) = Some(Taken {
                dirs: listing.dirs,
                read_dirs: listing.read_dirs,
                read_objects: listing.read_objects,
            });
        }
        tracing::info!(
            "tierstore: local cache at {path}: took the write role in {took} ms: {} objects, {} of \
             them read from {} of {} directories of objects (the rest as the open read them), {} \
             entries by extents; the stores beside it read the directory in {beside} ms of that; \
             the saved index was not loaded: {why}",
            held.0,
            listing.read_objects,
            listing.read_dirs,
            listing.dirs,
            held.1,
        );
    }

    /// Sets the calls a test makes at the points of [`Trace`].
    #[cfg(test)]
    pub(super) fn set_trace(&self, trace: Trace) {
        *locked(&self.hold.trace) = trace;
    }

    /// Makes the call a test set between the two steps of a delete, if there is one.
    #[cfg(test)]
    pub(super) fn trace_between_delete_steps(&self) {
        let hook = locked(&self.hold.trace).between_delete_steps.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Makes the call a test set for each round of the take, if there is one.
    #[cfg(test)]
    fn trace_promote_round(&self) {
        let hook = locked(&self.hold.trace).promote_round.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Makes the call a test set for after each tick of the loop, if there is one.
    #[cfg(test)]
    fn trace_after_tick(&self) {
        let hook = locked(&self.hold.trace).after_tick.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Makes the call a test set for the halt of the loop, if there is one.
    #[cfg(test)]
    fn trace_at_halt(&self) {
        let hook = locked(&self.hold.trace).at_halt.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Makes the call a test set before the drop of an entry whose file a read found gone or short,
    /// if there is one.
    #[cfg(test)]
    pub(super) fn trace_before_lost_drop(&self) {
        let hook = locked(&self.hold.trace).before_lost_drop.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Makes the call a test set for after a publish, if there is one.
    #[cfg(test)]
    pub(super) fn trace_after_publish(&self) {
        let hook = locked(&self.hold.trace).after_publish.clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// The line the process says on stderr of a tick, if the tick changed anything.
    pub(super) fn describe(&self, outcome: &io::Result<Tick>) -> Option<String> {
        let path = self.config.path.display();
        match outcome {
            Ok(Tick::Took) => Some(format!("local cache at {path}: took the lock, read-write")),
            Ok(Tick::Lost) => Some(format!(
                "local cache at {path}: the lock file was replaced; read-only until the lock \
                 is taken again"
            )),
            Ok(Tick::Held | Tick::Waiting) => None,
            Err(why) => Some(format!("local cache at {path}: the lock: {why}")),
        }
    }
}

impl LocalCache {
    /// Has `call` made each time the cache takes the write role (a take of the lock at a tick, or
    /// of a lock handed over), after the cache can write to its directory and before it says
    /// read-write on [`watch_mode`](Self::watch_mode): a request that waits for the mode finds
    /// what `call` did done. `call` answers whether it is to be made at the next take as well. It
    /// runs on the thread of the take, which may block, while the take holds the cache's standing.
    pub(in crate::server) fn before_read_write(&self, call: Readying) {
        locked(&self.inner.hold.readying).push(call);
    }

    /// Whether the cache may write to its directory now.
    #[must_use]
    pub fn mode(&self) -> Mode {
        if self.inner.read_write() {
            Mode::ReadWrite
        } else {
            Mode::ReadOnly
        }
    }

    /// One try of the lock, and the write of the saved index when it is due, which blocks the
    /// thread for as long as the scan it may run, or that write, takes:
    /// call it from a thread that may block. A cache that holds the lock checks that the lock
    /// file is still the one at the path ([`Tick::Held`], or [`Tick::Lost`] if it is not); a
    /// read-only one tries to take the lock without waiting ([`Tick::Waiting`], or [`Tick::Took`]
    /// after it emptied `.stage/`, read `obj/` again (the directories that changed since its
    /// open, at its first take) and replaced its index, which keeps the pins it held of the
    /// objects it still has). A cache opened
    /// with [`open`](Self::open) takes no lock and is always [`Tick::Held`].
    ///
    /// # Errors
    /// What the system said about the lock file, or about emptying `.stage/` and reading
    /// `obj/` after the lock was taken; the lock is let go and the next tick tries again.
    pub fn tick(&self) -> io::Result<Tick> {
        self.inner.tick()
    }

    /// Calls [`tick`](Self::tick) every `interval` until `halt` is notified, and then writes the
    /// saved index, as the cache gives up the lock. A tick runs on a thread of the blocking pool
    /// (the work lane), so nothing waits on the lock inside a request or on the runtime.
    /// What a tick changed, and what went wrong, is said on stderr.
    ///
    /// The first tick comes one `interval` after the call, but for a cache that holds the lock it
    /// took at its open and left for its first tick (`CacheConfig::defer_take`, a start after a
    /// crash): its first tick runs at once, so that the write role, which only that tick takes,
    /// is not a further `interval` away. A `halt` notified before the call still ends the loop
    /// before any tick.
    pub async fn hold(&self, interval: Duration, halt: Arc<Notify>) {
        let mut at_once = self.holds_deferred();
        loop {
            // No timer for a tick at once: one of no length still waits for the next millisecond.
            let pause = (!std::mem::take(&mut at_once)).then_some(interval);
            tokio::select! {
                biased;
                () = halt.notified() => break,
                () = async {
                    if let Some(pause) = pause {
                        tokio::time::sleep(pause).await;
                    }
                } => {}
            }
            let inner = Arc::clone(&self.inner);
            let ticking = crate::blocking::work(move || {
                let outcome = inner.tick();
                inner.describe(&outcome)
            });
            // A tick that panicked or was cancelled is logged; the loop goes on to the next.
            if let Some(line) = joined(ticking.await, "a hold tick").flatten() {
                tracing::info!("tierstore: {line}");
            }
            // After a load of the saved index, the check of the directory runs behind the
            // serving, on a thread of the blocking pool (the work lane): the ticks go on
            // meanwhile.
            if self.inner.read_write() && self.inner.reconcile_due.swap(false, Ordering::SeqCst) {
                let inner = Arc::clone(&self.inner);
                drop(crate::blocking::spawn_work(move || inner.reconcile()));
            }
            #[cfg(test)]
            self.inner.trace_after_tick();
        }
        #[cfg(test)]
        self.inner.trace_at_halt();
        // Halted: the cache gives up the lock, and the next holder reads the index.
        self.inner.save_index(true);
    }
}

#[path = "handing.rs"]
mod handing;

pub(in crate::server) use handing::SocketRole;
