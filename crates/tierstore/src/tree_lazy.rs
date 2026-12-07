//! A tree of TSTR folder records read lazily ([`LazyTree`]): one directory's record is fetched by
//! its digest the first time a lookup, a listing or a stat needs it, and nothing else of the tree
//! is read. It is the reader a mount of such a tree calls (`docs/design/node-local-trees.md`,
//! sections 4.2 and 6.1); it has no mount of its own.
//!
//! - The records come from a [`FolderSource`]: the bytes stored for a digest. Every
//!   [`ContentStore`] is one, through the object `trees/<digest>`. The tree checks the bytes as
//!   [`read_folder_record`](crate::read_folder_record) does (they must hash to the digest and be
//!   a record), and refuses a record with more children than [`LazyLimits::max_dir_entries`]
//!   (`trees.max_dir_entries`) with the text of the build's refusal, `directory too large at`.
//! - The records are kept in a cache of at most [`LazyLimits::records`] digests; at the cap the
//!   one used longest ago is dropped, and fetched again when it is needed again. Concurrent first
//!   uses of one record share one fetch. A fetch that fails, or gives bytes that are not the
//!   record, fails the calls that waited for it and is not kept: the next call fetches again.
//!   Nothing else is kept: a [`LazyNode`] is a value the caller holds, so the tree has no map of
//!   nodes.
//! - Numbering ([`NodeNumber`]): the root is 0, and the child at `index` of the sorted children of
//!   the directory numbered `parent` is the first 8 bytes, little-endian, of
//!   `SHA-256("tierstore lazy tree node\0" || parent as u64 LE || index as u64 LE)`. A number is a
//!   function of the path alone (the indices of its names in their directories' records), so two
//!   processes give one path of one tree one number whatever order they looked it up in, and a
//!   directory reached at two paths (one record shared by two places) gives its entries a number
//!   at each. Two paths of one tree have one number with a chance under `n² / 2^65` for `n`
//!   entries (about 2^-17 at the format's limit of 2^24 entries); the tree does not detect it,
//!   since it keeps no map, and never mixes the two entries up, since a node carries the digest
//!   it is read from, not its number.
//!
//! Writes go to a layer above the mount; designed in a later task.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::iter;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use tokio::sync::OnceCell;

use crate::tree_record::MAX_DIR_ENTRIES;
use crate::tree_record_store::folder_record;
use crate::{
    ContentStore, Error, Mode, RecordChild, RecordError, TreeDigest, TreeRecord, TreeStoreError,
    tree_record_key,
};

/// Where a [`LazyTree`] gets the bytes of a folder record.
pub trait FolderSource: Send + Sync {
    /// The bytes stored for the folder record named `digest`, unchecked: the tree checks them.
    ///
    /// # Errors
    /// [`Error::NotFound`] if the source has no record of the digest; any other error of the
    /// source.
    fn folder(&self, digest: &TreeDigest) -> impl Future<Output = Result<Bytes, Error>> + Send;
}

/// A [`ContentStore`] as a [`FolderSource`]: the get of the object `trees/<digest>`.
impl<S: ContentStore + ?Sized> FolderSource for S {
    async fn folder(&self, digest: &TreeDigest) -> Result<Bytes, Error> {
        self.get_content(&tree_record_key(digest)).await
    }
}

/// The bounds of a [`LazyTree`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LazyLimits {
    /// The most folder records kept (held, or being fetched) at once.
    pub records: NonZeroUsize,
    /// The most children of one directory (`trees.max_dir_entries`); a record with more is
    /// refused.
    pub max_dir_entries: usize,
}

impl LazyLimits {
    /// The records kept by default.
    pub const RECORDS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1023);
}

impl Default for LazyLimits {
    /// [`LazyLimits::RECORDS`] records, and the format's 1,000,000 children of a directory.
    fn default() -> Self {
        Self {
            records: Self::RECORDS,
            max_dir_entries: MAX_DIR_ENTRIES,
        }
    }
}

/// The number of an entry of a [`LazyTree`], a function of its path (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeNumber(u64);

/// What the hash of a child's number begins with.
const NUMBER_DOMAIN: &[u8] = b"tierstore lazy tree node\0";

impl NodeNumber {
    /// The root's number.
    pub const ROOT: Self = Self(0);

    /// The number as an integer.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }

    /// The number of the child at `index` of the sorted children of the directory numbered
    /// `self`.
    #[must_use]
    pub fn child(self, index: u64) -> Self {
        let mut hash = Sha256::new();
        hash.update(NUMBER_DOMAIN);
        hash.update(self.0.to_le_bytes());
        hash.update(index.to_le_bytes());
        let mut low = [0u8; 8];
        low.copy_from_slice(&hash.finalize()[..8]);
        Self(u64::from_le_bytes(low))
    }
}

/// A file of a tree: what its record says of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileSpan {
    /// The SHA-256 of its bytes.
    pub sha256: TreeDigest,
    /// Its length.
    pub size: u64,
    /// Its mode: the permission bits, setuid, setgid and sticky.
    pub mode: Mode,
}

/// What a node is, as the record that holds it says.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// A directory, by the digest of its own record.
    Dir(TreeDigest),
    File(FileSpan),
    Symlink(String),
}

/// An entry of a [`LazyTree`]: its number and what the record that holds it says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LazyNode {
    number: NodeNumber,
    kind: Kind,
}

impl LazyNode {
    /// Its number.
    #[must_use]
    pub fn number(&self) -> NodeNumber {
        self.number
    }

    /// Whether it is a directory.
    #[must_use]
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Dir(_))
    }

    /// Its digest, size and mode if it is a file.
    #[must_use]
    pub fn file(&self) -> Option<&FileSpan> {
        match &self.kind {
            Kind::File(span) => Some(span),
            _ => None,
        }
    }

    /// What it says if it is a symbolic link.
    #[must_use]
    pub fn target(&self) -> Option<&str> {
        match &self.kind {
            Kind::Symlink(target) => Some(target),
            _ => None,
        }
    }

    /// The child at `index` of the directory numbered `parent`.
    fn child(parent: NodeNumber, index: usize, child: &RecordChild) -> Self {
        let kind = match child {
            RecordChild::Dir { digest, .. } => Kind::Dir(*digest),
            RecordChild::File {
                mode, size, sha256, ..
            } => Kind::File(FileSpan {
                sha256: *sha256,
                size: *size,
                mode: *mode,
            }),
            RecordChild::Symlink { target, .. } => Kind::Symlink(target.clone()),
        };
        Self {
            number: parent.child(index as u64),
            kind,
        }
    }
}

/// The attributes of a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LazyStat {
    /// A directory: the mode of its own record, and how many children it has.
    Dir {
        /// Its mode.
        mode: Mode,
        /// Its children.
        entries: u64,
    },
    /// A file.
    File(FileSpan),
    /// A symbolic link (served as [`Mode::SYMLINK`]): the length of what it says.
    Symlink {
        /// The length of its target in bytes.
        len: u64,
    },
}

/// Why a call of a [`LazyTree`] failed. A failure is the call's alone: nothing of it is kept.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LazyError {
    /// A folder record was not had: missing, failed, not hashing to its digest, not a record, or
    /// with more children than [`LazyLimits::max_dir_entries`].
    #[error(transparent)]
    Record(#[from] TreeStoreError),
    /// A lookup or a listing of a node that is not a directory.
    #[error("node {0:#018x} is not a directory")]
    NotADirectory(u64),
}

/// A record in the cache: fetched once by whoever comes first, shared by those who wait for it.
type Slot = Arc<OnceCell<Arc<TreeRecord>>>;

/// The records kept, and the order they were last used in.
#[derive(Default)]
struct Cache {
    slots: HashMap<TreeDigest, (u64, Slot)>,
    /// The digests by the tick of their last use: the first is the one used longest ago.
    used: BTreeMap<u64, TreeDigest>,
    tick: u64,
}

impl Cache {
    /// The slot of `digest`, marked as used now. One is made if there is none, after the slot
    /// used longest ago is dropped if the cache holds `cap` (a fetch under way in a dropped slot
    /// still ends for those waiting on it; its record is not kept).
    fn slot(&mut self, digest: &TreeDigest, cap: usize) -> Slot {
        self.tick += 1;
        let tick = self.tick;
        if let Some((last, slot)) = self.slots.get_mut(digest) {
            self.used.remove(&*last);
            *last = tick;
            self.used.insert(tick, *digest);
            return Arc::clone(slot);
        }
        let over = (self.slots.len() + 1).saturating_sub(cap);
        let dropped: Vec<TreeDigest> = iter::from_fn(|| self.used.pop_first())
            .take(over)
            .map(|(_, digest)| digest)
            .collect();
        for digest in dropped {
            self.slots.remove(&digest);
        }
        let slot = Slot::default();
        self.slots.insert(*digest, (tick, Arc::clone(&slot)));
        self.used.insert(tick, *digest);
        slot
    }
}

/// A tree of folder records, read one directory at a time (module docs).
pub struct LazyTree<S> {
    source: Arc<S>,
    root: TreeDigest,
    limits: LazyLimits,
    cache: Mutex<Cache>,
}

impl<S> std::fmt::Debug for LazyTree<S> {
    /// The root and the bounds, not the records.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyTree")
            .field("root", &self.root)
            .field("limits", &self.limits)
            .field("cached", &self.cached())
            .finish_non_exhaustive()
    }
}

impl<S> LazyTree<S> {
    /// How many records are kept (held, or being fetched): at most [`LazyLimits::records`].
    #[must_use]
    pub fn cached(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .slots
            .len()
    }
}

impl<S: FolderSource> LazyTree<S> {
    /// The tree whose root's record is `root`, read from `source` within `limits`. Nothing is
    /// fetched until a call needs it.
    #[must_use]
    pub fn new(source: Arc<S>, root: TreeDigest, limits: LazyLimits) -> Self {
        Self {
            source,
            root,
            limits,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// The root: a directory numbered [`NodeNumber::ROOT`]. Nothing is fetched.
    #[must_use]
    pub fn root(&self) -> LazyNode {
        LazyNode {
            number: NodeNumber::ROOT,
            kind: Kind::Dir(self.root),
        }
    }

    /// The child of `dir` named `name`, or none; `dir`'s record is fetched if it is not kept, and
    /// nothing else (not the child's, if it is a directory).
    ///
    /// # Errors
    /// [`LazyError::NotADirectory`] if `dir` is not a directory; [`LazyError::Record`] if its
    /// record was not had.
    pub async fn lookup(&self, dir: &LazyNode, name: &str) -> Result<Option<LazyNode>, LazyError> {
        let record = self.dir_record(dir).await?;
        let children = record.children();
        Ok(children
            .binary_search_by(|child| child.name().cmp(name))
            .ok()
            .and_then(|index| {
                children
                    .get(index)
                    .map(|child| LazyNode::child(dir.number, index, child))
            }))
    }

    /// The children of `dir` with their names, sorted by name; as [`LazyTree::lookup`], only
    /// `dir`'s record is fetched.
    ///
    /// # Errors
    /// As [`LazyTree::lookup`].
    pub async fn list(&self, dir: &LazyNode) -> Result<Vec<(String, LazyNode)>, LazyError> {
        let record = self.dir_record(dir).await?;
        Ok(record
            .children()
            .iter()
            .enumerate()
            .map(|(index, child)| {
                (
                    child.name().to_owned(),
                    LazyNode::child(dir.number, index, child),
                )
            })
            .collect())
    }

    /// The attributes of `node`. A directory's mode is in its own record, which is fetched if it
    /// is not kept; a file or a link is answered from the node, with no fetch.
    ///
    /// # Errors
    /// [`LazyError::Record`] if a directory's record was not had.
    pub async fn stat(&self, node: &LazyNode) -> Result<LazyStat, LazyError> {
        Ok(match &node.kind {
            Kind::Dir(digest) => {
                let record = self.record(digest).await?;
                LazyStat::Dir {
                    mode: record.mode(),
                    entries: record.children().len() as u64,
                }
            }
            Kind::File(span) => LazyStat::File(*span),
            Kind::Symlink(target) => LazyStat::Symlink {
                len: target.len() as u64,
            },
        })
    }

    /// The record of directory `dir`.
    async fn dir_record(&self, dir: &LazyNode) -> Result<Arc<TreeRecord>, LazyError> {
        let Kind::Dir(digest) = &dir.kind else {
            return Err(LazyError::NotADirectory(dir.number.0));
        };
        Ok(self.record(digest).await?)
    }

    /// The record `digest`, from the cache or fetched once for all who ask it meanwhile.
    async fn record(&self, digest: &TreeDigest) -> Result<Arc<TreeRecord>, TreeStoreError> {
        let slot = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .slot(digest, self.limits.records.get());
        slot.get_or_try_init(|| self.fetch(digest))
            .await
            .map(Arc::clone)
    }

    /// Fetches and checks the record `digest`.
    async fn fetch(&self, digest: &TreeDigest) -> Result<Arc<TreeRecord>, TreeStoreError> {
        let key = tree_record_key(digest);
        let got = self.source.folder(digest).await;
        let record = folder_record(key.clone(), digest, got)?;
        if record.children().len() > self.limits.max_dir_entries {
            return Err(TreeStoreError::Unreadable {
                source: RecordError::DirectoryTooLarge(key.clone()),
                key,
            });
        }
        Ok(Arc::new(record))
    }
}

#[cfg(test)]
#[path = "tree_lazy_tests.rs"]
mod tests;
