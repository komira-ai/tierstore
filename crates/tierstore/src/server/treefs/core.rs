//! The core of `tierstore fs`: the operations of a filesystem on inode numbers, answered from the
//! attached trees, with no protocol in it. The FUSE frontend (`node_fs.rs`) decodes the kernel's
//! requests into these calls; a test makes them directly.
//!
//! A frontend uses the core in one of two ways. With opens: [`Core::open`] gives a handle and
//! [`Core::release`] closes it, and every lookup the kernel makes is counted until it is forgotten
//! ([`Core::forget`]), so that a detached tree leaves memory as soon as the kernel holds none of
//! its inodes. By inode alone (`core/served.rs`): no handle, no open and no count, because the
//! protocol has no open, release or forget; a tree leaves memory when it is detached.
//! `Settings::count_lookups` chooses. Either way a detached
//! tree that no request has named for `fs.tree_idle_secs` leaves memory at the sweep for idle
//! trees, whatever inodes of it the kernel holds, and is read again when one is named
//! (`core/memory.rs`): the trees in memory are those attached and those detached lately.
//!
//! The namespace is the mount's root (`ino::ROOT`), `trees/` (`ino::TREES`) and the directories
//! above the fs locations of the node's placements (`core/placed.rs`); `trees/` holds nothing:
//! no tree is attached by its digest, and a lookup of any name in it is `ENOENT`. The trees of the
//! node's placements appear at their fs locations, below the root, and are read from the node's
//! tree store (`core/placed.rs`); a lookup that finds one attaches it with no run
//! (`core/implicit.rs`), until it has been idle for `fs.tree_idle_secs`. Every inode number of a
//! tree is derivable (`ino.rs`), so a tree that is not in memory is read again, from the table of
//! tree numbers and the tree store, whenever a request names one of its inodes.
//!
//! The core holds no bytes of a file. A file of a placed tree is read only through the tree's
//! session of the read path (`core/served.rs`): an open of one answers a handle that names the
//! session, and a frontend reads through it; a file of a tree with no session is `EIO` to open
//! (and to read, on a frontend that opens nothing), said on stderr.

use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
#[cfg(any(target_os = "linux", test))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, mpsc};
use std::time::Duration;

use crate::Clock;

use crate::tree_manifest::{EntryKind, TreeDigest, TreeEntry};

use super::attach::Attachments;
#[cfg(any(target_os = "linux", test))]
use super::handle;
use super::in_process::InProcess;
use super::ino;
use super::locked;
#[cfg(target_os = "linux")]
use super::put::space::PutSpace;
use super::table::TreeTable;
use super::tree::Tree;
#[cfg(any(target_os = "linux", test))]
use handles::Handles;
use loaded::{Loaded, Trees};
use memory::Reads;
use places::PlaceLocks;

/// How long the kernel may keep what it was told below a tree's root: the longest it keeps, about
/// a year. Everything there is immutable.
pub(super) const TREE_TTL: Duration = Duration::from_secs(32_000_000);

/// The modification time of every entry of a tree, in seconds since the epoch: the value the
/// executor's materialisation uses (`FIXED_MTIME`, D10).
pub(super) const FIXED_MTIME: u64 = 1_790_000_000;

/// The mode of a directory of the namespace: anyone may pass through, nobody lists.
const NAMESPACE_MODE: u16 = 0o711;

/// Why a request was not done, in the words of the errno the kernel is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Errno {
    /// `ENOENT`.
    NoEnt,
    /// `EACCES`: a listing of the namespace.
    Acces,
    /// `ENOTDIR`.
    NotDir,
    /// `EISDIR`.
    IsDir,
    /// `EINVAL`.
    Inval,
    /// `EIO`: a fill failed, or a tree could not be read.
    Io,
    /// `EROFS`: a request that would change a tree.
    #[cfg(any(target_os = "linux", test))]
    RoFs,
}

/// What kind of entry an inode is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Dir,
    File,
    Symlink,
}

/// The attributes of an inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Attr {
    pub ino: u64,
    pub kind: Kind,
    pub size: u64,
    /// The permission bits.
    pub perm: u16,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
}

/// An inode, and how long the kernel may keep the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub attr: Attr,
    pub ttl: Duration,
}

/// The answer to a lookup.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Looked {
    /// The name leads to this inode.
    Found(Entry),
    /// The name is not there below a tree's root, and will not be for as long as the answer says.
    Absent(Duration),
}

/// An entry of a directory.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct DirItem {
    pub name: String,
    pub entry: Entry,
}

/// An open file.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
enum Handle {
    /// A file of no bytes: nothing to read.
    Empty,
    /// A file of a tree served from the read path (`core/served.rs`): the frontend reads it
    /// through the tree's session, never through [`Core::read`].
    #[cfg(target_os = "linux")]
    Served(served::Served),
}

/// What the state lock guards: the attachments. A request that names a tree in memory does not
/// take it (`core/loaded.rs`).
#[derive(Debug)]
struct State {
    attachments: Attachments,
}

/// The settings of a core that are not the other parts it is made of.
#[derive(Clone)]
pub(super) struct Settings {
    pub owner: (u32, u32),
    pub cache_path: PathBuf,
    /// The id of this mount, which the node's holds of the placements are made under.
    pub mount_id: String,
    /// How many processes have served this connection, this one included (`init_record`): in the
    /// numbers of the file handles this core gives out.
    #[cfg(any(target_os = "linux", test))]
    pub generation: u32,
    /// Whether the lookups of a tree's inodes are counted, so that a detached tree leaves memory
    /// when they are all forgotten (a frontend that is told of forgets), or else at the sweep for
    /// idle trees. If not, a tree is dropped when it is detached.
    pub count_lookups: bool,
    /// How long a tree a lookup attached stays attached with no request naming it
    /// (`fs.tree_idle_secs`).
    pub tree_idle: Duration,
    /// The most bytes of tree lists kept mapped, at start (`fs.tree_list_ram_bytes`, `lists.rs`).
    pub tree_list_ram_bytes: u64,
    /// The clock the use of a tree is told by, in milliseconds: only its differences count.
    pub clock: Arc<dyn Clock>,
}

/// The core.
pub(in crate::server) struct Core {
    settings: Settings,
    fills: Arc<InProcess>,
    table: TreeTable,
    /// The attachments, for short looks and changes: never held across a write of the attachments
    /// file or a call of the cache.
    state: Mutex<State>,
    /// The trees in memory, read with no lock (`core/loaded.rs`).
    trees: Trees,
    /// The path of each directory above the fs locations that a lookup found, by inode number.
    dirs: bounded::KnownDirs,
    /// Held by a lookup that attaches a tree, and by the sweep for idle trees and the release of a
    /// list, for the work that changes the table of tree numbers or the attachments: so that
    /// `Core::hold` waits for that work and none starts after it. Not held across a call of the
    /// cache, nor while a tree is read.
    lifecycle: Mutex<()>,
    /// The locks of the settling of the trees' holds and of the holds of the placements
    /// (`core/places.rs`): a settling is never made after the end of an attachment it saw, and a
    /// tree attached again is not given back.
    places: PlaceLocks,
    /// Read by an idle detach from its decision under the lifecycle lock to the end of its giving
    /// back of holds, which it makes after it released that lock, and written by `Core::hold`: so
    /// a hold waits for the givings back of the detaches already decided, and none of this process
    /// follows the holds of a successor. Also written, with no other lock held, by
    /// `Core::wait_freeing`, which waits for those before the readers of a hand-over stop. Only
    /// the threads that detach, hold and quiesce take it. The lifecycle lock is never taken while
    /// it is read: a hold keeps the lifecycle lock while it waits to write it.
    freeing: RwLock<()>,
    /// Whether a successor is taking over: no tree is attached or detached, so that this process
    /// writes no table of tree numbers (`Core::hold`).
    held: AtomicBool,
    /// Whether the node's cache is still to be told the mount's placements, or is being told them
    /// (`core/live.rs`).
    live: live::Announcement,
    /// The reads of trees that run now, which every request for the same tree waits for
    /// (`core/memory.rs`).
    reads: Reads,
    /// The end of the channel the thread that detaches idle trees waits on: dropped with the
    /// core, which ends the thread (`core/implicit.rs`).
    sweeper: Mutex<Option<mpsc::Sender<()>>>,
    /// The put directory the frontend serves as `put/`, where `fs.put` is enabled.
    #[cfg(target_os = "linux")]
    put: OnceLock<Arc<PutSpace>>,
    /// The open files, in maps split by handle (`core/handles.rs`).
    #[cfg(any(target_os = "linux", test))]
    handles: Handles,
    #[cfg(any(target_os = "linux", test))]
    next_handle: AtomicU64,
    /// How long the opens took, and how many wait now (`core/opens.rs`): shared with their timings.
    opens: Arc<opens::OpenTimes>,
    /// How long the requests of the frontend took, by kind (`core/requests.rs`).
    requests: requests::RequestTimes,
    /// The lines said about the requests that failed, and the counts not said (`core/said.rs`).
    lines: said::Lines,
    /// What the trees in memory held at the last line that said it (`Core::say_memory`).
    memory_said: Mutex<Option<memory::Footprint>>,
    /// The tree lists mapped, under `fs.tree_list_ram_bytes` (`core/lists.rs`).
    lists: lists::Lists,
    /// The requests served, by name, for the tests that count what reaches the core.
    #[cfg(test)]
    pub(super) served: Mutex<Vec<&'static str>>,
    /// The times the state lock was taken.
    #[cfg(test)]
    state_locks: AtomicU64,
    /// What the tests run between the mark of a tree as removed and its removal from the map.
    #[cfg(test)]
    pub(super) hooks: Hooks,
}

/// What a test runs at a point of the core's work, with the core.
#[cfg(test)]
type Hook = Box<dyn Fn(&Core) + Send + Sync>;

/// What reads the tree of a key that is no placement's in a test: the trees of manifests the
/// tests make a tree with no location of (`testing::attach_tree`). No such tree is read in
/// production: it is `EIO` (`Core::read_tree`).
#[cfg(test)]
pub(super) type ReadHook =
    Box<dyn Fn(&Core, &TreeDigest) -> Result<Tree, placed::Unread> + Send + Sync>;

/// The points of the core's work where a test may run something.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Hooks {
    /// After a tree is marked as removed and before it is taken out of the map.
    pub(super) marked: Mutex<Option<Hook>>,
    /// What reads the tree of a key that is no placement's.
    pub(super) read: Mutex<Option<ReadHook>>,
}

impl Core {
    /// A core with no tree attached.
    pub(super) fn new(settings: Settings, fills: Arc<InProcess>, table: TreeTable) -> Self {
        let ram = settings.tree_list_ram_bytes;
        Self {
            settings,
            lists: lists::Lists::new(fills.lists().unwrap_or_default(), ram),
            fills,
            table,
            state: Mutex::new(State {
                attachments: Attachments::default(),
            }),
            trees: Trees::default(),
            dirs: bounded::KnownDirs::default(),
            lifecycle: Mutex::new(()),
            places: PlaceLocks::new(),
            freeing: RwLock::new(()),
            held: AtomicBool::new(false),
            live: live::Announcement::default(),
            reads: Reads::default(),
            sweeper: Mutex::new(None),
            #[cfg(target_os = "linux")]
            put: OnceLock::new(),
            #[cfg(any(target_os = "linux", test))]
            handles: Handles::new(),
            #[cfg(any(target_os = "linux", test))]
            next_handle: AtomicU64::new(1),
            opens: Arc::default(),
            requests: requests::RequestTimes::default(),
            lines: said::Lines::default(),
            memory_said: Mutex::new(None),
            #[cfg(test)]
            served: Mutex::new(Vec::new()),
            #[cfg(test)]
            state_locks: AtomicU64::new(0),
            #[cfg(test)]
            hooks: Hooks::default(),
        }
    }

    /// The state, locked.
    fn state(&self) -> MutexGuard<'_, State> {
        #[cfg(test)]
        let _ = self.state_locks.fetch_add(1, Ordering::AcqRel);
        locked(&self.state)
    }

    /// Serves `space` as `put/` from now on (once).
    #[cfg(target_os = "linux")]
    pub(super) fn serve_put(&self, space: Arc<PutSpace>) {
        let _ = self.put.set(space);
    }

    /// The put directory, where it is served.
    #[cfg(target_os = "linux")]
    pub(super) fn put(&self) -> Option<&Arc<PutSpace>> {
        self.put.get()
    }

    /// The settings of the core.
    #[cfg(test)]
    pub(super) fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Notes that a request of the kind `what` was served.
    #[cfg(test)]
    pub(super) fn note(&self, what: &'static str) {
        locked(&self.served).push(what);
    }

    /// The attributes of `ino`, a directory of the namespace.
    fn namespace(&self, ino: u64) -> Entry {
        Entry {
            attr: Attr {
                ino,
                kind: Kind::Dir,
                size: 0,
                perm: NAMESPACE_MODE,
                nlink: 2 + u32::from(ino == ino::ROOT),
                uid: 0,
                gid: 0,
            },
            ttl: Duration::ZERO,
        }
    }

    /// The entry `entry` of the tree `number`, as the kernel is told it.
    fn attr_of(&self, number: u64, tree: &Tree, entry: &TreeEntry) -> Attr {
        let (kind, size, perm, nlink) = match &entry.kind {
            EntryKind::Dir { .. } => (Kind::Dir, 0, 0o755, tree.links(entry.index)),
            EntryKind::File { size, exec, .. } => {
                (Kind::File, *size, if *exec { 0o755 } else { 0o644 }, 1)
            }
            EntryKind::Symlink { target } => (Kind::Symlink, target.len() as u64, 0o777, 1),
        };
        Attr {
            ino: ino::of(number, entry.index),
            kind,
            size,
            // A placed tree's modes, and a tree list's, are served as stored.
            perm: tree.mode(entry.index).unwrap_or(perm),
            nlink,
            uid: self.settings.owner.0,
            gid: self.settings.owner.1,
        }
    }

    /// The time on the core's clock.
    pub(super) fn now(&self) -> u64 {
        self.settings.clock.now()
    }

    /// Gives the node back its hold of the tree `number`, `digest`, which a detach has found that
    /// nothing attaches, and takes it out of memory if the kernel holds none of its inodes. The
    /// caller has released the lifecycle lock: the call of the cache holds only the lock of the
    /// tree's set (`core/places.rs`), and a tree that was attached again since the caller decided
    /// is left as it is, held.
    pub(super) fn free_tree(&self, number: u64, digest: &TreeDigest) {
        {
            let _settling = self.places.settling(digest);
            if self.attached(number) {
                return;
            }
            self.let_go(digest);
        }
        self.drop_if_forgotten(number);
    }

    /// Stops this process from changing the table of tree numbers (`on`), or lets it do so again.
    /// A successor that takes over reads it once it has taken the sockets, and this process must
    /// have written its last by then: the call waits for the attach or detach that is changing it,
    /// waits for the holds the detaches decided before it give back, and every later attach is
    /// refused (a lookup of a tree with no number is `EIO`, `core/implicit.rs`; the control socket's
    /// `detach` is answered `this instance is being replaced`: ask `Core::is_held`). It also
    /// waits, the lifecycle lock released, for the mount's placements being announced
    /// (`core/live.rs`); none after.
    pub(super) fn hold(&self, on: bool) {
        {
            let _lifecycle = locked(&self.lifecycle);
            self.held.store(on, Ordering::SeqCst);
            // The holds the detaches decided before give back, which run with the lifecycle lock
            // released.
            drop(self.freeing.write().unwrap_or_else(PoisonError::into_inner));
        }
        self.live.wait_sent();
    }

    /// Waits, with no lock of the core held, for the holds the detaches decided now give back and
    /// for the announcement being sent: what [`Core::hold`] waits for, waited for before the
    /// readers of a hand-over stop (`Running::quiesce`). A detach decided after it is waited for by the hold.
    /// While it waits, a detach that comes waits too, under the lifecycle lock, and so does what
    /// takes that lock (a lookup that attaches a tree): the wait `Core::hold` makes as well.
    pub(super) fn wait_freeing(&self) {
        drop(self.freeing.write().unwrap_or_else(PoisonError::into_inner));
        self.live.wait_sent();
    }

    /// Marks a detach whose holds are to be given back, until the guard is dropped (`Core::hold`).
    pub(super) fn freeing(&self) -> RwLockReadGuard<'_, ()> {
        self.freeing.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether [`Core::hold`] is on.
    pub(super) fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// Looks up `name` in the directory `parent`. A name in the root or in a directory above the fs
    /// locations is asked of the node's tree store from the node's cache (`Core::lookup_placed`);
    /// `trees/` has no name.
    ///
    /// # Errors
    /// [`Errno::NoEnt`] for a name the namespace does not have (any name in `trees/`, a path that
    /// is no location and above none), [`Errno::NotDir`] for a parent that is not a directory,
    /// [`Errno::Io`] for a tree that cannot be read or a node's cache that does not answer.
    pub(super) fn lookup(&self, parent: u64, name: &str) -> Result<Looked, Errno> {
        let (number, index) = ino::split(parent);
        let namespace = number == 0 || ino::is_placed_dir(parent);
        #[cfg(test)]
        self.note(if namespace { "namespace" } else { "lookup" });
        if namespace {
            return match (parent, name) {
                (ino::ROOT, "trees") => Ok(Looked::Found(self.namespace(ino::TREES))),
                (ino::ROOT, _) => self.lookup_placed(parent, name),
                (dir, _) if ino::is_placed_dir(dir) => self.lookup_placed(dir, name),
                _ => Err(Errno::NoEnt),
            };
        }
        let loaded = self.tree(number)?;
        self.looked_into(&loaded);
        let dir = loaded.tree.entry(index).ok_or(Errno::NoEnt)?;
        if !matches!(dir.kind, EntryKind::Dir { .. }) {
            return Err(Errno::NotDir);
        }
        let found = loaded.tree.child(index, name);
        let Some(child) = found.and_then(|child| loaded.tree.entry(child)) else {
            return Ok(Looked::Absent(TREE_TTL));
        };
        self.count_lookup(number, &loaded);
        let attr = self.attr_of(number, &loaded.tree, &child);
        Ok(Looked::Found(Entry {
            attr,
            ttl: TREE_TTL,
        }))
    }

    /// The root directory of the tree `number`, with the timeout `ttl`.
    fn root_entry(&self, number: u64, loaded: &Loaded, ttl: Duration) -> Result<Entry, Errno> {
        let root = loaded.tree.entry(0).ok_or(Errno::NoEnt)?;
        Ok(Entry {
            attr: self.attr_of(number, &loaded.tree, &root),
            ttl,
        })
    }

    /// The attributes of `ino`. Every number of the range of the directories above the fs
    /// locations is such a directory: they are all alike, so none is looked up.
    ///
    /// # Errors
    /// [`Errno::NoEnt`] for an inode no tree and no namespace has.
    pub(super) fn getattr(&self, ino: u64) -> Result<Entry, Errno> {
        #[cfg(test)]
        self.note("getattr");
        let (number, index) = ino::split(ino);
        if number == 0 || ino::is_placed_dir(ino) {
            return match ino {
                ino::ROOT | ino::TREES => Ok(self.namespace(ino)),
                dir if ino::is_placed_dir(dir) => Ok(self.namespace(dir)),
                _ => Err(Errno::NoEnt),
            };
        }
        let loaded = self.tree(number)?;
        let entry = loaded.tree.entry(index).ok_or(Errno::NoEnt)?;
        Ok(Entry {
            attr: self.attr_of(number, &loaded.tree, &entry),
            ttl: TREE_TTL,
        })
    }

    /// What the symbolic link `ino` says.
    ///
    /// # Errors
    /// [`Errno::Inval`] for an inode that is not a link.
    pub(super) fn readlink(&self, ino: u64) -> Result<Arc<str>, Errno> {
        #[cfg(test)]
        self.note("readlink");
        let (number, index) = ino::split(ino);
        if number == 0 || ino::is_placed_dir(ino) {
            return Err(Errno::Inval);
        }
        let loaded = self.tree(number)?;
        match loaded.tree.entry(index).map(|entry| entry.kind) {
            Some(EntryKind::Symlink { target }) => Ok(target),
            Some(_) => Err(Errno::Inval),
            None => Err(Errno::NoEnt),
        }
    }

    /// Opens the directory `ino` for listing.
    ///
    /// # Errors
    /// [`Errno::Acces`] for the mount's root, `trees/` and the directories above the fs
    /// locations, which nobody may list.
    pub(super) fn opendir(&self, ino: u64) -> Result<(), Errno> {
        let (number, index) = ino::split(ino);
        if number == 0 || ino::is_placed_dir(ino) {
            return Err(Errno::Acces);
        }
        let loaded = self.tree(number)?;
        match loaded.tree.entry(index).map(|entry| entry.kind) {
            Some(EntryKind::Dir { .. }) => Ok(()),
            Some(_) => Err(Errno::NotDir),
            None => Err(Errno::NoEnt),
        }
    }

    /// Gives the entries of the directory `ino` from the position `offset` (0 is the start) to
    /// `sink`, with the position that follows each, until it answers false.
    ///
    /// # Errors
    /// As [`Core::opendir`].
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn readdir(
        &self,
        ino: u64,
        offset: u64,
        sink: &mut dyn FnMut(u64, DirItem) -> bool,
    ) -> Result<(), Errno> {
        #[cfg(test)]
        self.note("readdir");
        self.opendir(ino)?;
        let (number, index) = ino::split(ino);
        let loaded = self.tree(number)?;
        self.looked_into(&loaded);
        let parent = loaded.tree.entry(index).and_then(|entry| entry.parent);
        let parent_ino = parent.map_or_else(
            || self.root_parent(&loaded.tree),
            |parent| ino::of(number, parent),
        );
        let kids = loaded.tree.children(index);
        let first = usize::try_from(offset).unwrap_or(usize::MAX);
        // `.` and `..` are at the positions 0 and 1, the children from 2 on.
        for (position, (name, at)) in [(".", ino), ("..", parent_ino)].into_iter().enumerate() {
            if position < first {
                continue;
            }
            let item = DirItem {
                name: name.to_owned(),
                entry: self.getattr(at)?,
            };
            if !sink(position as u64 + 1, item) {
                return Ok(());
            }
        }
        let entries = kids
            .from(first.saturating_sub(2))
            .filter_map(|kid| loaded.tree.entry(kid));
        for (at, entry) in entries.enumerate() {
            let position = first.max(2).saturating_add(at);
            let item = DirItem {
                name: entry.name.to_string(),
                entry: Entry {
                    attr: self.attr_of(number, &loaded.tree, &entry),
                    ttl: TREE_TTL,
                },
            };
            if !sink(position as u64 + 1, item) {
                break;
            }
        }
        Ok(())
    }

    /// Opens the file `ino` for reading: a file of no bytes is a handle that reads nothing, a file
    /// of a tree served from the read path (`core/served.rs`) is a handle that names the tree's
    /// session, a placed tree with no session here is taken over into the read path first, and
    /// any other file with bytes fails the open (`Errno::Io`), said on stderr.
    ///
    /// # Errors
    /// [`Errno::RoFs`] for an open for writing, [`Errno::IsDir`] for a directory, [`Errno::Inval`]
    /// for a link, [`Errno::Io`] for a file of a tree with no session.
    #[cfg(test)]
    pub(super) fn open(&self, ino: u64, writing: bool) -> Result<u64, Errno> {
        let timing = self.open_begins();
        let opened = self.open_from(ino, writing);
        self.open_ends(timing, opened.is_ok());
        opened
    }

    /// [`Core::open`], timed by the frontend (`core/opens.rs`): the open that [`Core::open_now`]
    /// leaves to a thread of the fetches, because its tree is not in memory and reading it may ask
    /// the node.
    ///
    /// # Errors
    /// As [`Core::open`].
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn open_from(&self, ino: u64, writing: bool) -> Result<u64, Errno> {
        #[cfg(test)]
        self.note("open");
        if writing {
            return Err(Errno::RoFs);
        }
        let (number, index) = ino::split(ino);
        if number == 0 || ino::is_placed_dir(ino) {
            return Err(Errno::IsDir);
        }
        let loaded = self.tree(number)?;
        let handle = self.file_handle(&loaded, (number, index), ino, true)?;
        Ok(self.new_handle(handle))
    }

    /// A handle for an open, which stays until [`Core::release`].
    #[cfg(any(target_os = "linux", test))]
    fn new_handle(&self, handle: Handle) -> u64 {
        let count = self.next_handle.fetch_add(1, Ordering::AcqRel);
        let fh = handle::make(self.settings.generation, count);
        self.handles.insert(fh, Arc::new(handle));
        fh
    }

    /// Reads the open file `fh` at `offset`: no bytes, for a file of no bytes. The core reads no
    /// other file: a handle that names a session is read through it by the frontend
    /// (`Core::served_open`).
    ///
    /// # Errors
    /// [`Errno::Inval`] for a handle that is not open, [`Errno::Io`] for a handle of a served file
    /// that is read here, said on stderr (`Core::unreadable`).
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn read(&self, fh: u64, offset: u64) -> Result<Vec<u8>, Errno> {
        let handle = self.handles.get(fh).ok_or(Errno::Inval)?;
        match handle.as_ref() {
            Handle::Empty => Ok(Vec::new()),
            #[cfg(target_os = "linux")]
            Handle::Served(served) => {
                let why = "a file of a tree served from the read path is read through its session";
                Err(self.unreadable(served.ino, offset, why))
            }
        }
    }

    /// Closes the open file `fh`.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn release(&self, fh: u64) {
        self.handles.remove(fh);
    }

    /// The number of files open now.
    #[cfg(test)]
    pub(super) fn open_files(&self) -> usize {
        self.handles.len()
    }
}

#[cfg(any(target_os = "linux", test))]
mod adopt;
mod bounded;
#[cfg(any(target_os = "linux", test))]
mod handles;
mod holders;
mod idle_cap;
mod implicit;
mod lists;
mod live;
mod loaded;
mod memory;
#[cfg(any(target_os = "linux", test))]
mod now;
mod opens;
mod placed;
mod places;
mod read;
mod requests;
mod said;
mod served;

pub(super) use implicit::look_every;
#[cfg(test)]
pub(super) use placed::Unread;
pub(super) use said::Failing;

#[cfg(test)]
#[path = "core_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "core/lifecycle_tests.rs"]
mod lifecycle_tests;

#[cfg(test)]
#[path = "core_whiteout_names_tests.rs"]
mod whiteout_names_tests;
