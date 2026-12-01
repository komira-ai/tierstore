//! The lock of the mount: an exclusive `flock(2)` on `<fs.runtime_dir>/mount.lock` that the process
//! serving the mount at `fs.mountpoint` holds, so that a start finds a mount there that another
//! process serves before it aborts, detaches or adopts anything.
//!
//! A start that finds no instance to hand the mount over (nothing answers on
//! `server.handoff_socket`) and no descriptor in the service manager's store makes the mount
//! afresh, and aborts and detaches the mount of this file system it finds at the mount point,
//! since no process serves that one. Two instances started at once (both units of the update hook
//! started together, as a host updater's force does while both have their markers) both found
//! nothing to hand over, since neither had bound its hand-over socket yet, and the second aborted
//! the mount the first had made and served: the first served on an aborted connection, and every
//! lookup through the mount point answered `ENOTCONN`. The lock decides it: a start takes it before
//! it discards, adopts or makes a mount, and one that finds it held waits, asking the instance
//! that holds it for the hand-over again, until that instance answers or ends
//! (`cache_cli_mount.rs`).
//!
//! The lock belongs to the open file description (`server/lock.rs`). It is never unlocked: every
//! holder drops its descriptor only, and the kernel frees the lock when the last descriptor of the
//! description is closed, at the end of the last process that had one. In the one hand-over the
//! instance that holds the mount offers a descriptor of its lock with the mount (the
//! `mount-lock <path>` line, `server/handoff/mount.rs`), which the taker holds from before `ack`,
//! and the instance drops its own when it gives the mount up at `ready`: the lock is held
//! throughout. A process that ends frees it with its descriptors.
//!
//! An earlier release takes no lock: a start of one beside a start of this one is not decided
//! by it, and a taker of one closes the descriptor it is offered (the line is one it does not
//! know). A process of this release that took the mount from one takes the lock once that
//! instance has said `bye`.

use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::server::lock::{self, LockFile, Received};

use super::config::FsSettings;
use super::start::{StartError, create_runtime_dir, io};

/// The name of the lock file in `fs.runtime_dir`.
pub(super) const FILE: &str = "mount.lock";

/// The lock of the mount, held: dropping it closes its descriptor, and never unlocks.
#[derive(Debug)]
pub(in crate::server) struct MountLock(LockFile);

/// The path of the lock of the mount whose runtime directory is `runtime_dir`.
pub(in crate::server) fn path_in(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(FILE)
}

impl MountLock {
    /// Takes the lock of the mount of `settings` without waiting, making the runtime directory
    /// first: `None` while another process holds it.
    ///
    /// # Errors
    /// [`StartError::Io`]: the directory or the file cannot be made or opened.
    pub(in crate::server) fn try_take(settings: &FsSettings) -> Result<Option<Self>, StartError> {
        create_runtime_dir(settings)?;
        let path = path_in(&settings.runtime_dir);
        let taken =
            lock::try_take(&path).map_err(io(format!("the mount lock {}", path.display())))?;
        Ok(taken.map(|mut file| {
            file.disarm();
            Self(file)
        }))
    }

    /// The descriptor `fd` of the lock at `path`, which a running instance offered with its mount:
    /// held from here, with that instance holding it too until it gives the mount up.
    ///
    /// # Errors
    /// `InvalidData` when the descriptor is not the regular file at `path`.
    pub(in crate::server) fn received(fd: OwnedFd, path: &Path) -> io::Result<Self> {
        let mut file = Received::of(fd, path)?.into_writer();
        file.disarm();
        Ok(Self(file))
    }

    /// A descriptor of the same lock, for the offer of the mount.
    ///
    /// # Errors
    /// What the system said about the copy.
    pub(in crate::server) fn share(&self) -> io::Result<OwnedFd> {
        self.0.share()
    }

    /// The path of the lock file.
    pub(in crate::server) fn path(&self) -> &Path {
        self.0.path()
    }
}

/// The lock of a process that serves the mount, while it holds it: shared by the start, the
/// offer of the one hand-over (which sends a copy of it) and the give-up (which drops it).
#[derive(Clone, Debug, Default)]
pub(in crate::server) struct Held(Arc<Mutex<Option<MountLock>>>);

impl Held {
    /// `lock`, held.
    pub(in crate::server) fn of(lock: Option<MountLock>) -> Self {
        Self(Arc::new(Mutex::new(lock)))
    }

    /// Whether the lock is held.
    pub(in crate::server) fn holds(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// A copy of the lock's descriptor and its path, while it is held.
    ///
    /// # Errors
    /// What the system said about the copy.
    pub(in crate::server) fn share(&self) -> io::Result<Option<(PathBuf, OwnedFd)>> {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.as_ref()
            .map(|lock| Ok((lock.path().to_owned(), lock.share()?)))
            .transpose()
    }

    /// Holds `lock`, where none is held.
    pub(in crate::server) fn hold(&self, lock: MountLock) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if held.is_none() {
            *held = Some(lock);
        }
    }

    /// Drops this process's descriptor of the lock: what an instance does when it gives its mount
    /// up to a successor, which holds the lock by its own descriptor.
    pub(in crate::server) fn drop_own(&self) {
        drop(self.0.lock().unwrap_or_else(PoisonError::into_inner).take());
    }
}

#[cfg(test)]
#[path = "mount_lock_tests.rs"]
mod tests;
