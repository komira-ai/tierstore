//! Trees of TSTR folder records, mounted lazily (`docs/design/node-local-trees.md` section 6.1):
//! a lookup of `trees/<digest>` asks for the folder record `trees/<digest>` (`core/placed.rs`,
//! `Core::read_tree`), and for nothing else: a tree of manifests, or a version 2 tree list, is not
//! looked for first. A record whose bytes hash to the digest and read as a record is the root of
//! a tree that is attached as any tree of `trees/` is, implicitly, and read through a
//! [`LazyTree`]: a directory's record is fetched the first time a lookup, a listing or a stat
//! needs it, and nothing else of the tree is read.
//!
//! - The tree is read through a session of the read path of its own (`local_cache/served/
//!   objects.rs`), made when the tree is read into memory: a record and a file's bytes are whole
//!   objects of the cold store, each an entry of the read path's store filled by its engine. A
//!   node with no read path (a cold store that is not of kind `s3`) reads no such tree: its digest
//!   is not there (`ENOENT`), with the reason said.
//! - A record is read whole through the session (`InProcess::read_record`) and kept by the read
//!   path only if its bytes hash to its digest; concurrent lookups share the engine's fill, and the
//!   other trees of the node that hold the same directory read it from the read path's store. The
//!   reader keeps up to [`LazyLimits::RECORDS`] records of each tree in memory.
//! - A file's bytes are the whole object `<prefix>l/<sha256>`, read through the session on its
//!   first open (`InProcess::open_object`) and checked against the entry's SHA-256: the open is
//!   answered once every byte is in the read path's store and checked, and its reads read them
//!   there (a handle of the file, `Handle::Object`; on the NFS front, which opens nothing, the
//!   first READ). A record says no location: a file whose bytes are only inside a pack cannot be
//!   read.
//! - The root is index 0 of the tree's number. An entry below it is numbered by its node number,
//!   a function of its path, mixed with the tree number ([`ino::lazy`]); the core keeps, for each
//!   tree in memory, the entries a lookup or a listing told the kernel of, by number. A request
//!   that names an entry the core was not told of (a process that took the mount over, or a tree
//!   that left memory since) is `ESTALE` ([`Errno::Stale`]): the kernel then looks the path up
//!   again, and the lookup gives it the same number, so its inode stays valid. An open file is
//!   not looked up again: a read of a handle the process before gave out, of an entry this core
//!   was not told of, is `EIO`, said on stderr (`core/adopt.rs`), until a lookup of its path.
//! - A directory listed is answered with the mode 0755 and no time to keep it, since its mode is
//!   in its own record, which a listing does not fetch; a lookup of it fetches the record and
//!   answers its mode. A directory's link count is 1, as the count of its subdirectories is not
//!   known before its children's records are.
//!
//! The mount is read-only; writes go to a layer above it, designed in a later task.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures::executor::block_on;

use crate::tree_manifest::{EntryKind, TreeDigest, TreeEntry};
use crate::{
    Clock, Error, FolderSource, LazyError, LazyLimits, LazyNode, LazyStat, LazyTree, Mode,
    TreeStoreError, tree_record_key,
};

use crate::server::local_cache::opens::Source;
use crate::server::local_cache::served::{ObjectFile, ObjectSession};

use super::super::fills::Until;
use super::super::in_process::{InProcess, NO_READ_PATH, ObjectFailure};
use super::super::ino;
use super::super::locked;
use super::super::tree::Tree;
#[cfg(any(target_os = "macos", test))]
use super::Found;
#[cfg(any(target_os = "linux", test))]
use super::Handle;
use super::loaded::Loaded;
#[cfg(any(target_os = "macos", test))]
use super::opens::Timing;
use super::placed::{TREE_READ, Unread};
use super::said::Failing;
use super::{Attr, Core, DirItem, Entry, Errno, Kind, Looked, TREE_TTL};

/// The mode a directory is listed with: its own is in its record, which a listing does not fetch.
const LISTED_DIR_MODE: u16 = 0o755;

/// The folder records of a tree, read through the tree's session of the read path: what the lazy
/// reader reads.
pub(in crate::server::treefs) struct Records {
    fills: Arc<InProcess>,
    session: Arc<ObjectSession>,
    clock: Arc<dyn Clock>,
}

impl FolderSource for Records {
    /// The bytes of the record `trees/<digest>`, read whole through the read path, which keeps
    /// them only if they hash to the digest, within [`TREE_READ`].
    async fn folder(&self, digest: &TreeDigest) -> Result<Bytes, Error> {
        let read = u64::try_from(TREE_READ.as_millis()).unwrap_or(u64::MAX);
        let until = Until {
            clock: &*self.clock,
            end_ms: self.clock.now().saturating_add(read),
        };
        match self.fills.read_record(&self.session, digest, until) {
            Ok(bytes) => Ok(Bytes::from(bytes)),
            Err(ObjectFailure::Absent) => Err(Error::NotFound(tree_record_key(digest))),
            Err(ObjectFailure::Failed(why)) => Err(Error::Unavailable(why)),
        }
    }
}

/// What the core was told of an entry below the root of a lazy tree, by a lookup or a listing.
#[derive(Clone, Debug)]
struct Known {
    node: LazyNode,
    /// The inode of the directory that holds it.
    parent: u64,
    name: Arc<str>,
}

/// The entries told, by inode number, and the bytes of their names.
#[derive(Default)]
struct Told {
    entries: HashMap<u64, Known>,
    names: usize,
}

/// A tree of folder records read lazily, and the entries below its root that the core told the
/// kernel of.
pub(in crate::server::treefs) struct Lazy {
    tree: LazyTree<Records>,
    root: TreeDigest,
    told: Mutex<Told>,
    /// The tree's session of the read path, which its records and files are read through.
    session: Arc<ObjectSession>,
}

impl std::fmt::Debug for Lazy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lazy")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl Lazy {
    /// The root, as an entry of the tree: a directory at index 0.
    pub(in crate::server::treefs) fn root_entry(&self) -> TreeEntry {
        TreeEntry {
            index: 0,
            parent: None,
            name: Arc::from(""),
            kind: EntryKind::Dir {
                digest: self.root,
                size: 0,
            },
        }
    }

    /// The bytes the entries told hold on the heap, their names included; the records the reader
    /// keeps are not counted.
    pub(in crate::server::treefs) fn heap_bytes(&self) -> u64 {
        let told = locked(&self.told);
        let entries = told.entries.capacity() * size_of::<(u64, Known)>();
        (entries + told.names) as u64
    }

    /// The entry told as `ino`.
    fn known(&self, ino: u64) -> Option<Known> {
        locked(&self.told).entries.get(&ino).cloned()
    }

    /// Keeps `known` as the entry `ino`; false if another entry of the tree has that number.
    fn tell(&self, ino: u64, known: Known) -> bool {
        let mut told = locked(&self.told);
        if let Some(there) = told.entries.get(&ino) {
            return there.node.number() == known.node.number();
        }
        told.names += known.name.len();
        let _ = told.entries.insert(ino, known);
        true
    }

    /// The path of the entry `ino` from the root (`/a/b/c`), by the names told.
    fn path(&self, mut ino: u64) -> String {
        let told = locked(&self.told);
        let mut names = Vec::new();
        while let Some(known) = told.entries.get(&ino) {
            names.push(Arc::clone(&known.name));
            ino = known.parent;
        }
        names.reverse();
        format!("/{}", names.join("/"))
    }
}

/// An inode of a lazy tree, found.
pub(in crate::server::treefs) struct At {
    pub(super) loaded: Arc<Loaded>,
    pub(super) number: u64,
    lazy: Arc<Lazy>,
    ino: u64,
    node: LazyNode,
    /// The inode of the directory that holds it: `trees/` for the root.
    parent: u64,
}

impl At {
    /// The entry, as a tree of manifests has it (what an open reads): a file's bytes are the whole
    /// object of its digest, and its name is its path.
    pub(super) fn entry(&self) -> TreeEntry {
        let kind = match (self.node.file(), self.node.target()) {
            (Some(span), _) => EntryKind::File {
                digest: span.sha256,
                size: span.size,
                exec: span.mode.bits() & 0o111 != 0,
                source: None,
            },
            (None, Some(target)) => EntryKind::Symlink {
                target: Arc::from(target),
            },
            (None, None) => EntryKind::Dir {
                digest: TreeDigest::from_bytes([0; 32]),
                size: 0,
            },
        };
        TreeEntry {
            index: 0,
            parent: None,
            name: Arc::from(self.lazy.path(self.ino)),
            kind,
        }
    }
}

impl Core {
    /// The tree `digest` as a tree of folder records read lazily: its root record is fetched and
    /// checked, and nothing else.
    ///
    /// # Errors
    /// [`Unread::Gone`] if the upstream has no record `trees/<digest>`, or the node has no
    /// read path to read one through; [`Unread::Failed`] if the record cannot be had now, does not
    /// hash to the digest or is not a record, or the read path opens no session (its trees are
    /// handed over).
    pub(in crate::server::treefs) fn read_lazy(&self, digest: &TreeDigest) -> Result<Tree, Unread> {
        let session = self
            .fills
            .object_session()
            .map_err(|why| {
                Unread::Failed(format!("the folder record of the tree {digest}: {why}"))
            })?
            .ok_or_else(|| Unread::Gone(NO_READ_PATH.to_owned()))?;
        let records = Records {
            fills: Arc::clone(&self.fills),
            session: Arc::clone(&session),
            clock: Arc::clone(&self.settings.clock),
        };
        let tree = LazyTree::new(Arc::new(records), *digest, LazyLimits::default());
        match block_on(tree.stat(&tree.root())) {
            Ok(_) => Ok(Tree::lazy(Arc::new(Lazy {
                tree,
                root: *digest,
                told: Mutex::default(),
                session,
            }))),
            Err(LazyError::Record(TreeStoreError::Missing { key })) => Err(Unread::Gone(format!(
                "the upstream has no folder record {key}"
            ))),
            Err(why) => Err(Unread::Failed(format!(
                "the folder record of the tree {digest}: {why}"
            ))),
        }
    }

    /// The inode `ino` if it is of a lazy tree: an entry below a root that this core told of, or
    /// the root of a lazy tree (read if it is not in memory); `ESTALE` for a number of an entry
    /// below a root that no tree in memory was told of. None for any other inode.
    pub(super) fn lazy_at(&self, ino: u64) -> Option<Result<At, Errno>> {
        if ino::is_lazy(ino) {
            let at = self.known_at(ino).ok_or(Errno::Stale);
            if let Ok(at) = &at {
                at.loaded.used.store(self.now(), Ordering::Release);
            }
            return Some(at);
        }
        let (number, index) = ino::split(ino);
        if ino >> 62 != 0 || number == 0 || index != 0 {
            return None;
        }
        let loaded = match self.tree(number) {
            Ok(loaded) => loaded,
            Err(error) => return Some(Err(error)),
        };
        let lazy = Arc::clone(loaded.tree.lazily()?);
        let node = lazy.tree.root();
        Some(Ok(At {
            loaded,
            number,
            lazy,
            ino,
            node,
            parent: ino::TREES,
        }))
    }

    /// The tree of the inode `ino`, its number and the entry: of a lazy tree, the entry as a tree
    /// of manifests has it.
    ///
    /// # Errors
    /// [`Errno::IsDir`] for the namespace's directories, [`Errno::NoEnt`] for an inode no tree
    /// has, [`Errno::Stale`] for an entry of a lazy tree this core was not told of, and the errors
    /// of a tree read again ([`Core::tree`]).
    pub(super) fn entry_at(&self, ino: u64) -> Result<(Arc<Loaded>, u64, TreeEntry), Errno> {
        if let Some(at) = self.lazy_at(ino) {
            let at = at?;
            let entry = at.entry();
            return Ok((at.loaded, at.number, entry));
        }
        let (number, index) = ino::split(ino);
        if number == 0 || ino::is_placed_dir(ino) {
            return Err(Errno::IsDir);
        }
        let loaded = self.tree(number)?;
        let entry = loaded.tree.entry(index).ok_or(Errno::NoEnt)?;
        Ok((loaded, number, entry))
    }

    /// Whether `ino` is a directory of a lazy tree, whose lookups may fill folder records: an
    /// entry below a root, or the root of a lazy tree in memory. A tree that is not in memory is
    /// read by the lookup, as any tree is.
    pub(in crate::server::treefs) fn reads_lazily(&self, ino: u64) -> bool {
        let (number, index) = ino::split(ino);
        let root = ino >> 62 == 0 && number != 0 && index == 0;
        ino::is_lazy(ino)
            || (root
                && self
                    .trees
                    .get(number)
                    .is_some_and(|loaded| loaded.tree.lazily().is_some()))
    }

    /// Whether an answer about `ino` may wait for a read: `ino` is of a tree read lazily
    /// ([`Core::reads_lazily`]), or of a tree that is not in memory, which the answer reads first
    /// ([`Core::tree`]). A tree that is in memory is marked used by the look, as a request marks
    /// it. No directory of the namespace and no entry of the put directory is of a tree.
    pub(in crate::server::treefs) fn may_read(&self, ino: u64) -> bool {
        if self.reads_lazily(ino) {
            return true;
        }
        let (number, _) = ino::split(ino);
        ino >> 62 == 0 && number != 0 && self.in_memory(number).is_none()
    }

    /// The tree of the inode `ino`, its number and the entry, if the tree is in memory and, for an
    /// entry below the root of a lazy tree, was told of it; the tree is not read.
    pub(super) fn entry_in_memory(&self, ino: u64) -> Option<(Arc<Loaded>, u64, TreeEntry)> {
        if ino::is_lazy(ino) {
            let at = self.known_at(ino)?;
            let entry = at.entry();
            return Some((at.loaded, at.number, entry));
        }
        let (number, index) = ino::split(ino);
        let loaded = self.trees.get(number)?;
        let entry = loaded.tree.entry(index)?;
        Some((loaded, number, entry))
    }

    /// The entry `ino` below the root of a lazy tree in memory that was told of it.
    fn known_at(&self, ino: u64) -> Option<At> {
        self.trees.all().into_iter().find_map(|(number, loaded)| {
            let lazy = Arc::clone(loaded.tree.lazily()?);
            let known = lazy.known(ino)?;
            Some(At {
                loaded,
                number,
                lazy,
                ino,
                node: known.node,
                parent: known.parent,
            })
        })
    }

    /// The number of the tree the inode `ino` is of: for an entry below the root of a lazy tree,
    /// the tree in memory that was told of it, and none if none was.
    pub(super) fn number_of_ino(&self, ino: u64) -> Option<u64> {
        if ino::is_lazy(ino) {
            return self.known_at(ino).map(|at| at.number);
        }
        Some(ino::split(ino).0)
    }

    /// What `call` of the reader of the lazy tree `number`, `digest`, answered: a record that
    /// was not had is `EIO`, said on stderr.
    fn lazily<T>(
        &self,
        (number, digest): (u64, &TreeDigest),
        call: impl Future<Output = Result<T, LazyError>>,
    ) -> Result<T, Errno> {
        block_on(call).map_err(|why| match why {
            LazyError::NotADirectory(_) => Errno::NotDir,
            LazyError::Record(why) => {
                self.say_failed((number, Failing::Tree), Some(digest), &|| {
                    format!("tierstore fs: cannot read the tree {digest} (number {number}): {why}")
                });
                Errno::Io
            }
        })
    }

    /// The attributes of the inode `ino` of a lazy tree, whose node is `stat`.
    fn lazy_attr(&self, ino: u64, stat: LazyStat) -> Attr {
        let (kind, size, perm) = match stat {
            LazyStat::Dir { mode, .. } => (Kind::Dir, 0, mode.bits()),
            LazyStat::File(span) => (Kind::File, span.size, span.mode.bits()),
            LazyStat::Symlink { len } => (Kind::Symlink, len, Mode::SYMLINK.bits()),
        };
        self.attr(ino, (kind, size, perm))
    }

    /// The attributes of the inode `ino` of a lazy tree, of the kind, size and mode given.
    fn attr(&self, ino: u64, (kind, size, perm): (Kind, u64, u16)) -> Attr {
        Attr {
            ino,
            kind,
            size,
            perm,
            nlink: 1,
            uid: self.settings.owner.0,
            gid: self.settings.owner.1,
        }
    }

    /// The root of the lazy tree `number`, `loaded`, with the timeout `ttl`: its mode is in its
    /// record, which the reader keeps from the read of the tree, or fetches again.
    pub(super) fn lazy_root(
        &self,
        (number, loaded): (u64, &Loaded),
        lazy: &Lazy,
        ttl: Duration,
    ) -> Result<Entry, Errno> {
        let root = lazy.tree.root();
        let stat = self.lazily((number, &loaded.digest), lazy.tree.stat(&root))?;
        Ok(Entry {
            attr: self.lazy_attr(ino::of(number, 0), stat),
            ttl,
        })
    }

    /// The attributes of `at`: a directory's record is fetched if the reader does not keep it.
    pub(super) fn lazy_getattr(&self, at: &At) -> Result<Entry, Errno> {
        let stat = self.lazily((at.number, &at.loaded.digest), at.lazy.tree.stat(&at.node))?;
        Ok(Entry {
            attr: self.lazy_attr(at.ino, stat),
            ttl: TREE_TTL,
        })
    }

    /// What the link `at` says.
    pub(super) fn lazy_readlink(at: &At) -> Result<Arc<str>, Errno> {
        at.node.target().map(Arc::from).ok_or(Errno::Inval)
    }

    /// Whether `at` is a directory, which a listing may open.
    pub(super) fn lazy_opendir(at: &At) -> Result<(), Errno> {
        at.node.is_dir().then_some(()).ok_or(Errno::NotDir)
    }

    /// The inode of `at`'s directory.
    pub(super) fn lazy_parent(at: &At) -> u64 {
        at.parent
    }

    /// Looks up `name` in the directory `at`: its record is fetched if the reader does not keep
    /// it, and the record of the child if it is a directory (its mode is there), nothing else.
    pub(super) fn lazy_lookup(&self, at: &At, name: &str) -> Result<Looked, Errno> {
        let tree = (at.number, &at.loaded.digest);
        let found = self.lazily(tree, at.lazy.tree.lookup(&at.node, name))?;
        let Some(node) = found else {
            return Ok(Looked::Absent(TREE_TTL));
        };
        let stat = self.lazily(tree, at.lazy.tree.stat(&node))?;
        let ino = self.tell(at, name, node)?;
        self.count_lookup(at.number, &at.loaded);
        Ok(Looked::Found(Entry {
            attr: self.lazy_attr(ino, stat),
            ttl: TREE_TTL,
        }))
    }

    /// Keeps `node`, named `name` in the directory `at`, as told; its inode number. Two entries
    /// of one tree with one number (a chance under `n² / 2^63` for `n` entries) are `EIO` for the
    /// second, said on stderr.
    fn tell(&self, at: &At, name: &str, node: LazyNode) -> Result<u64, Errno> {
        let ino = ino::lazy(at.number, node.number().get());
        let known = Known {
            node,
            parent: at.ino,
            name: Arc::from(name),
        };
        if at.lazy.tell(ino, known) {
            return Ok(ino);
        }
        let digest = at.loaded.digest;
        self.say_failed((at.number, Failing::Other), Some(&digest), &|| {
            format!(
                "tierstore fs: cannot answer {name:?} in the tree {digest} (number {}): another \
                 entry of the tree has its inode number {ino}",
                at.number
            )
        });
        Err(Errno::Io)
    }

    /// The entry `node`, named `name`, of the directory `at` as a listing gives it: told, and
    /// answered with no fetch, a directory with [`LISTED_DIR_MODE`] and no time to keep it.
    fn listed(&self, at: &At, name: &str, node: LazyNode) -> Result<Entry, Errno> {
        let stat = if node.is_dir() {
            None
        } else {
            // A file's and a link's attributes are in the record listed: no fetch.
            Some(self.lazily((at.number, &at.loaded.digest), at.lazy.tree.stat(&node))?)
        };
        let ino = self.tell(at, name, node)?;
        Ok(match stat {
            Some(stat) => Entry {
                attr: self.lazy_attr(ino, stat),
                ttl: TREE_TTL,
            },
            None => Entry {
                attr: self.attr(ino, (Kind::Dir, 0, LISTED_DIR_MODE)),
                ttl: Duration::ZERO,
            },
        })
    }

    /// The children of the directory `at`, by name: its record is fetched if the reader does not
    /// keep it, and no other. Its callers opened `at` as a directory first
    /// ([`Core::lazy_opendir`]); the reader answers `ENOTDIR` for a file all the same.
    fn lazy_children(&self, at: &At) -> Result<Vec<(String, LazyNode)>, Errno> {
        self.lazily((at.number, &at.loaded.digest), at.lazy.tree.list(&at.node))
    }

    /// [`Core::readdir`] of the directory `at`: `.` and `..` at the positions 0 and 1, the
    /// children from 2 on.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn lazy_readdir(
        &self,
        at: &At,
        offset: u64,
        sink: &mut dyn FnMut(u64, DirItem) -> bool,
    ) -> Result<(), Errno> {
        let children = self.lazy_children(at)?;
        let first = usize::try_from(offset).unwrap_or(usize::MAX);
        for (position, (name, of)) in [(".", at.ino), ("..", at.parent)].into_iter().enumerate() {
            if position < first {
                continue;
            }
            let item = DirItem {
                name: name.to_owned(),
                entry: self.getattr(of)?,
            };
            if !sink(position as u64 + 1, item) {
                return Ok(());
            }
        }
        let skip = first.saturating_sub(2);
        for (position, (name, node)) in children.into_iter().enumerate().skip(skip) {
            let entry = self.listed(at, &name, node)?;
            if !sink(position as u64 + 3, DirItem { name, entry }) {
                break;
            }
        }
        Ok(())
    }

    /// [`Core::readdir_after`] of the directory `at`: the children after the one numbered `after`
    /// (all for 0, or for a number that is none of them), in the order of their names.
    pub(super) fn lazy_readdir_after(
        &self,
        at: &At,
        after: u64,
        sink: &mut dyn FnMut(DirItem) -> bool,
    ) -> Result<(), Errno> {
        let children = self.lazy_children(at)?;
        let place = children
            .iter()
            .position(|(_, node)| ino::lazy(at.number, node.number().get()) == after);
        let first = place.map_or(0, |place| place + 1);
        for (name, node) in children.into_iter().skip(first) {
            let entry = self.listed(at, &name, node)?;
            if !sink(DirItem { name, entry }) {
                break;
            }
        }
        Ok(())
    }
}

impl Core {
    /// The key of the whole object a file of a lazy tree whose bytes hash to `sha256` is read
    /// from: `<prefix>l/<sha256>`.
    fn object_key(&self, sha256: &TreeDigest) -> String {
        format!("{}{sha256}", self.fills.objects())
    }

    /// The bytes of the file `entry` (the inode `ino`) of the lazy tree `lazy`, read whole through
    /// the tree's session and checked against the entry's SHA-256, answered by `fs.fetch_timeout`
    /// after `begun` on the core's clock; none for a file of no bytes. `source` is set to
    /// [`Source::Filled`] where the session does not keep the file checked, so the read path is
    /// asked for it (`core/opens.rs`).
    ///
    /// # Errors
    /// [`Errno::IsDir`] for a directory, [`Errno::Inval`] for a link, and [`Errno::Io`] for bytes
    /// that cannot be had, said on stderr ([`Core::unreadable`]).
    fn lazy_object(
        &self,
        lazy: &Lazy,
        ino: u64,
        entry: &TreeEntry,
        (begun, source): (u64, &mut Source),
    ) -> Result<Option<Arc<ObjectFile>>, Errno> {
        let (digest, size) = match &entry.kind {
            EntryKind::Dir { .. } => return Err(Errno::IsDir),
            EntryKind::Symlink { .. } => return Err(Errno::Inval),
            EntryKind::File { size: 0, .. } => return Ok(None),
            EntryKind::File { digest, size, .. } => (digest, *size),
        };
        if lazy.session.kept(&self.object_key(digest)).is_none() {
            *source = Source::Filled;
        }
        let until = self.open_until(begun);
        self.fills
            .open_object(&lazy.session, (digest, size), Some(until))
            .map(Some)
            .map_err(|failure| {
                let why = match failure {
                    ObjectFailure::Absent => {
                        format!("the cold store has no object {}", self.object_key(digest))
                    }
                    ObjectFailure::Failed(why) => why,
                };
                self.unreadable(ino, 0, &why)
            })
    }

    /// The open of the file `entry` (the inode `ino`) of the lazy tree `lazy`, which began at
    /// `begun` and asks the read path as `source` says: a handle whose reads read the file's bytes from the read path once they are all
    /// there and checked ([`Core::lazy_object`]), or an empty one for a file of no bytes.
    ///
    /// # Errors
    /// As [`Core::lazy_object`].
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn lazy_open(
        &self,
        lazy: &Lazy,
        ino: u64,
        entry: &TreeEntry,
        opening: (u64, &mut Source),
    ) -> Result<Handle, Errno> {
        Ok(match self.lazy_object(lazy, ino, entry, opening)? {
            Some(file) => Handle::Object { file, ino },
            None => Handle::Empty,
        })
    }

    /// Whether a read of `size` bytes at `offset` of the open file `fh` may wait: a file of a tree
    /// read lazily some of whose cells there the evictor took since the open, which the read asks
    /// the read path for again. A frontend answers such a read off the thread that reads the
    /// requests.
    #[cfg(any(target_os = "linux", test))]
    pub(in crate::server::treefs) fn read_waits(&self, fh: u64, offset: u64, size: u32) -> bool {
        self.handles
            .get(fh)
            .is_some_and(|handle| match handle.as_ref() {
                Handle::Object { file, .. } => !file.ready(offset, u64::from(size)),
                _ => false,
            })
    }

    /// The file `ino` of a lazy tree, if its tree's session keeps it checked, with no request of
    /// the read path: for the NFS front, which opens nothing.
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server::treefs) fn lazy_file_now(&self, ino: u64) -> Found<Arc<ObjectFile>> {
        if !ino::is_lazy(ino) {
            return Found::Not;
        }
        let kept = self.known_at(ino).and_then(|at| {
            let span = at.node.file()?;
            at.lazy.session.kept(&self.object_key(&span.sha256))
        });
        kept.map_or(Found::Unopened, Found::Open)
    }

    /// The file `ino` of a lazy tree, read whole through its tree's session and checked, as an
    /// open of it is, timed by `timing` (`core/opens.rs`); none for a file of no bytes.
    ///
    /// # Errors
    /// [`Errno::NoEnt`] for an inode of no lazy tree, [`Errno::Stale`] for an entry the core was
    /// not told of, and those of [`Core::lazy_object`].
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server::treefs) fn lazy_file(
        &self,
        ino: u64,
        timing: &mut Timing,
    ) -> Result<Option<Arc<ObjectFile>>, Errno> {
        let at = self.lazy_at(ino).unwrap_or(Err(Errno::NoEnt))?;
        let opening = (timing.begun, &mut timing.source);
        self.lazy_object(&at.lazy, ino, &at.entry(), opening)
    }
}

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod tests;
