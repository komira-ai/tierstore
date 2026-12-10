//! The calls the local cache makes on the file system that a test must be able to replace: the
//! free space (so that a test sets how full the disk is), the create-only link, the link count
//! and the time of a file, the making of a stage file, the write of a chunk of a put to its stage
//! file, and the sync of the data file of an entry by extents before its range is recorded.
//! Everything else the cache does with `std::fs` on a directory of its own.

use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, statvfs, utimensat};

/// The space the disk of the tests (`testing::FakeDisk`) reports where the test set none: a file
/// system of 1 TiB, all of it free, whatever the machine has. A runner under the cache's
/// `free_floor` (10 percent free) would otherwise have every fill of a test skipped.
#[cfg(test)]
pub(in crate::server) const ROOMY: Space = Space {
    total: 1 << 40,
    free: 1 << 40,
};

/// The size of a file system and what is left of it for a process that is not root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    /// The bytes the file system holds.
    pub total: u64,
    /// The bytes a process that is not root may still write.
    pub free: u64,
}

/// The file system under the cache.
pub trait Disk: Send + Sync {
    /// The size and the free space of the file system that holds `path` (`statvfs`).
    ///
    /// # Errors
    /// What the system said.
    fn space(&self, path: &Path) -> io::Result<Space>;

    /// Gives the file `from` a second name `to`, only if `to` does not exist (`link`): an
    /// existing `to` is [`io::ErrorKind::AlreadyExists`] and is left as it was.
    ///
    /// # Errors
    /// What the system said.
    fn link(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// The number of names the file has (`st_nlink`).
    ///
    /// # Errors
    /// What the system said, such as that there is no such file.
    fn links(&self, path: &Path) -> io::Result<u64>;

    /// Sets the time of last access and of last change of the file to `millis` since the Unix
    /// epoch (`utimensat`).
    ///
    /// # Errors
    /// What the system said.
    fn touch(&self, path: &Path, millis: u64) -> io::Result<()>;

    /// Makes the stage file `path`, which must not exist yet, read-only for everyone (mode 0444
    /// whatever the umask: the descriptor that made it can still write), for a fill, the copy of a
    /// read or a put to be written to. The default makes it; it is a call of the disk so that a
    /// test can make it wait or fail.
    fn create_stage<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<tokio::fs::File>> {
        async move {
            let file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o444)
                .open(path)
                .await?;
            // The mode given to `open` is cut by the umask: set it, so that it is 0444 for any.
            file.set_permissions(std::fs::Permissions::from_mode(0o444))
                .await?;
            Ok(file)
        }
        .boxed()
    }

    /// Appends `bytes` to the stage file `file`, which the copy of a put is written to. The
    /// default writes it; it is a call of the disk so that a test can make a write wait or fail.
    fn write_stage<'a>(
        &'a self,
        file: &'a mut tokio::fs::File,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, io::Result<()>> {
        async move { tokio::io::AsyncWriteExt::write_all(file, bytes).await }.boxed()
    }

    /// Ends the writing of the stage file `file`: what the cache wrote is handed to the operating
    /// system, so that every reader sees it. The default does no more: the cache is a copy and a
    /// fill does not ask the drive to make its bytes durable (no `fsync`, which on macOS is a full
    /// flush of the drive, about 10 ms a blob). It is a call of the disk so that a test counts the
    /// ends of fills.
    fn finish_stage<'a>(&'a self, file: &'a mut tokio::fs::File) -> BoxFuture<'a, io::Result<()>> {
        async move { tokio::io::AsyncWriteExt::flush(file).await }.boxed()
    }

    /// Makes what was written to the data file `file` of an entry by extents durable
    /// (`fdatasync`), before its range is recorded as filled: a write the kernel failed to put on
    /// the drive after `pwrite` returned (a writeback error, which only a sync reports) is then a
    /// failed fill, not a range recorded over bytes that are not there. It is a call of the disk
    /// so that a test can make it fail, or lose what was written.
    ///
    /// # Errors
    /// What the system said: the bytes may not be on the drive.
    fn sync_data(&self, file: &std::fs::File) -> io::Result<()> {
        file.sync_data()
    }
}

/// The file system of the machine.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDisk;

impl Disk for SystemDisk {
    fn space(&self, path: &Path) -> io::Result<Space> {
        let stat = statvfs(path)?;
        let unit = stat.f_frsize;
        Ok(Space {
            total: stat.f_blocks.saturating_mul(unit),
            free: stat.f_bavail.saturating_mul(unit),
        })
    }

    fn link(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::hard_link(from, to)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        Ok(std::fs::metadata(path)?.nlink())
    }

    fn touch(&self, path: &Path, millis: u64) -> io::Result<()> {
        let seconds = i64::try_from(millis / 1000).unwrap_or(i64::MAX);
        let stamp = Timespec {
            tv_sec: seconds,
            tv_nsec: i64::try_from((millis % 1000) * 1_000_000).unwrap_or(0),
        };
        let both = Timestamps {
            last_access: stamp,
            last_modification: stamp,
        };
        utimensat(CWD, path, &both, AtFlags::empty())?;
        Ok(())
    }
}

/// The free space of the file system that holds `path` as `disk` says it, for the admission of the
/// read path ([`tierstore_evict::CacheDevice`]): the admission and the passes for room of the local
/// cache on the same file system read one answer, and a test sets it.
pub(in crate::server) struct SpaceOf {
    /// The file system.
    disk: Arc<dyn Disk>,
    /// A path on it.
    path: PathBuf,
}

impl SpaceOf {
    /// The free space of the file system of `disk` that holds `path`.
    pub(in crate::server) fn new(disk: Arc<dyn Disk>, path: &Path) -> Self {
        Self {
            disk,
            path: path.to_owned(),
        }
    }
}

impl tierstore_evict::CacheDevice for SpaceOf {
    fn free_bytes(&self) -> io::Result<u64> {
        self.disk.space(&self.path).map(|space| space.free)
    }
}
