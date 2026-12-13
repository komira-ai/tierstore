//! A tree of the mount, for lookups: flattened (its entries in the order of their indices, and for
//! each directory the indices of its children), or an image read in place (below). A tree a placement shows at an fs location also has the
//! mode of each entry, as stored, and the path of the location.
//!
//! A tree that is a version 2 tree list (a placement's, or one of `trees/` named by the list's
//! digest, which has no location) is held as its image ([`ListImage`]), mapped from
//! the list's file and shared with every other holder of the list in the process (the tree store
//! among them, `server/local_cache/trees/mapped.rs`), and read in place: an entry's index is its
//! place in the image, a directory's children are a range of indices sorted by name, and an entry
//! is made from its record when it is asked for. Nothing is held per entry, and the list's bytes
//! are not on the heap: they are budgeted apart, under `fs.tree_list_ram_bytes`
//! (`core/lists.rs`).
//!
//! A tree of TSTR folder records is read lazily (`core/lazy.rs`): its root is its one entry here,
//! index 0, and every entry below it is answered by the core's lazy reader, numbered apart
//! (`ino.rs`), never by index.

use std::ops::Range;
use std::sync::Arc;

use crate::TreeDigest;
use crate::tree_image_list::{ImageKind, ListImage};
use crate::tree_manifest::{BlobSource, EntryKind, TreeEntry};

use super::core::lazy::Lazy;

/// What the allocation of an `Arc<str>` holds besides the text: its two counts.
const ARC_HEADER: usize = 2 * size_of::<usize>();

/// The entries of one tree.
#[derive(Debug)]
pub(super) struct Tree {
    body: Body,
    /// The fs location of a placed tree: names joined by `/`.
    location: Option<String>,
    /// The bytes the tree holds on the heap, estimated when it is made ([`Tree::heap_bytes`]).
    heap: u64,
}

/// How the entries of a tree are held.
#[derive(Debug)]
enum Body {
    /// Every entry, made once.
    Listed {
        entries: Vec<TreeEntry>,
        /// `starts[i]..starts[i + 1]` is where the children of entry `i` are in `kids`.
        starts: Vec<u32>,
        /// The indices of the children of every entry, grouped by parent, each group in the order
        /// of the manifest (sorted by name).
        kids: Vec<u32>,
        /// The mode of every entry, by index, for a placed tree; empty for a tree of manifests,
        /// whose modes follow from the kinds.
        modes: Vec<u16>,
    },
    /// A version 2 tree list, read in place, shared with the other holders of the list.
    Image(Arc<ListImage>),
    /// A tree of folder records, read lazily: the root is its only entry.
    Lazy(Arc<Lazy>),
}

/// The indices of the children of a directory, in name order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Kids<'a> {
    /// Listed one by one.
    Listed(&'a [u32]),
    /// The indices of a range: the children of a directory of an image.
    Range(Range<u32>),
}

impl Kids<'_> {
    /// Those from the `at`-th on, in order.
    pub(super) fn from(&self, at: usize) -> impl Iterator<Item = u32> + '_ {
        let (listed, range) = match self {
            Self::Listed(kids) => (kids.get(at..).unwrap_or_default(), 0..0),
            Self::Range(range) => {
                let start =
                    u32::try_from(at).map_or(range.end, |at| range.start.saturating_add(at));
                (&[][..], start.min(range.end)..range.end)
            }
        };
        listed.iter().copied().chain(range)
    }

    /// The place of the first that `before` is false of: they are all before the others.
    pub(super) fn partition_point(&self, before: impl Fn(u32) -> bool) -> usize {
        match self {
            Self::Listed(kids) => kids.partition_point(|kid| before(*kid)),
            Self::Range(range) => {
                let (mut low, mut high) = (range.start, range.end);
                while low < high {
                    let middle = low + (high - low) / 2;
                    if before(middle) {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                (low - range.start) as usize
            }
        }
    }
}

impl Tree {
    /// The tree of `entries`, which `flatten` made: the root first, a parent before its children.
    #[cfg(test)]
    pub(super) fn new(entries: Vec<TreeEntry>) -> Self {
        Self::listed(entries, Vec::new(), None)
    }

    /// The tree of `entries` with the stored `modes`, at `location` if it is placed.
    fn listed(entries: Vec<TreeEntry>, modes: Vec<u16>, location: Option<String>) -> Self {
        let mut starts = vec![0u32; entries.len() + 1];
        for parent in entries.iter().filter_map(|entry| entry.parent) {
            starts[parent as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut next = starts.clone();
        let mut kids = vec![0u32; entries.len().saturating_sub(1)];
        for entry in &entries {
            if let Some(parent) = entry.parent {
                kids[next[parent as usize] as usize] = entry.index;
                next[parent as usize] += 1;
            }
        }
        let names: usize = entries
            .iter()
            .map(|entry| entry.name.len() + ARC_HEADER)
            .sum();
        let heap = size_of::<TreeEntry>() * entries.capacity()
            + names
            + size_of::<u32>() * (starts.capacity() + kids.capacity())
            + size_of::<u16>() * modes.capacity()
            + location.as_ref().map_or(0, String::capacity);
        Self {
            body: Body::Listed {
                entries,
                starts,
                kids,
                modes,
            },
            location,
            heap: heap as u64,
        }
    }

    /// The tree of `entries` that a placement shows at the fs location `location`, with the mode
    /// of each entry in `modes`, by index.
    pub(super) fn placed(entries: Vec<TreeEntry>, modes: Vec<u16>, location: String) -> Self {
        Self::listed(entries, modes, Some(location))
    }

    /// The tree that is the image `image`: one a placement shows at the fs location `location`,
    /// or, with none, the tree of `trees/` the list is.
    pub(super) fn image(image: Arc<ListImage>, location: Option<String>) -> Self {
        let keys: usize = image
            .keys()
            .iter()
            .map(|key| size_of::<Arc<str>>() + key.len() + ARC_HEADER)
            .sum();
        let heap = keys + location.as_ref().map_or(0, String::capacity);
        Self {
            body: Body::Image(image),
            location,
            heap: heap as u64,
        }
    }

    /// The tree of folder records `lazy`, read lazily.
    pub(super) fn lazy(lazy: Arc<Lazy>) -> Self {
        Self {
            body: Body::Lazy(lazy),
            location: None,
            heap: 0,
        }
    }

    /// The lazy reader of a tree of folder records; none for any other tree.
    pub(super) fn lazily(&self) -> Option<&Arc<Lazy>> {
        match &self.body {
            Body::Lazy(lazy) => Some(lazy),
            Body::Listed { .. } | Body::Image(_) => None,
        }
    }

    /// The bytes the tree holds on the heap, an estimate made when it was made: for a flattened
    /// tree its entries, their names, the tables of children and modes, and its location; for an
    /// image the keys of its packs and its location (the list itself is mapped, and budgeted
    /// apart: [`Tree::list`]). The targets of links and
    /// the keys of the packs a flattened tree's files are read from are shared by the entries
    /// that name them and are not counted, nor is what the allocator adds to each block.
    /// A tree read lazily holds the entries it was asked for, which it counts as they come
    /// (`core/lazy.rs`).
    pub(super) fn heap_bytes(&self) -> u64 {
        match &self.body {
            Body::Lazy(lazy) => lazy.heap_bytes(),
            Body::Listed { .. } | Body::Image(_) => self.heap,
        }
    }

    /// The list the tree is read from, if it is an image.
    pub(super) fn list(&self) -> Option<&Arc<ListImage>> {
        match &self.body {
            Body::Image(image) => Some(image),
            Body::Listed { .. } | Body::Lazy(_) => None,
        }
    }

    /// The stored mode of the entry `index` of a placed tree; none for a tree of manifests.
    pub(super) fn mode(&self, index: u32) -> Option<u16> {
        match &self.body {
            Body::Listed { modes, .. } => modes.get(index as usize).copied(),
            Body::Image(image) => image.mode(index).map(|mode| mode.bits()),
            Body::Lazy(_) => None,
        }
    }

    /// The fs location a placed tree is shown at; none for a tree of manifests.
    pub(super) fn location(&self) -> Option<&str> {
        self.location.as_deref()
    }

    /// How many entries the tree has, the root included.
    pub(super) fn len(&self) -> usize {
        match &self.body {
            Body::Listed { entries, .. } => entries.len(),
            Body::Image(image) => image.len(),
            Body::Lazy(_) => 1,
        }
    }

    /// The entry with index `index`.
    pub(super) fn entry(&self, index: u32) -> Option<TreeEntry> {
        let image = match &self.body {
            Body::Listed { entries, .. } => return entries.get(index as usize).cloned(),
            Body::Image(image) => image,
            Body::Lazy(lazy) => return (index == 0).then(|| lazy.root_entry()),
        };
        let entry = image.entry(index)?;
        let kind = match entry.kind {
            ImageKind::Dir { .. } => EntryKind::Dir {
                digest: TreeDigest::from_bytes([0; 32]),
                size: 0,
            },
            ImageKind::File {
                mode,
                size,
                sha256,
                span,
            } => EntryKind::File {
                digest: sha256,
                size,
                exec: mode.bits() & 0o111 != 0,
                source: span.map(|(key, offset)| BlobSource { key, offset }),
            },
            ImageKind::Symlink { target } => EntryKind::Symlink {
                target: Arc::from(target),
            },
        };
        Some(TreeEntry {
            index,
            parent: entry.parent,
            name: Arc::from(entry.name),
            kind,
        })
    }

    /// The indices of the children of the directory `dir`, by name; none for anything else.
    pub(super) fn children(&self, dir: u32) -> Kids<'_> {
        match &self.body {
            Body::Listed { starts, kids, .. } => Kids::Listed(listed(starts, kids, dir)),
            Body::Image(image) => Kids::Range(image.children(dir)),
            Body::Lazy(_) => Kids::Listed(&[]),
        }
    }

    /// The index of the child of `dir` called `name`.
    pub(super) fn child(&self, dir: u32, name: &str) -> Option<u32> {
        match &self.body {
            Body::Listed {
                entries,
                starts,
                kids,
                ..
            } => {
                let kids = listed(starts, kids, dir);
                let at = kids
                    .binary_search_by(|&kid| entries[kid as usize].name.as_ref().cmp(name))
                    .ok()?;
                Some(kids[at])
            }
            Body::Image(image) => image.child(dir, name),
            Body::Lazy(_) => None,
        }
    }

    /// The link count of the directory `dir`: 2 and its subdirectories.
    pub(super) fn links(&self, dir: u32) -> u32 {
        let dirs = match &self.body {
            Body::Listed {
                entries,
                starts,
                kids,
                ..
            } => listed(starts, kids, dir)
                .iter()
                .filter(|&&kid| matches!(entries[kid as usize].kind, EntryKind::Dir { .. }))
                .count(),
            Body::Image(image) => image.children(dir).filter(|kid| image.is_dir(*kid)).count(),
            // Not known without the children's records: the core answers every directory of a
            // lazy tree with a link count of 1 (`core/lazy.rs`).
            Body::Lazy(_) => 0,
        };
        2 + u32::try_from(dirs).unwrap_or(u32::MAX)
    }
}

/// The children of `dir` among the listed `kids`, grouped by the `starts` of their parents.
fn listed<'a>(starts: &[u32], kids: &'a [u32], dir: u32) -> &'a [u32] {
    let (from, to) = (starts[dir as usize], starts[dir as usize + 1]);
    &kids[from as usize..to as usize]
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
