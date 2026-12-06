//! A tree as a CAS service writes one into the upstream, and the check of a mount of it.
//!
//! A tree of `files` files of `file_bytes` bytes each ([`Tree::new`]), every file's bytes its own
//! (its number first), all in one pack, `cas/p/<SHA-256 of the pack>`; a symbolic link `link` to
//! the first file and an empty file `empty` beside them. Its version 2 tree list is stored under
//! its key, `cas/l/<SHA-256 of the list>`, the ref a Prepare names, with its L2 sidecar,
//! `cas/l2/<the same id>`, as a CAS service stores a tree. The files are `d<n>/f<m>`, 256 to a
//! directory. [`Tree::without_sidecar`] is the same tree stored as a list alone, as a tree is
//! stored when its pack's cells were not known (the miss path of a build service).
//!
//! Every pack of those trees is under [`PACK_PREFIX`], the lists and sidecars are not: a stall of
//! that prefix holds the reads of the files' bytes and lets a node read the tree's list and place
//! it.
//!
//! [`Tree::update_check`] is one of the two trees of tierstore's update check (its
//! `update-hook verify`, `src/server/provider/check.rs` of the `tierstore` crate): a tree a node
//! serves from its own memory, never from the upstream, made here again from its files by the same
//! writers, so that its key is the key the node knows ([`UPDATE_CHECK_LISTS`] holds the node's
//! bytes, and a test holds the two equal).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use tierstore::{BlobSource, ListEntry, ListKind, Mode, TreeDigest, TreeList, tree_list_key};
use tierstore_list::{PackCells, PackInfo, sidecar_from_v2, sidecar_key};

/// The start of the key of every pack of [`Tree::new`].
pub(crate) const PACK_PREFIX: &str = "cas/p/";

/// The start of the key of the pack of the update check's trees, before the hex of its SHA-256.
pub(crate) const CHECK_PACK_PREFIX: &str = "cas/check/";

/// The bytes of the version 2 lists of the update check's two trees as tierstore keeps them, the
/// tree with its sidecar first: what a node serves from memory under their keys.
pub const UPDATE_CHECK_LISTS: [&[u8]; 2] = [
    include_bytes!("../../tierstore/src/server/provider/check/with_sidecar.list"),
    include_bytes!("../../tierstore/src/server/provider/check/without_sidecar.list"),
];

/// The most files a tree may have.
pub(crate) const MOST_FILES: usize = 1_000_000;

/// The fewest bytes of a file: its number, so that no two files share bytes.
pub(crate) const LEAST_FILE_BYTES: usize = 8;

/// The files a directory of the tree holds.
const PER_DIR: usize = 256;

/// The path of the link, and of the empty file.
const LINK: &str = "link";
const EMPTY: &str = "empty";

/// The files of the update check's pack, in its order: the executable, the plain file, and the
/// `variant` of the tree placed from its sidecar and of the one placed from its list.
const CHECK_TOOL: &[u8] =
    b"#!/bin/sh\n# tierstore update check: read back through the mount\nexit 0\n";
const CHECK_DATA: &[u8] = b"tierstore update check: the bytes of a file the provider placed\n";
const CHECK_FROM_SIDECAR: &[u8] = b"placed from its L2 sidecar\n";
const CHECK_FROM_LIST: &[u8] = b"placed from its tree list\n";

/// Why a tree could not be made.
#[derive(Debug, thiserror::Error)]
pub enum TreeError {
    /// A shape out of bounds: no file, more than [`MOST_FILES`], or files of fewer than
    /// [`LEAST_FILE_BYTES`] bytes.
    #[error(
        "a tree of {files} files of {file_bytes} bytes: 1 to {MOST_FILES} files of at least {LEAST_FILE_BYTES} bytes"
    )]
    Shape {
        /// The files asked for.
        files: usize,
        /// The bytes of each.
        file_bytes: usize,
    },
    /// The list could not be written as version 2.
    #[error("the tree list: {0}")]
    List(#[from] tierstore::TreeListError),
    /// The sidecar could not be written.
    #[error("the L2 sidecar: {0}")]
    Sidecar(#[from] tierstore_list::WriteError),
}

/// One file of the tree: where it is, where its bytes are in the pack, how many, their digest,
/// and its mode.
#[derive(Clone, Debug)]
struct File {
    path: String,
    offset: u64,
    size: usize,
    sha256: TreeDigest,
    mode: u16,
}

/// What a tree is made of before its list is written: its pack and the key the pack is stored
/// under, its files in the pack, its links and the directories it lists on their own.
struct Parts {
    pack_key: String,
    pack: Vec<u8>,
    files: Vec<File>,
    links: Vec<(String, String)>,
    dirs: Vec<String>,
}

/// One of the two trees of the update check ([`Tree::update_check`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    /// The tree with its L2 sidecar, the check's source 0.
    WithSidecar,
    /// The tree without an L2 sidecar, the check's source 1.
    WithoutSidecar,
}

/// A tree and the objects that hold it (module docs).
#[derive(Clone, Debug)]
pub struct Tree {
    key: String,
    sidecar_key: String,
    objects: Vec<(String, Vec<u8>)>,
    files: Vec<File>,
    /// The indexes in `files` of the files with bytes, in order: those [`Tree::nth_path`] and
    /// [`Tree::check_nth`] count round (the numbered files of [`Tree::new`]).
    filled: Vec<usize>,
    links: Vec<(String, String)>,
    dirs: Vec<String>,
}

impl Tree {
    /// The tree `name` of `files` files of `file_bytes` bytes each.
    ///
    /// # Errors
    /// [`TreeError`]: the shape is out of bounds, or the list or the sidecar cannot be written.
    pub fn new(name: &str, files: usize, file_bytes: usize) -> Result<Self, TreeError> {
        if files == 0 || files > MOST_FILES || file_bytes < LEAST_FILE_BYTES {
            return Err(TreeError::Shape { files, file_bytes });
        }
        let mut pack = Vec::with_capacity(files * file_bytes);
        let mut made = Vec::with_capacity(files + 1);
        for n in 0..files {
            let bytes = bytes_of(name, n, file_bytes);
            made.push(File {
                path: format!("d{:04}/f{n:07}", n / PER_DIR),
                offset: pack.len() as u64,
                size: file_bytes,
                sha256: TreeDigest::of(&bytes),
                mode: Mode::FILE.bits(),
            });
            pack.extend_from_slice(&bytes);
        }
        made.push(empty_file(EMPTY));
        let links = vec![(LINK.to_owned(), made[0].path.clone())];
        let pack_key = format!("{PACK_PREFIX}{}", TreeDigest::of(&pack));
        Self::of(
            Parts {
                pack_key,
                pack,
                files: made,
                links,
                dirs: Vec::new(),
            },
            true,
        )
    }

    /// The tree `which` of the update check, as tierstore's check makes it: the files `bin/tool`
    /// (executable), `data/one`, `data/empty` and `variant` (which says how the tree was placed),
    /// the empty directory `data/dir` and the link `tool` to `bin/tool`, every file in one pack
    /// under [`CHECK_PACK_PREFIX`]; with its L2 sidecar, or with its list alone.
    ///
    /// # Errors
    /// [`TreeError`]: the list or the sidecar cannot be written.
    pub fn update_check(which: UpdateCheck) -> Result<Self, TreeError> {
        let blobs = [CHECK_TOOL, CHECK_DATA, CHECK_FROM_SIDECAR, CHECK_FROM_LIST];
        let pack = blobs.concat();
        let at = |n: usize| blobs[..n].iter().map(|blob| blob.len() as u64).sum();
        let file = |path: &str, n: usize, mode: u16| File {
            path: path.to_owned(),
            offset: at(n),
            size: blobs[n].len(),
            sha256: TreeDigest::of(blobs[n]),
            mode,
        };
        let (variant, sidecar) = match which {
            UpdateCheck::WithSidecar => (2, true),
            UpdateCheck::WithoutSidecar => (3, false),
        };
        let files = vec![
            file("bin/tool", 0, 0o755),
            empty_file("data/empty"),
            file("data/one", 1, Mode::FILE.bits()),
            file("variant", variant, Mode::FILE.bits()),
        ];
        let pack_key = format!("{CHECK_PACK_PREFIX}{}", TreeDigest::of(&pack));
        Self::of(
            Parts {
                pack_key,
                pack,
                files,
                links: vec![("tool".to_owned(), "bin/tool".to_owned())],
                dirs: vec!["data/dir".to_owned()],
            },
            sidecar,
        )
    }

    /// The tree of `parts`: its list written as version 2, and its L2 sidecar when `sidecar`.
    fn of(parts: Parts, sidecar: bool) -> Result<Self, TreeError> {
        let Parts {
            pack_key,
            pack,
            files,
            links,
            dirs,
        } = parts;
        let at: Arc<str> = Arc::from(pack_key.as_str());
        let mut entries: Vec<ListEntry> = files
            .iter()
            .map(|file| ListEntry {
                path: file.path.clone(),
                kind: ListKind::File {
                    mode: Mode::new(file.mode).unwrap_or(Mode::FILE),
                    size: file.size as u64,
                    source: (file.size > 0).then(|| BlobSource {
                        key: Arc::clone(&at),
                        offset: file.offset,
                    }),
                    sha256: (file.size > 0).then_some(file.sha256),
                },
            })
            .collect();
        entries.extend(dirs.iter().map(|dir| ListEntry {
            path: dir.clone(),
            kind: ListKind::Dir {
                mode: Mode::new(0o755).unwrap_or(Mode::FILE),
            },
        }));
        entries.extend(links.iter().map(|(path, target)| ListEntry {
            path: path.clone(),
            kind: ListKind::Symlink {
                target: target.clone(),
            },
        }));
        let v2 = TreeList { entries }.encode_v2()?;
        let key = tree_list_key(&v2);
        let sidecar_key = sidecar_key(TreeDigest::of(&v2).as_bytes());
        let mut objects = Vec::with_capacity(3);
        if sidecar {
            let cells = PackCells::of(&pack);
            let made = sidecar_from_v2(&v2, |named| {
                (named == pack_key).then(|| PackInfo {
                    cells: cells.clone(),
                    ..PackInfo::default()
                })
            })?;
            objects.push((pack_key, pack));
            objects.push((key.clone(), v2));
            objects.push((sidecar_key.clone(), made));
        } else {
            objects.push((pack_key, pack));
            objects.push((key.clone(), v2));
        }
        let filled = (files.iter().enumerate())
            .filter(|(_, file)| file.size > 0)
            .map(|(at, _)| at)
            .collect();
        Ok(Self {
            key,
            sidecar_key,
            objects,
            files,
            filled,
            links,
            dirs,
        })
    }

    /// The same tree stored as its list alone: its pack and its list, no L2 sidecar.
    #[must_use]
    pub fn without_sidecar(mut self) -> Self {
        self.objects.retain(|(key, _)| *key != self.sidecar_key);
        self
    }

    /// The key of the tree's list: the ref of a Prepare.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The key of the tree's L2 sidecar, whether it is stored or not.
    #[must_use]
    pub fn sidecar_key(&self) -> &str {
        &self.sidecar_key
    }

    /// The key of the pack its files lie in.
    #[must_use]
    pub fn pack_key(&self) -> &str {
        &self.objects[0].0
    }

    /// The objects that hold the tree, each `(key, bytes)`: the pack, the list, and the sidecar
    /// when it has one.
    #[must_use]
    pub fn objects(&self) -> &[(String, Vec<u8>)] {
        &self.objects
    }

    /// The first file of the tree that has bytes: its path and its digest, which a job that keeps
    /// the tree open reads again.
    #[must_use]
    pub fn first_file(&self) -> (&str, TreeDigest) {
        self.files
            .iter()
            .find(|file| file.size > 0)
            .map_or(("", TreeDigest::of(b"")), |file| {
                (file.path.as_str(), file.sha256)
            })
    }

    /// Reads the tree at `root`, a mount of it, as a job would: every file's bytes, each empty
    /// file, each link's target and each directory listed on its own. The first thing that is not
    /// as the tree has it, if any.
    ///
    /// # Errors
    /// [`TreeFault`]: a path that cannot be read, or that differs from the tree's.
    pub fn check(&self, root: &Path) -> Result<(), TreeFault> {
        for file in &self.files {
            self.check_file(root, file)?;
        }
        for (path, want) in &self.links {
            let target = std::fs::read_link(root.join(path)).map_err(unreadable(path))?;
            if target != Path::new(want) {
                return Err(TreeFault::Differs {
                    path: path.clone(),
                    what: format!("a link to {}", target.display()),
                });
            }
        }
        for dir in &self.dirs {
            let found = std::fs::symlink_metadata(root.join(dir)).map_err(unreadable(dir))?;
            if !found.is_dir() {
                return Err(TreeFault::Differs {
                    path: dir.clone(),
                    what: "not a directory".to_owned(),
                });
            }
        }
        Ok(())
    }

    /// The path of file `n` of the tree's files with bytes (the empty file is not one), counted
    /// from 0 and from the first again after the last.
    #[must_use]
    pub fn nth_path(&self, n: usize) -> &str {
        &self.nth(n).path
    }

    /// The bytes of file `n` of the tree's files with bytes, counted as [`Tree::nth_path`]
    /// counts them.
    #[must_use]
    pub fn nth_bytes(&self, n: usize) -> &[u8] {
        let file = self.nth(n);
        let at = usize::try_from(file.offset).unwrap_or(usize::MAX);
        self.objects[0]
            .1
            .get(at..at.saturating_add(file.size))
            .unwrap_or_default()
    }

    /// The count of the tree's files with bytes, those [`Tree::nth_path`] counts round.
    #[must_use]
    pub fn files(&self) -> usize {
        self.filled.len()
    }

    /// Reads one file of the tree at `root`, a mount of it: file `n` of the tree's files with
    /// bytes, counted as [`Tree::nth_path`] counts them.
    ///
    /// # Errors
    /// [`TreeFault`]: the file cannot be read, or its bytes differ from the tree's.
    pub(crate) fn check_nth(&self, root: &Path, n: usize) -> Result<(), TreeFault> {
        self.check_file(root, self.nth(n))
    }

    /// File `n` of the files with bytes, round and round (every tree has one: [`Tree::new`] makes
    /// at least one of at least [`LEAST_FILE_BYTES`], and the update check's have three).
    fn nth(&self, n: usize) -> &File {
        &self.files[self.filled[n % self.filled.len()]]
    }

    /// Reads `file` at `root` and compares its bytes to the tree's.
    fn check_file(&self, root: &Path, file: &File) -> Result<(), TreeFault> {
        if file.size == 0 {
            let empty = std::fs::metadata(root.join(&file.path)).map_err(unreadable(&file.path))?;
            if !empty.is_file() || empty.len() != 0 {
                return Err(TreeFault::Differs {
                    path: file.path.clone(),
                    what: format!("{} bytes, not an empty file", empty.len()),
                });
            }
            return Ok(());
        }
        let bytes = std::fs::read(root.join(&file.path)).map_err(unreadable(&file.path))?;
        if bytes.len() != file.size || TreeDigest::of(&bytes) != file.sha256 {
            return Err(TreeFault::Differs {
                path: file.path.clone(),
                what: format!(
                    "{} bytes that are not the tree's {}",
                    bytes.len(),
                    file.size
                ),
            });
        }
        Ok(())
    }

    /// Lists every directory of the tree at `root`, a mount of it, as `ls -R` does, without
    /// following a link: the paths found must be exactly the tree's (its directories, files and
    /// links).
    ///
    /// # Errors
    /// [`TreeFault`]: a directory that cannot be listed, or a path the tree lacks or has and the
    /// listing does not.
    pub fn check_listing(&self, root: &Path) -> Result<(), TreeFault> {
        let mut want: BTreeSet<String> = (self.files.iter().map(|file| file.path.clone()))
            .chain(self.links.iter().map(|(path, _)| path.clone()))
            .chain(self.dirs.iter().cloned())
            .collect();
        let parents: Vec<String> = want.iter().flat_map(|path| ancestors(path)).collect();
        want.extend(parents);
        let mut found = BTreeSet::new();
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            let entries =
                std::fs::read_dir(root.join(&dir)).map_err(|why| TreeFault::Unreadable {
                    path: format!("{dir}/"),
                    why: why.to_string(),
                })?;
            // An entry the listing could not read is not found, and so named below.
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = if dir.is_empty() {
                    name
                } else {
                    format!("{dir}/{name}")
                };
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    dirs.push(path.clone());
                }
                found.insert(path);
            }
        }
        if let Some(path) = want.difference(&found).next() {
            return Err(TreeFault::Unreadable {
                path: path.clone(),
                why: "not in the listing of its directory".to_owned(),
            });
        }
        if let Some(path) = found.difference(&want).next() {
            return Err(TreeFault::Differs {
                path: path.clone(),
                what: "listed, and not in the tree".to_owned(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
impl Tree {
    /// Writes the tree at `root` as a mount of it shows it, for the tests of its reads.
    pub(crate) fn lay_out(&self, root: &Path) {
        let pack = &self.objects[0].1;
        std::fs::create_dir_all(root).unwrap();
        for file in &self.files {
            let path = root.join(&file.path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let at = usize::try_from(file.offset).unwrap();
            std::fs::write(&path, &pack[at..at + file.size]).unwrap();
        }
        for dir in &self.dirs {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (path, target) in &self.links {
            std::os::unix::fs::symlink(target, root.join(path)).unwrap();
        }
    }
}

/// An empty file at `path`, which has no bytes in the pack.
fn empty_file(path: &str) -> File {
    File {
        path: path.to_owned(),
        offset: 0,
        size: 0,
        sha256: TreeDigest::of(b""),
        mode: Mode::FILE.bits(),
    }
}

/// The directories `path` is below, the nearest last: `a`, `a/b` of `a/b/c`.
fn ancestors(path: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(slash) = path[at..].find('/') {
        at += slash;
        found.push(path[..at].to_owned());
        at += 1;
    }
    found
}

/// What a read of a mount found that is not the tree's ([`Tree::check`]).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TreeFault {
    /// A path that could not be read: an error of the mount, which a job sees as one.
    #[error("{path}: {why}")]
    Unreadable {
        /// The path in the tree.
        path: String,
        /// The error of the read.
        why: String,
    },
    /// A path read with what the tree does not have: a wrong answer, which a job cannot tell.
    #[error("{path}: {what}")]
    Differs {
        /// The path in the tree.
        path: String,
        /// What was read.
        what: String,
    },
}

/// The fault of the path `path` that an `io` call could not read, as the call's error.
fn unreadable(path: &str) -> impl FnOnce(std::io::Error) -> TreeFault {
    let path = path.to_owned();
    move |why| TreeFault::Unreadable {
        path,
        why: why.to_string(),
    }
}

/// The `len` bytes of file `n` of the tree `name`: `n`, then the name's bytes over and over.
fn bytes_of(name: &str, n: usize, len: usize) -> Vec<u8> {
    let mut bytes = (n as u64).to_le_bytes().to_vec();
    bytes.extend(
        name.bytes()
            .chain(std::iter::once(b'/'))
            .cycle()
            .take(len - LEAST_FILE_BYTES),
    );
    bytes
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
