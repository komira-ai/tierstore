//! The lane files of an outbox directory, and the calls on them whose order the lanes decide
//! (6.1): written in place, synced with `fdatasync`, made and named ahead of need, and removed
//! once every record in them has passed. Beside them are the outbox's floor ([`super::floor`]),
//! replaced whole, and the node's id ([`super::node_id`]), written once.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write as _};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The name of the floor file in the outbox directory, and of the file a new floor is written
/// to before it is renamed over it.
const FLOOR: &str = "floor";
const FLOOR_NEW: &str = "floor.new";

/// The name of the file of the node's id in the outbox directory (`super::node_id`), and of the
/// file it is written to before it is renamed to it.
const NODE: &str = "node";
const NODE_NEW: &str = "node.new";

/// A lane file, `<20 digits>.lane` in the outbox directory. Numbers only grow: a start numbers
/// its new files after the highest it finds, so no file is ever written after a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LaneName(pub(crate) u64);

impl LaneName {
    /// The lane file a directory entry names, or `None` for any other name.
    pub(crate) fn parse(name: &str) -> Option<Self> {
        let digits = name.strip_suffix(".lane")?;
        if digits.len() != 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok().map(Self)
    }
}

impl fmt::Display for LaneName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:020}.lane", self.0)
    }
}

/// The calls on the lane files of one outbox directory. Implementations: [`DirLaneFiles`] (the
/// directory on the local disk) and, in the tests, `tierstore_journal::fake::MemFs`, which keeps
/// the durable and the volatile bytes apart and can crash.
///
/// Every call does blocking I/O on a real file system.
pub(crate) trait LaneFiles: Send + Sync {
    /// The lane files of the directory, in order of name.
    fn list(&self) -> io::Result<Vec<LaneName>>;

    /// Makes `name` an empty file; an error of kind `AlreadyExists` when it exists. The name is
    /// durable only after [`LaneFiles::sync_dir`].
    fn create(&self, name: LaneName) -> io::Result<()>;

    /// The length of `name`.
    fn len(&self, name: LaneName) -> io::Result<u64>;

    /// Up to `len` bytes of `name` from `offset`: fewer only where the file ends.
    fn read_at(&self, name: LaneName, offset: u64, len: usize) -> io::Result<Vec<u8>>;

    /// Writes `bytes` at `offset` of `name` (`pwrite`).
    fn write_at(&self, name: LaneName, offset: u64, bytes: &[u8]) -> io::Result<()>;

    /// Makes the bytes of `name` durable (`fdatasync`; `F_FULLFSYNC` on macOS).
    fn sync_data(&self, name: LaneName) -> io::Result<()>;

    /// Makes the directory's entries durable (`fsync` of the directory).
    fn sync_dir(&self) -> io::Result<()>;

    /// Makes the directory, and the directories above it, where they are not, each made one
    /// durable by a sync of the directory it is in; nothing where they are.
    fn make_dir(&self) -> io::Result<()>;

    /// Removes `name`, whose records have all passed. The removal is durable only after
    /// [`LaneFiles::sync_dir`]; a removal a crash undoes leaves a file whose records the floor
    /// drops at the next replay.
    fn remove(&self, name: LaneName) -> io::Result<()>;

    /// The bytes of the floor file, or `None` when there is none.
    fn read_floor(&self) -> io::Result<Option<Vec<u8>>>;

    /// Replaces the floor file with `bytes`, durably and whole: a crash leaves the old floor or
    /// the new one, never a part of either.
    fn write_floor(&self, bytes: &[u8]) -> io::Result<()>;

    /// The bytes of the file of the node's id, or `None` when there is none.
    fn read_node(&self) -> io::Result<Option<Vec<u8>>>;

    /// Writes the file of the node's id with `bytes`, durably and whole, making the directory if it
    /// is not there: a crash leaves no file or the whole one.
    fn write_node(&self, bytes: &[u8]) -> io::Result<()>;
}

impl<T: LaneFiles + ?Sized> LaneFiles for Arc<T> {
    fn list(&self) -> io::Result<Vec<LaneName>> {
        (**self).list()
    }

    fn create(&self, name: LaneName) -> io::Result<()> {
        (**self).create(name)
    }

    fn len(&self, name: LaneName) -> io::Result<u64> {
        (**self).len(name)
    }

    fn read_at(&self, name: LaneName, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        (**self).read_at(name, offset, len)
    }

    fn write_at(&self, name: LaneName, offset: u64, bytes: &[u8]) -> io::Result<()> {
        (**self).write_at(name, offset, bytes)
    }

    fn sync_data(&self, name: LaneName) -> io::Result<()> {
        (**self).sync_data(name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        (**self).sync_dir()
    }

    fn make_dir(&self) -> io::Result<()> {
        (**self).make_dir()
    }

    fn remove(&self, name: LaneName) -> io::Result<()> {
        (**self).remove(name)
    }

    fn read_floor(&self) -> io::Result<Option<Vec<u8>>> {
        (**self).read_floor()
    }

    fn write_floor(&self, bytes: &[u8]) -> io::Result<()> {
        (**self).write_floor(bytes)
    }

    fn read_node(&self) -> io::Result<Option<Vec<u8>>> {
        (**self).read_node()
    }

    fn write_node(&self, bytes: &[u8]) -> io::Result<()> {
        (**self).write_node(bytes)
    }
}

/// The lane files of a directory of the local file system, each opened for the one call. The
/// directory is made by the outbox's owner.
#[derive(Debug, Clone)]
pub(crate) struct DirLaneFiles {
    dir: PathBuf,
}

impl DirLaneFiles {
    /// The lane files of `dir`.
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, name: LaneName) -> PathBuf {
        self.dir.join(name.to_string())
    }
}

impl LaneFiles for DirLaneFiles {
    fn list(&self) -> io::Result<Vec<LaneName>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            if let Some(name) = entry?.file_name().to_str().and_then(LaneName::parse) {
                names.push(name);
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    fn create(&self, name: LaneName) -> io::Result<()> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path(name))
            .map(drop)
    }

    fn len(&self, name: LaneName) -> io::Result<u64> {
        Ok(fs::metadata(self.path(name))?.len())
    }

    fn read_at(&self, name: LaneName, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut file = File::open(self.path(name))?;
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::with_capacity(len);
        file.take(len as u64).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn write_at(&self, name: LaneName, offset: u64, bytes: &[u8]) -> io::Result<()> {
        OpenOptions::new()
            .write(true)
            .open(self.path(name))?
            .write_all_at(bytes, offset)
    }

    fn sync_data(&self, name: LaneName) -> io::Result<()> {
        File::open(self.path(name))?.sync_data()
    }

    fn sync_dir(&self) -> io::Result<()> {
        File::open(&self.dir)?.sync_all()
    }

    fn make_dir(&self) -> io::Result<()> {
        let made: Vec<&Path> = self
            .dir
            .ancestors()
            .take_while(|dir| !dir.exists())
            .collect();
        fs::create_dir_all(&self.dir)?;
        // The directory is absolute (the configuration's check), so each one made has a parent.
        made.iter().rev().try_for_each(|dir| {
            dir.parent()
                .map_or(Ok(()), |parent| File::open(parent)?.sync_all())
        })
    }

    fn remove(&self, name: LaneName) -> io::Result<()> {
        fs::remove_file(self.path(name))
    }

    fn read_floor(&self) -> io::Result<Option<Vec<u8>>> {
        self.read_whole(FLOOR)
    }

    fn write_floor(&self, bytes: &[u8]) -> io::Result<()> {
        self.replace_whole(FLOOR_NEW, FLOOR, bytes)
    }

    fn read_node(&self) -> io::Result<Option<Vec<u8>>> {
        self.read_whole(NODE)
    }

    fn write_node(&self, bytes: &[u8]) -> io::Result<()> {
        self.make_dir()?;
        self.replace_whole(NODE_NEW, NODE, bytes)
    }
}

impl DirLaneFiles {
    /// The bytes of the file `name` of the directory, or `None` when there is none.
    fn read_whole(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.dir.join(name)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Replaces the file `name` with `bytes`, written to `new` and renamed over it, durably.
    fn replace_whole(&self, new: &str, name: &str, bytes: &[u8]) -> io::Result<()> {
        let new = self.dir.join(new);
        let mut file = File::create(&new)?;
        file.write_all(bytes)?;
        file.sync_data()?;
        fs::rename(&new, self.dir.join(name))?;
        self.sync_dir()
    }
}
