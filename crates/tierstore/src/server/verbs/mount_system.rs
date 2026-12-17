//! What `tierstore mount` asks of the system to show a tree at a path: [`Mounter`], whose
//! system's implementation is [`System`], a bind mount on Linux. A bind needs `CAP_SYS_ADMIN`:
//! a process without it ([`Mounter::can_bind`]) shows the tree by a symbolic link instead,
//! [`Links`], which is ordinary file code. On macOS, which has no bind mounts, [`System`] refuses
//! every bind, so `tierstore mount` releases the tree and says why; a link in place of the bind
//! there is a later step of the design. The unit tests of the verb use a fake one; the bind mount
//! itself is run by the integration target `tests/mount_verb_integration.rs`, which needs root.
//!
//! A bind is read-only, `nosuid` and `nodev`: bound, then remounted with those flags, and removed
//! again if the remount fails, so that no writable bind is left. An unmount detaches the mount
//! (`MNT_DETACH`): it leaves the path at once, and the files a process holds open in it are served
//! until they are closed, as a `Release` leaves them. Whether a path is a mount is read from the
//! process's mount table (`/proc/self/mountinfo`), never by a look at the path, which would ask the
//! node's file system and wait on it if that does not answer.

use std::io;
use std::path::{Path, PathBuf};

/// The mounts `tierstore mount` makes at a path.
pub(super) trait Mounter {
    /// Whether this process may make a bind: on Linux, whether it has `CAP_SYS_ADMIN`. A process
    /// that may not shows a tree by a link ([`Links`]).
    fn can_bind(&self) -> bool;

    /// Shows the directory `from` at the directory `at`, read-only, `nosuid` and `nodev`.
    ///
    /// # Errors
    /// The system's refusal; nothing is left mounted at `at` then.
    fn bind(&self, from: &Path, at: &Path) -> io::Result<()>;

    /// Removes the mount at `at`.
    ///
    /// # Errors
    /// The system's refusal.
    fn unmount(&self, at: &Path) -> io::Result<()>;

    /// Whether something is mounted at `at`.
    ///
    /// # Errors
    /// The mount table cannot be read.
    fn mounted(&self, at: &Path) -> io::Result<bool>;
}

/// The mount points of the mount table `table`, in the format of `/proc/<pid>/mountinfo`: the fifth
/// field of each line, its octal escapes (`\040` for a space, `\011`, `\012`, `\134`) undone.
#[cfg(any(target_os = "linux", test))]
pub(super) fn mount_points(table: &str) -> Vec<PathBuf> {
    table
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(unescaped)
        .collect()
}

/// `field` with each `\` and three octal digits replaced by the byte they name.
#[cfg(any(target_os = "linux", test))]
fn unescaped(field: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escape = bytes.get(at + 1..at + 4).filter(|digits| {
            bytes[at] == b'\\' && digits.iter().all(|digit| (b'0'..=b'7').contains(digit))
        });
        match escape {
            Some(digits) => {
                let value = digits
                    .iter()
                    .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
                out.push(u8::try_from(value).unwrap_or(u8::MAX));
                at += 4;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// A bind made with `bind` and then made read-only with `remount`: a bind whose remount fails is
/// writable, so it does not stay, and is removed with `detach` before the remount's error is given.
#[cfg(any(target_os = "linux", test))]
fn read_only_bind<E>(
    bind: impl FnOnce() -> Result<(), E>,
    remount: impl FnOnce() -> Result<(), E>,
    detach: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    bind()?;
    remount().inspect_err(|_| {
        let _ = detach();
    })
}

/// Whether a process whose effective capabilities are `effective` may bind: it has
/// `CAP_SYS_ADMIN`. Capabilities that cannot be read are taken as a yes, so the bind is tried and
/// its refusal said.
#[cfg(target_os = "linux")]
pub(super) fn admin(effective: rustix::io::Result<rustix::thread::CapabilitySet>) -> bool {
    match effective {
        Ok(set) => set.contains(rustix::thread::CapabilitySet::SYS_ADMIN),
        Err(_) => true,
    }
}

/// The bind mounts of Linux.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct System;

#[cfg(target_os = "linux")]
impl Mounter for System {
    fn can_bind(&self) -> bool {
        admin(rustix::thread::capabilities(None).map(|sets| sets.effective))
    }

    fn bind(&self, from: &Path, at: &Path) -> io::Result<()> {
        use rustix::mount::{MountFlags, UnmountFlags, mount_bind, mount_remount, unmount};
        let flags = MountFlags::BIND | MountFlags::RDONLY | MountFlags::NOSUID | MountFlags::NODEV;
        let bind = || mount_bind(from, at);
        let remount = || mount_remount(at, flags, "");
        let detach = || unmount(at, UnmountFlags::DETACH);
        Ok(read_only_bind(bind, remount, detach)?)
    }

    fn unmount(&self, at: &Path) -> io::Result<()> {
        use rustix::mount::{UnmountFlags, unmount};
        Ok(unmount(at, UnmountFlags::DETACH)?)
    }

    fn mounted(&self, at: &Path) -> io::Result<bool> {
        let table = std::fs::read_to_string("/proc/self/mountinfo")?;
        Ok(mount_points(&table).iter().any(|point| point == at))
    }
}

/// The mounts of a system with no bind mounts: none is made, and none is there.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct System;

#[cfg(not(target_os = "linux"))]
impl Mounter for System {
    fn can_bind(&self) -> bool {
        true
    }

    fn bind(&self, _from: &Path, _at: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this release binds a tree at a path on Linux only",
        ))
    }

    fn unmount(&self, _at: &Path) -> io::Result<()> {
        Ok(())
    }

    fn mounted(&self, _at: &Path) -> io::Result<bool> {
        Ok(false)
    }
}

/// The links a process that may not bind makes in place of a bind: the path is a symbolic link to
/// the tree's directory under the node's file system mount `mount`. A path is shown by such a link
/// when it is a link whose target is under `mount`; any other file at the path is not one, and is
/// never removed.
#[derive(Clone, Debug)]
pub(super) struct Links {
    /// The node's file system mount, `fs.mountpoint`.
    pub mount: PathBuf,
}

impl Mounter for Links {
    fn can_bind(&self) -> bool {
        false
    }

    fn bind(&self, from: &Path, at: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(from, at)
    }

    fn unmount(&self, at: &Path) -> io::Result<()> {
        if std::fs::symlink_metadata(at)?.is_symlink() {
            std::fs::remove_file(at)
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a link, so not one tierstore mount made",
            ))
        }
    }

    fn mounted(&self, at: &Path) -> io::Result<bool> {
        match std::fs::symlink_metadata(at) {
            Ok(meta) if meta.is_symlink() => Ok(std::fs::read_link(at)?.starts_with(&self.mount)),
            Ok(_) => Ok(false),
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(why) => Err(why),
        }
    }
}

#[cfg(test)]
#[path = "mount_system_tests.rs"]
mod tests;
