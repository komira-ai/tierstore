//! The input tree of one reader, made from a tree of TSTR records: the version 2 tree list (`TSTREE`)
//! of the paths a client reads and of the blobs it is given that are not in the tree, and the key
//! its caller writes it under.
//!
//! [`input_tree`] walks from the root to each path, reading the record of each directory on the
//! way with [`read_folder_record`], each record at most once a call. A path that names a
//! directory brings in everything below it, so the records below it are read too. No other
//! record is read: a sibling of a directory on a path is known only as a name in its parent's
//! record, and is left out. The entries of the result are the paths, the directories above them
//! (with the modes of their records) and the extra blobs; [`TreeList::encode_v2`] lays them out.
//!
//! Nothing is written here: the caller stores [`InputTree::bytes`] create-only under
//! [`InputTree::key`] (`cas/l/<SHA-256 of the bytes>`), which is the ref of the reader's input tree.
//! `crates/tierstore/docs/tree-manifest.md` ("Making an input tree from a TSTR tree") is the
//! reference.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::tree_list::{
    ListEntry, ListKind, MAX_PATH_BYTES, TREE_LIST_PREFIX, TreeList, TreeListError, tree_list_key,
};
use crate::tree_list_v2::MAX_KEY_BYTES;
use crate::tree_manifest::{BlobSource, TreeDigest, is_valid_name};
use crate::tree_record::{Mode, RecordChild, TreeRecord};
use crate::tree_record_store::{ContentStore, TreeStoreError, read_folder_record};

/// A file of the input tree that is not in the TSTR tree, such as a file another run produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraBlob {
    /// The `/`-separated names from the root.
    pub path: String,
    /// The SHA-256 of the contents.
    pub sha256: TreeDigest,
    /// The length of the contents.
    pub size: u64,
    /// The permission bits.
    pub mode: Mode,
    /// Where the bytes are; with none, a file of size above 0 is the whole object
    /// `cas/l/<sha256>`. A file of size 0 has none.
    pub from: Option<BlobSource>,
}

/// The result of [`input_tree`]: the bytes of a version 2 tree list and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputTree {
    /// The bytes of the list.
    pub bytes: Vec<u8>,
    /// The key the caller writes the bytes under, create-only: `cas/l/<digest>`.
    pub key: String,
    /// The SHA-256 of the bytes.
    pub digest: TreeDigest,
}

/// Why an input tree was not made.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum InputTreeError {
    /// A path asked for that is not in the tree (the empty path among them).
    #[error("path {0:?} is not in the tree")]
    Missing(String),
    /// A path asked for that goes on below a file or a symbolic link of the tree.
    #[error("path {path:?} goes through {through:?}, which is not a directory")]
    ThroughFile {
        /// The path asked for.
        path: String,
        /// The file or link on it.
        through: String,
    },
    /// An extra blob whose path is empty, has a name that is empty, `.`, `..` or has a NUL, or is
    /// over [`MAX_PATH_BYTES`].
    #[error("extra blob has a bad path {0:?}")]
    BadPath(String),
    /// An extra blob of size 0 with a source, or one whose source has a key that is empty or over
    /// [`MAX_KEY_BYTES`], or ends past 2^64.
    #[error("extra blob {0:?} has a source it cannot have")]
    BadSource(String),
    /// An extra blob at a path of the tree, below a file or a link of the tree, or at a directory
    /// of the tree, as far as the records read show the tree.
    #[error("extra blob {extra:?} collides with {tree:?} of the tree")]
    Collision {
        /// The path of the extra blob.
        extra: String,
        /// The path of the tree it collides with.
        tree: String,
    },
    /// Two extra blobs at one path, or one below the other.
    #[error("extra blob {extra:?} collides with extra blob {other:?}")]
    Extras {
        /// The path of one.
        extra: String,
        /// The path of the other: the same, or a directory above it.
        other: String,
    },
    /// A record of the tree was not read.
    #[error("input tree: {0}")]
    Store(#[from] TreeStoreError),
    /// The entries did not make a list (a name over 255 bytes, a list over its bound).
    #[error("input tree: {0}")]
    Encode(#[from] TreeListError),
}

/// Makes the input tree of `paths` of the tree `root` and of the blobs `extra`, reading from
/// `store` the record of each directory on a path, and below a path that is a directory, and no
/// other; each at most once. Writes nothing.
///
/// The entries are exactly the paths, the directories above them, everything below a path that
/// is a directory, and the extra blobs. A directory takes the mode of its record; a directory
/// only an extra blob implies is 0755, even where the tree has it with another mode (its record
/// is not read). A file of the tree is
/// read from the whole object `cas/l/<sha256>`, as is an extra blob with no source. The order of
/// `paths` and of `extra`, and a path asked twice or below another, change nothing: the same
/// inputs give the same bytes and the same key. No paths and no blobs give the list of an empty
/// tree, and read nothing.
///
/// # Errors
/// [`InputTreeError::Missing`] or [`InputTreeError::ThroughFile`] for a path that is not one of
/// the tree, the first in sorted order; [`InputTreeError::BadPath`],
/// [`InputTreeError::BadSource`], [`InputTreeError::Collision`] or [`InputTreeError::Extras`]
/// for an extra blob; [`InputTreeError::Store`] for a record that was not read;
/// [`InputTreeError::Encode`] for entries that make no list.
pub async fn input_tree<S: ContentStore + ?Sized>(
    store: &S,
    root: TreeDigest,
    paths: &[String],
    extra: &[ExtraBlob],
) -> Result<InputTree, InputTreeError> {
    let mut paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    paths.sort_unstable();
    paths.dedup();
    let mut walk = Walk {
        store,
        records: HashMap::new(),
        entries: BTreeMap::new(),
    };
    for path in paths {
        walk.add_path(root, path).await?;
    }
    let extras = extras_by_path(extra)?;
    for blob in extras.values() {
        walk.check_extra(root, blob)?;
    }
    let mut entries = walk.entries;
    for (path, blob) in extras {
        let size = blob.size;
        let source = blob.from.clone().or_else(|| whole(&blob.sha256, size));
        let kind = ListKind::File {
            mode: blob.mode,
            size,
            source,
            sha256: Some(blob.sha256),
        };
        entries.insert(path.to_owned(), kind);
    }
    let list = TreeList {
        entries: entries
            .into_iter()
            .map(|(path, kind)| ListEntry { path, kind })
            .collect(),
    };
    let bytes = list.encode_v2()?;
    Ok(InputTree {
        key: tree_list_key(&bytes),
        digest: TreeDigest::of(&bytes),
        bytes,
    })
}

/// The source of a file of `size` bytes that is the whole object `cas/l/<sha256>`; none for a
/// file of size 0.
fn whole(sha256: &TreeDigest, size: u64) -> Option<BlobSource> {
    (size > 0).then(|| BlobSource {
        key: Arc::from(format!("{TREE_LIST_PREFIX}{sha256}")),
        offset: 0,
    })
}

/// The extra blobs by path, each checked alone and against the others.
fn extras_by_path(extra: &[ExtraBlob]) -> Result<BTreeMap<&str, &ExtraBlob>, InputTreeError> {
    let mut by_path = BTreeMap::new();
    for blob in extra {
        let path = blob.path.as_str();
        if path.len() > MAX_PATH_BYTES || !path.split('/').all(is_valid_name) {
            return Err(InputTreeError::BadPath(blob.path.clone()));
        }
        if let Some(from) = &blob.from {
            let key = from.key.len();
            let past_end = from.offset.checked_add(blob.size).is_none();
            if blob.size == 0 || key == 0 || key > MAX_KEY_BYTES || past_end {
                return Err(InputTreeError::BadSource(blob.path.clone()));
            }
        }
        if by_path.insert(path, blob).is_some() {
            return Err(InputTreeError::Extras {
                extra: blob.path.clone(),
                other: blob.path.clone(),
            });
        }
    }
    for path in by_path.keys() {
        let mut above = path.match_indices('/').map(|(at, _)| &path[..at]);
        if let Some(other) = above.find(|dir| by_path.contains_key(dir)) {
            return Err(InputTreeError::Extras {
                extra: (*path).to_owned(),
                other: other.to_owned(),
            });
        }
    }
    Ok(by_path)
}

/// The child of `record` named `name`.
fn child<'r>(record: &'r TreeRecord, name: &str) -> Option<&'r RecordChild> {
    let children = record.children();
    let at = children
        .binary_search_by(|child| child.name().cmp(name))
        .ok()?;
    children.get(at)
}

/// The first name of `rest` and what follows its `/`, if anything does.
fn first_name(rest: &str) -> (&str, Option<&str>) {
    match rest.split_once('/') {
        Some((name, tail)) => (name, Some(tail)),
        None => (rest, None),
    }
}

/// The records read so far and the entries of the tree they gave.
struct Walk<'s, S: ?Sized> {
    store: &'s S,
    records: HashMap<TreeDigest, TreeRecord>,
    entries: BTreeMap<String, ListKind>,
}

/// The record `digest`, read from `store` the first time it is asked for.
async fn record<'r, S: ContentStore + ?Sized>(
    store: &S,
    records: &'r mut HashMap<TreeDigest, TreeRecord>,
    digest: TreeDigest,
) -> Result<&'r TreeRecord, TreeStoreError> {
    match records.entry(digest) {
        Entry::Occupied(known) => Ok(known.into_mut()),
        Entry::Vacant(slot) => Ok(slot.insert(read_folder_record(store, &digest).await?)),
    }
}

impl<S: ContentStore + ?Sized> Walk<'_, S> {
    /// Walks from the root to `path`, adding each directory on the way, then the entry `path`
    /// names and, for a directory, everything below it.
    async fn add_path(&mut self, root: TreeDigest, path: &str) -> Result<(), InputTreeError> {
        let mut digest = root;
        let mut dir = "";
        let mut rest = path;
        loop {
            let (name, tail) = first_name(rest);
            let here = &path[..path.len() - tail.map_or(0, |tail| tail.len() + 1)];
            let record = record(self.store, &mut self.records, digest).await?;
            if !dir.is_empty() {
                let mode = record.mode();
                self.entries.insert(dir.to_owned(), ListKind::Dir { mode });
            }
            match (child(record, name).cloned(), tail) {
                (None, _) => return Err(InputTreeError::Missing(path.to_owned())),
                (Some(RecordChild::Dir { digest: next, .. }), Some(tail)) => {
                    (digest, dir, rest) = (next, here, tail);
                }
                (Some(found), None) => return Ok(self.take(here.to_owned(), found).await?),
                (Some(_), Some(_)) => {
                    return Err(InputTreeError::ThroughFile {
                        path: path.to_owned(),
                        through: here.to_owned(),
                    });
                }
            }
        }
    }

    /// Adds the entry `found` at `path` and, for a directory, everything below it.
    async fn take(&mut self, path: String, found: RecordChild) -> Result<(), TreeStoreError> {
        let mut stack = vec![(path, found)];
        while let Some((path, found)) = stack.pop() {
            let kind = match found {
                RecordChild::Dir { digest, .. } => {
                    let record = record(self.store, &mut self.records, digest).await?;
                    let below = record.children().iter();
                    stack.extend(below.map(|kid| (format!("{path}/{}", kid.name()), kid.clone())));
                    ListKind::Dir {
                        mode: record.mode(),
                    }
                }
                RecordChild::File {
                    mode, size, sha256, ..
                } => ListKind::File {
                    mode,
                    size,
                    source: whole(&sha256, size),
                    sha256: Some(sha256),
                },
                RecordChild::Symlink { target, .. } => ListKind::Symlink { target },
            };
            self.entries.insert(path, kind);
        }
        Ok(())
    }

    /// Refuses `blob` if, in the records read, its path is one of the tree, or a name above it
    /// is a file or a link of the tree. A directory whose record was not read is not looked into.
    fn check_extra(&self, root: TreeDigest, blob: &ExtraBlob) -> Result<(), InputTreeError> {
        let path = blob.path.as_str();
        let mut digest = root;
        let mut rest = path;
        while let Some(record) = self.records.get(&digest) {
            let (name, tail) = first_name(rest);
            let here = &path[..path.len() - tail.map_or(0, |tail| tail.len() + 1)];
            match (child(record, name), tail) {
                (None, _) => break,
                (Some(RecordChild::Dir { digest: next, .. }), Some(tail)) => {
                    (digest, rest) = (*next, tail);
                }
                (Some(_), _) => {
                    return Err(InputTreeError::Collision {
                        extra: path.to_owned(),
                        tree: here.to_owned(),
                    });
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "input_tree_tests.rs"]
mod tests;
