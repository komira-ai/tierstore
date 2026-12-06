//! The lane files of an outbox directory, and the calls on them whose order the lanes decide
//! (6.1): written in place, synced with `fdatasync`, made and named ahead of need.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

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
}
