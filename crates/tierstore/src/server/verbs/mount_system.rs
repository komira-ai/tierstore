//! What `tierstore mount` asks of the system to show a tree at a path: [`Mounter`], whose
//! system's implementation is [`System`]: a bind mount on Linux, and on macOS, which has no bind
//! mounts, a symbolic link to the tree's directory (`Link`), as jobscheduler's agent makes there.
//! [`Way`] says which, for the verb checks the path by it: a bind needs an empty directory, a link
//! a path where nothing is. The unit tests of the verb use a fake one and the link itself, which is
//! ordinary file code and is tested on Linux too; the bind mount itself is run by the integration
//! target `tests/mount_verb_integration.rs`, which needs root.
//!
//! A bind is read-only, `nosuid` and `nodev`: bound, then remounted with those flags, and removed
//! again if the remount fails, so that no writable bind is left. An unmount detaches the mount
//! (`MNT_DETACH`): it leaves the path at once, and the files a process holds open in it are served
//! until they are closed, as a `Release` leaves them. Whether a path is a mount is read from the
//! process's mount table (`/proc/self/mountinfo`), never by a look at the path, which would ask the
//! node's file system and wait on it if that does not answer.
//!
//! A link is made where nothing is (the system refuses a path that exists, so nothing there is
//! replaced), and is read-only as the node's mount it points into is. Whether a path is a link is
//! read from the path itself (`lstat`), which does not follow the link into the node's file
//! system. An unmount removes a link and nothing else.

use std::io;
use std::path::{Path, PathBuf};

/// How a [`Mounter`] shows a tree at a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    /// A bind mount, at an empty directory.
    Bind,
    /// A symbolic link, made where nothing is.
    #[cfg_attr(
        all(target_os = "linux", not(test)),
        expect(dead_code, reason = "Linux binds; only macOS and the tests link")
    )]
    Link,
}

/// The mounts `tierstore mount` makes at a path.
pub(super) trait Mounter {
    /// How this mounter shows a tree.
    fn way(&self) -> Way;

    /// Shows the directory `from` at `at`: a bind at the directory `at`, read-only, `nosuid` and
    /// `nodev`, or a link made at `at`.
    ///
    /// # Errors
    /// The system's refusal; nothing is left mounted at `at` then.
    fn bind(&self, from: &Path, at: &Path) -> io::Result<()>;

    /// Removes the mount (or the link) at `at`.
    ///
    /// # Errors
    /// The system's refusal.
    fn unmount(&self, at: &Path) -> io::Result<()>;

    /// Whether something is mounted at `at` (for a link, whether `at` is a link).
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
    fn way(&self) -> Way {
        Way::Bind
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

/// The links of macOS, which has no bind mounts.
#[cfg(not(target_os = "linux"))]
pub(super) use Link as System;

/// A symbolic link at the path to the tree's directory, in place of a bind mount.
#[cfg(any(not(target_os = "linux"), test))]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Link;

#[cfg(any(not(target_os = "linux"), test))]
impl Mounter for Link {
    fn way(&self) -> Way {
        Way::Link
    }

    fn bind(&self, from: &Path, at: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(from, at)
    }

    fn unmount(&self, at: &Path) -> io::Result<()> {
        if self.mounted(at)? {
            std::fs::remove_file(at)
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "not a link"))
        }
    }

    fn mounted(&self, at: &Path) -> io::Result<bool> {
        match std::fs::symlink_metadata(at) {
            Ok(meta) => Ok(meta.is_symlink()),
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(why) => Err(why),
        }
    }
}

#[cfg(test)]
#[path = "mount_system_tests.rs"]
mod tests;
