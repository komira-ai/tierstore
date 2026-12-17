//! What `tierstore mount` asks of the system to show a tree at a path: [`Mounter`], whose
//! system's implementation is [`System`], a bind mount on Linux. On macOS, which has no bind
//! mounts, [`System`] refuses every bind, so `tierstore mount` releases the tree and says why; a
//! link in place of the bind is a later step of the design. The unit tests of the verb use a
//! fake one; the bind mount itself is run by the integration target
//! `tests/mount_verb_integration.rs`, which needs root.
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

/// The bind mounts of Linux.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct System;

#[cfg(target_os = "linux")]
impl Mounter for System {
    fn bind(&self, from: &Path, at: &Path) -> io::Result<()> {
        use rustix::mount::{MountFlags, UnmountFlags, mount_bind, mount_remount, unmount};
        let flags = MountFlags::BIND | MountFlags::RDONLY | MountFlags::NOSUID | MountFlags::NODEV;
        let bind = || mount_bind(from.join("dir"), at);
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

#[cfg(test)]
#[path = "mount_system_tests.rs"]
mod tests;
