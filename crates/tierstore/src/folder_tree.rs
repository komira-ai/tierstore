//! A tree from a folder on disk: [`tree_from_folder`] walks the folder and gives the tree's
//! version 2 list, its id, its manifest (the L2 list) and the objects that hold the files' bytes,
//! as `tierstore tree put` sends them (`docs/design/trees-for-users.md`, sections 3.1 to 3.3).
//! Nothing is sent and nothing is written: the folder is only read.
//!
//! What the tree records of each entry (3.1):
//!
//! - a folder is a directory of mode 0755, an empty one included;
//! - a file is a file of mode 0755 if its owner may run it, else 0644, with its size and SHA-256;
//!   a file of size 0 names no object;
//! - a symbolic link is a link with its target as written, never followed;
//! - anything else (a FIFO, a socket, a device), a name or link target that is not UTF-8, a name
//!   over 255 bytes, a path or link target over 4096 bytes and an entry that cannot be read are
//!   refused, naming the path, and nothing is returned.
//!
//! Where the bytes go (3.2): a file of 4 MiB or more is an object of its own,
//! `<folder>l/<sha256 of the file>`. Smaller files are packed in the order of their paths
//! (bytewise), end to end, each distinct content once; a pack ends after a file whose path's
//! SHA-256, its first 8 bytes read as a big-endian number, is below 2^64 × size / 8 MiB, and
//! before a file that would take it over 32 MiB. A pack is the object `<folder>l/<sha256 of the
//! pack>`. A file whose bytes are already in a pack of the tree (a copy, a hard link) points at
//! them, adds nothing to the open pack and does not end it. These numbers decide the keys, so the
//! id; they are constants, not settings.
//!
//! Each file is read with no more than [`READ_BYTES`] of it in memory at a time. A small file
//! whose bytes are not yet in a pack is read twice: once for its SHA-256, which says whether it is
//! a copy, then into its pack, checked against that SHA-256.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest as _, Sha256};
use tierstore_list::{CellHasher, PackCells, PackInfo, WriteError, sidecar_from_v2};

use crate::content_addressed::ContentAddressed;
use crate::tree_list::{
    ListEntry, ListKind, MAX_NAME_BYTES, MAX_PATH_BYTES, MAX_TARGET_BYTES, MAX_TREE_LIST_BYTES,
    TreeList, TreeListError,
};
use crate::tree_manifest::{BlobSource, TreeDigest};
use crate::tree_record::Mode;

/// A file of at least this many bytes is an object of its own; a smaller one is packed.
const WHOLE_FILE_BYTES: u64 = 4 << 20;

/// The mean size of a pack: a file of size `s` ends its pack with the chance `s` / 8 MiB.
const PACK_MEAN_BYTES: u64 = 8 << 20;

/// The largest pack.
const PACK_MAX_BYTES: u64 = 32 << 20;

/// The most bytes of a file held at once while it is read.
const READ_BYTES: usize = 1 << 20;

/// The tree of a folder: what [`tree_from_folder`] gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderTree {
    /// The tree's version 2 list (`TSTREE`), stored at `<folder>l/<id>`.
    pub list: Vec<u8>,
    /// The tree's id: the SHA-256 of [`list`](Self::list).
    pub id: TreeDigest,
    /// The tree's manifest, its L2 list (`TSL2TREE`): the list and the SHA-256 of every 1 MiB of
    /// every object, stored at `<folder>l2/<id>`.
    pub manifest: Vec<u8>,
    /// The objects the list names, each once, in the order of the first file of each by path.
    pub objects: Vec<PlannedObject>,
}

/// One object of a tree: a pack or a whole file, and the files whose bytes it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedObject {
    /// Its key, `<folder>l/<sha256>`.
    pub key: String,
    /// The SHA-256 of its bytes.
    pub sha256: TreeDigest,
    /// Its size in bytes, above 0.
    pub size: u64,
    /// Whether it is a pack or a whole file.
    pub kind: ObjectKind,
    /// The files whose bytes it is, end to end from offset 0: one for a whole file.
    pub files: Vec<PlannedFile>,
}

/// What an object of a tree is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    /// The bytes of one file of 4 MiB or more.
    Whole,
    /// The bytes of one or more files under 4 MiB, end to end.
    Pack,
}

/// A file whose bytes are part of an object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedFile {
    /// Its path in the tree: `/`-separated names from the folder.
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// The SHA-256 of its bytes when it was read.
    pub sha256: TreeDigest,
}

/// Why a folder was not made a tree. Each names the path on disk it is about, but
/// [`TooLarge`](Self::TooLarge), [`List`](Self::List) and [`Manifest`](Self::Manifest), which are
/// about the whole tree.
#[derive(Debug, thiserror::Error)]
pub enum FolderTreeError {
    /// An entry that cannot be read: its metadata, a folder's entries, a file's bytes or a link's
    /// target.
    #[error("{}: cannot read: {source}", .path.display())]
    Read {
        /// The entry.
        path: PathBuf,
        /// The error of the read.
        source: io::Error,
    },
    /// The folder given is not a folder.
    #[error("{}: not a folder", .path.display())]
    NotAFolder {
        /// The path given.
        path: PathBuf,
    },
    /// An entry that is not a folder, a file or a symbolic link.
    #[error("{}: {kind}, which a tree cannot hold", .path.display())]
    Special {
        /// The entry.
        path: PathBuf,
        /// What it is: `a FIFO`, `a socket` or `a device`.
        kind: &'static str,
    },
    /// A name or a link's target that is not UTF-8.
    #[error("{}: the {what} is not UTF-8", .path.display())]
    NotUtf8 {
        /// The entry.
        path: PathBuf,
        /// `name` or `link target`.
        what: &'static str,
    },
    /// A name, a path in the tree or a link's target over its bound.
    #[error("{}: the {what} is {len} bytes, over {max}", .path.display())]
    TooLong {
        /// The entry.
        path: PathBuf,
        /// `name`, `path` or `link target`.
        what: &'static str,
        /// Its length in bytes.
        len: usize,
        /// The bound.
        max: usize,
    },
    /// A file whose bytes were not the same on two reads, or not as many as its size said.
    #[error("{}: changed while it was being read", .path.display())]
    Changed {
        /// The file.
        path: PathBuf,
    },
    /// A list or a manifest over 256 MiB, which no reader takes.
    #[error("the tree's {what} would be {size} bytes, over {max}")]
    TooLarge {
        /// `list` or `manifest`.
        what: &'static str,
        /// Its size in bytes.
        size: usize,
        /// The bound.
        max: usize,
    },
    /// The list's writer refused the entries.
    #[error("the tree's list: {0}")]
    List(TreeListError),
    /// The manifest's writer refused the list.
    #[error("the tree's manifest: {0}")]
    Manifest(WriteError),
}

/// The tree of the folder `root`, whose objects are named under `folder`: its version 2 list, its
/// id, its manifest and the objects that hold its files' bytes. `root` itself is followed if it
/// is a link; nothing below it is.
///
/// The same folder gives the same bytes on every machine and at every path: entries are named by
/// their paths from `root`, modes are 0755 or 0644, and nothing else of the disk (owners, times,
/// the order of a folder's entries) is recorded.
///
/// # Errors
/// The first entry, in the order of the walk, that a tree cannot hold or that cannot be read
/// ([`FolderTreeError`]), naming it; and a tree whose list or manifest would be over 256 MiB.
pub fn tree_from_folder(
    root: &Path,
    folder: &ContentAddressed,
) -> Result<FolderTree, FolderTreeError> {
    tree_within(root, folder, MAX_TREE_LIST_BYTES)
}

/// [`tree_from_folder`] with the bound `max` on the list and the manifest.
pub(crate) fn tree_within(
    root: &Path,
    folder: &ContentAddressed,
    max: usize,
) -> Result<FolderTree, FolderTreeError> {
    let walked = walk(root)?;
    let mut packer = Packer::new(folder);
    let mut placed = Vec::with_capacity(walked.files.len());
    for file in &walked.files {
        placed.push(packer.add(file)?);
    }
    let packed = packer.finish();
    let mut entries = Vec::with_capacity(walked.dirs.len() + placed.len() + walked.links.len());
    entries.extend(walked.dirs.into_iter().map(|path| ListEntry {
        path,
        kind: ListKind::Dir { mode: Mode::DIR },
    }));
    for (file, place) in walked.files.into_iter().zip(placed) {
        let (source, sha256) = match place {
            Place::Empty => (None, None),
            Place::At { at, sha256 } => (Some(packed.source(at)), Some(sha256)),
        };
        entries.push(ListEntry {
            path: file.path,
            kind: ListKind::File {
                mode: file.mode,
                size: file.size,
                source,
                sha256,
            },
        });
    }
    entries.extend(walked.links.into_iter().map(|(path, target)| ListEntry {
        path,
        kind: ListKind::Symlink { target },
    }));
    let list = TreeList { entries }
        .encode_v2()
        .map_err(FolderTreeError::List)?;
    within("list", list.len(), max)?;
    let id = TreeDigest::of(&list);
    let manifest = sidecar_from_v2(&list, |key| {
        packed.cells.get(key).map(|cells| PackInfo {
            cells: cells.clone(),
            upload_part_size: 0,
            shared: false,
        })
    })
    .map_err(FolderTreeError::Manifest)?;
    within("manifest", manifest.len(), max)?;
    Ok(FolderTree {
        list,
        id,
        manifest,
        objects: packed.objects,
    })
}

/// Refuses a `what` of `size` bytes over `max`.
fn within(what: &'static str, size: usize, max: usize) -> Result<(), FolderTreeError> {
    if size > max {
        return Err(FolderTreeError::TooLarge { what, size, max });
    }
    Ok(())
}

/// A file found by the walk.
#[derive(Debug)]
struct FoundFile {
    /// Its path in the tree.
    path: String,
    /// Its path on disk.
    disk: PathBuf,
    /// 0755 or 0644.
    mode: Mode,
    /// Its size when its metadata was read.
    size: u64,
}

/// What the walk found below the root.
#[derive(Debug, Default)]
struct Walked {
    /// The folders' paths in the tree.
    dirs: Vec<String>,
    /// The files, sorted by path, bytewise.
    files: Vec<FoundFile>,
    /// The links' paths in the tree and their targets.
    links: Vec<(String, String)>,
}

/// The error of a read of `path`.
fn cannot_read(path: &Path) -> impl FnOnce(io::Error) -> FolderTreeError + '_ {
    move |source| FolderTreeError::Read {
        path: path.to_owned(),
        source,
    }
}

/// Walks the folder `root` without following a link below it. Each folder's entries are taken in
/// the order of their names, so the first entry refused is the same on every run.
fn walk(root: &Path) -> Result<Walked, FolderTreeError> {
    if !fs::metadata(root).map_err(cannot_read(root))?.is_dir() {
        return Err(FolderTreeError::NotAFolder {
            path: root.to_owned(),
        });
    }
    let mut walked = Walked::default();
    let mut pending = vec![(String::new(), root.to_owned())];
    while let Some((dir, disk_dir)) = pending.pop() {
        let mut names = Vec::new();
        for entry in fs::read_dir(&disk_dir).map_err(cannot_read(&disk_dir))? {
            names.push(entry.map_err(cannot_read(&disk_dir))?.file_name());
        }
        names.sort_unstable();
        for name in names {
            let disk = disk_dir.join(&name);
            let name = name_of(&disk, &name)?;
            let path = if dir.is_empty() {
                name.to_owned()
            } else {
                format!("{dir}/{name}")
            };
            bounded(&disk, "path", path.len(), MAX_PATH_BYTES)?;
            let meta = fs::symlink_metadata(&disk).map_err(cannot_read(&disk))?;
            let kind = meta.file_type();
            if kind.is_dir() {
                walked.dirs.push(path.clone());
                pending.push((path, disk));
            } else if kind.is_file() {
                walked.files.push(FoundFile {
                    path,
                    mode: mode_of(meta.permissions().mode()),
                    size: meta.len(),
                    disk,
                });
            } else if kind.is_symlink() {
                let target = fs::read_link(&disk).map_err(cannot_read(&disk))?;
                let target = target_of(&disk, target.into_os_string())?;
                walked.links.push((path, target));
            } else {
                return Err(FolderTreeError::Special {
                    path: disk,
                    kind: special(&kind),
                });
            }
        }
    }
    walked.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(walked)
}

/// The name `name` of the entry at `disk`: UTF-8 and at most 255 bytes.
fn name_of<'a>(disk: &Path, name: &'a OsStr) -> Result<&'a str, FolderTreeError> {
    let name = name.to_str().ok_or_else(|| FolderTreeError::NotUtf8 {
        path: disk.to_owned(),
        what: "name",
    })?;
    bounded(disk, "name", name.len(), MAX_NAME_BYTES)?;
    Ok(name)
}

/// The target `target` of the link at `disk`: UTF-8 and at most 4096 bytes.
fn target_of(disk: &Path, target: OsString) -> Result<String, FolderTreeError> {
    let target = target.into_string().map_err(|_| FolderTreeError::NotUtf8 {
        path: disk.to_owned(),
        what: "link target",
    })?;
    bounded(disk, "link target", target.len(), MAX_TARGET_BYTES)?;
    Ok(target)
}

/// Refuses the `what` of the entry at `disk`, `len` bytes long, over `max`.
fn bounded(disk: &Path, what: &'static str, len: usize, max: usize) -> Result<(), FolderTreeError> {
    if len > max {
        return Err(FolderTreeError::TooLong {
            path: disk.to_owned(),
            what,
            len,
            max,
        });
    }
    Ok(())
}

/// The mode of a file whose permission bits are `bits`: 0755 if its owner may run it, else 0644.
fn mode_of(bits: u32) -> Mode {
    if bits & 0o100 == 0 {
        Mode::FILE
    } else {
        // 0755, the mode of a directory, is the mode of a file its owner may run.
        Mode::DIR
    }
}

/// What an entry that is not a folder, a file or a link is, in words.
fn special(kind: &fs::FileType) -> &'static str {
    if kind.is_fifo() {
        "a FIFO"
    } else if kind.is_socket() {
        "a socket"
    } else {
        "a device"
    }
}

/// Reads the file at `disk`, which must be `size` bytes, handing `sink` its bytes in order, at
/// most `buffer`'s length at a time. A file that ends before or goes on after `size` bytes has
/// changed since its size was read.
fn read_file(
    disk: &Path,
    size: u64,
    buffer: &mut [u8],
    mut sink: impl FnMut(&[u8]),
) -> Result<(), FolderTreeError> {
    let mut file = File::open(disk).map_err(cannot_read(disk))?;
    let mut read = 0u64;
    loop {
        let got = file.read(buffer).map_err(cannot_read(disk))?;
        if got == 0 {
            break;
        }
        read += got as u64;
        if read > size {
            break;
        }
        sink(&buffer[..got]);
    }
    if read != size {
        return Err(FolderTreeError::Changed {
            path: disk.to_owned(),
        });
    }
    Ok(())
}

/// The SHA-256 a hasher has taken.
fn digest_of(hasher: Sha256) -> TreeDigest {
    TreeDigest::from_bytes(hasher.finalize().into())
}

/// Whether a file at `path` of `size` bytes ends its pack: whether the first 8 bytes of the
/// SHA-256 of its path, read as a big-endian number, are below 2^64 × `size` / 8 MiB.
fn ends_pack(path: &str, size: u64) -> bool {
    let digest = Sha256::digest(path.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    let threshold = (u128::from(size) << 64) / u128::from(PACK_MEAN_BYTES);
    u128::from(u64::from_be_bytes(first)) < threshold
}

/// The path of the first file of `object`, which has at least one.
fn first_path(object: &PlannedObject) -> &str {
    object.files.first().map_or("", |file| file.path.as_str())
}

/// Where a file's bytes are.
#[derive(Debug)]
enum Place {
    /// A file of size 0: nowhere.
    Empty,
    /// At `at`, and their SHA-256.
    At { at: At, sha256: TreeDigest },
}

/// An object and an offset in it.
#[derive(Clone, Debug)]
enum At {
    /// A whole file's object, at offset 0.
    Whole(Arc<str>),
    /// Pack number `pack`, whose key is known when it ends, at `offset`.
    Pack { pack: usize, offset: u64 },
}

/// The pack being filled.
struct OpenPack {
    sha256: Sha256,
    cells: CellHasher,
    files: Vec<PlannedFile>,
}

/// Puts the files, in the order of their paths, into whole objects and packs.
struct Packer<'a> {
    folder: &'a ContentAddressed,
    buffer: Vec<u8>,
    /// The pack being filled, if one is.
    open: Option<OpenPack>,
    /// The keys of the packs that have ended, by number.
    pack_keys: Vec<Arc<str>>,
    /// Where the bytes of each content already packed are.
    packed: HashMap<TreeDigest, At>,
    /// The objects, whole files and ended packs, a key perhaps more than once.
    objects: Vec<PlannedObject>,
    /// The cells of each object, by key.
    cells: BTreeMap<String, PackCells>,
}

/// What the packer made: the objects, each once, their cells, and the packs' keys.
struct Packed {
    objects: Vec<PlannedObject>,
    cells: BTreeMap<String, PackCells>,
    pack_keys: Vec<Arc<str>>,
}

impl Packed {
    /// The source of the bytes at `at`.
    fn source(&self, at: At) -> BlobSource {
        match at {
            At::Whole(key) => BlobSource { key, offset: 0 },
            At::Pack { pack, offset } => BlobSource {
                key: Arc::clone(&self.pack_keys[pack]),
                offset,
            },
        }
    }
}

impl<'a> Packer<'a> {
    fn new(folder: &'a ContentAddressed) -> Self {
        Self {
            folder,
            buffer: vec![0; READ_BYTES],
            open: None,
            pack_keys: Vec::new(),
            packed: HashMap::new(),
            objects: Vec::new(),
            cells: BTreeMap::new(),
        }
    }

    /// Places `file`, the next in the order of the paths.
    fn add(&mut self, file: &FoundFile) -> Result<Place, FolderTreeError> {
        if file.size == 0 {
            return Ok(Place::Empty);
        }
        if file.size >= WHOLE_FILE_BYTES {
            return self.whole(file);
        }
        let sha256 = self.hash(file)?;
        if let Some(at) = self.packed.get(&sha256) {
            return Ok(Place::At {
                at: at.clone(),
                sha256,
            });
        }
        let at = self.pack(file, sha256)?;
        self.packed.insert(sha256, at.clone());
        Ok(Place::At { at, sha256 })
    }

    /// A file of 4 MiB or more: its own object, hashed and cut into cells in one read.
    fn whole(&mut self, file: &FoundFile) -> Result<Place, FolderTreeError> {
        let mut sha256 = Sha256::new();
        let mut cells = CellHasher::new();
        read_file(&file.disk, file.size, &mut self.buffer, |bytes| {
            sha256.update(bytes);
            cells.update(bytes);
        })?;
        let sha256 = digest_of(sha256);
        let key = self.folder.object_key(&sha256.to_string());
        self.cells.insert(key.clone(), cells.finish());
        self.objects.push(PlannedObject {
            key: key.clone(),
            sha256,
            size: file.size,
            kind: ObjectKind::Whole,
            files: vec![PlannedFile {
                path: file.path.clone(),
                size: file.size,
                sha256,
            }],
        });
        Ok(Place::At {
            at: At::Whole(key.into()),
            sha256,
        })
    }

    /// The SHA-256 of `file`'s bytes.
    fn hash(&mut self, file: &FoundFile) -> Result<TreeDigest, FolderTreeError> {
        let mut sha256 = Sha256::new();
        read_file(&file.disk, file.size, &mut self.buffer, |bytes| {
            sha256.update(bytes);
        })?;
        Ok(digest_of(sha256))
    }

    /// Appends `file`, whose bytes hashed to `sha256` and are in no pack yet, to the open pack
    /// (ending it first if `file` would take it over 32 MiB), and ends the pack after it if its
    /// path says so.
    fn pack(&mut self, file: &FoundFile, sha256: TreeDigest) -> Result<At, FolderTreeError> {
        let full = self
            .open
            .as_ref()
            .is_some_and(|open| open.cells.size() + file.size > PACK_MAX_BYTES);
        if full {
            self.end_pack();
        }
        let open = self.open.get_or_insert_with(|| OpenPack {
            sha256: Sha256::new(),
            cells: CellHasher::new(),
            files: Vec::new(),
        });
        let offset = open.cells.size();
        let mut again = Sha256::new();
        read_file(&file.disk, file.size, &mut self.buffer, |bytes| {
            again.update(bytes);
            open.sha256.update(bytes);
            open.cells.update(bytes);
        })?;
        if digest_of(again) != sha256 {
            return Err(FolderTreeError::Changed {
                path: file.disk.clone(),
            });
        }
        open.files.push(PlannedFile {
            path: file.path.clone(),
            size: file.size,
            sha256,
        });
        let at = At::Pack {
            pack: self.pack_keys.len(),
            offset,
        };
        if ends_pack(&file.path, file.size) {
            self.end_pack();
        }
        Ok(at)
    }

    /// Ends the open pack, if there is one: names it by its SHA-256.
    fn end_pack(&mut self) {
        if let Some(open) = self.open.take() {
            let sha256 = digest_of(open.sha256);
            let key = self.folder.object_key(&sha256.to_string());
            let cells = open.cells.finish();
            let size = cells.size;
            self.cells.insert(key.clone(), cells);
            self.pack_keys.push(Arc::from(key.as_str()));
            self.objects.push(PlannedObject {
                key,
                sha256,
                size,
                kind: ObjectKind::Pack,
                files: open.files,
            });
        }
    }

    /// Ends the last pack, puts the objects in the order of their first files' paths (a whole
    /// file is met while the pack before it is still open) and keeps each once, the first of each
    /// key.
    fn finish(mut self) -> Packed {
        self.end_pack();
        let mut objects = self.objects;
        objects.sort_by(|a, b| first_path(a).cmp(first_path(b)));
        let mut seen = BTreeSet::new();
        objects.retain(|object| seen.insert(object.key.clone()));
        Packed {
            objects,
            cells: self.cells,
            pack_keys: self.pack_keys,
        }
    }
}

/// The packer and its read, for the tests of what the walk cannot provoke.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// [`read_file`] of the file at `disk` said to be `size` bytes.
    pub(crate) fn read(disk: &Path, size: u64) -> Result<Vec<u8>, FolderTreeError> {
        let mut bytes = Vec::new();
        let mut buffer = vec![0; 7];
        read_file(disk, size, &mut buffer, |piece| {
            bytes.extend_from_slice(piece);
        })?;
        Ok(bytes)
    }

    /// Packs the file at `disk` (path `path` in the tree) as if its first read had hashed to
    /// `sha256`.
    pub(crate) fn pack_as(
        disk: &Path,
        path: &str,
        size: u64,
        sha256: TreeDigest,
    ) -> Result<(), FolderTreeError> {
        let folder = ContentAddressed::default();
        let mut packer = Packer::new(&folder);
        let file = FoundFile {
            path: path.to_owned(),
            disk: disk.to_owned(),
            mode: Mode::FILE,
            size,
        };
        packer.pack(&file, sha256).map(|_| ())
    }

    /// [`name_of`] of the entry at `disk`.
    pub(crate) fn name(disk: &Path, name: &OsStr) -> Result<String, FolderTreeError> {
        name_of(disk, name).map(str::to_owned)
    }

    /// [`special`]'s words for the kind of the entry at `disk`, not followed.
    pub(crate) fn kind(disk: &Path) -> Result<&'static str, FolderTreeError> {
        let meta = fs::symlink_metadata(disk).map_err(cannot_read(disk))?;
        Ok(special(&meta.file_type()))
    }

    /// [`target_of`] of the link at `disk`.
    pub(crate) fn target(disk: &Path, target: OsString) -> Result<String, FolderTreeError> {
        target_of(disk, target)
    }
}
