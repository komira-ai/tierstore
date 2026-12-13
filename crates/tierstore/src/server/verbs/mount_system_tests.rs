//! The mount table as `tierstore mount` reads it: the mount point of each line, its escapes undone.

use std::cell::RefCell;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
use super::{Mounter as _, System};
use super::{mount_points, read_only_bind};

/// Asserts that the mount point is the fifth field of each line of a `mountinfo` table, with the
/// kernel's octal escapes of a space, a tab, a new line and a backslash undone, and that a `\` not
/// followed by three octal digits, and a line too short to have a mount point, are kept as they
/// are and skipped.
#[test]
fn the_mount_points_are_the_fifth_fields_with_their_escapes_undone() {
    let table = "\
22 1 0:21 / /proc rw,nosuid shared:5 - proc proc rw
98 29 0:54 /mount-provider/74/70/0 /home/a\\040b/mnt ro,nosuid,nodev shared:9 - fuse.tierstore tierstore ro
99 29 0:54 / /tab\\011new\\012back\\134slash rw - fuse fuse rw
100 29 0:54 / /odd\\04x\\9 rw - fuse fuse rw
short line
";
    assert_eq!(
        mount_points(table),
        [
            PathBuf::from("/proc"),
            PathBuf::from("/home/a b/mnt"),
            PathBuf::from("/tab\tnew\nback\\slash"),
            PathBuf::from("/odd\\04x\\9"),
        ]
    );
    assert_eq!(mount_points(""), Vec::<PathBuf>::new());
}

/// Asserts what the Linux mounter does where it needs no privilege: a scratch directory is not a
/// mount point, an unmount of it is refused, and a bind of a source that is not there is refused.
#[cfg(target_os = "linux")]
#[test]
fn the_linux_mounter_finds_no_mount_at_a_plain_directory_and_refuses_what_it_cannot_do() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "mount-system");
    assert!(!System.mounted(dir.path()).unwrap());
    assert!(System.unmount(dir.path()).is_err());
    assert!(System.bind(&dir.path().join("absent"), dir.path()).is_err());
    assert!(!System.mounted(dir.path()).unwrap());
}

/// Asserts the steps of a read-only bind: a bind refused is the error with nothing more done; a
/// remount refused removes the bind (detaches it) and is the error, also when the detach fails; a
/// remount taken is the read-only bind, never detached.
#[test]
fn a_bind_whose_remount_is_refused_is_removed_before_the_error_is_given() {
    let steps = RefCell::new(Vec::new());
    let step = |name: &'static str, answer: Result<(), &'static str>| {
        let steps = &steps;
        move || {
            steps.borrow_mut().push(name);
            answer
        }
    };
    let bound = read_only_bind(
        step("bind", Err("EPERM")),
        step("remount", Ok(())),
        step("detach", Ok(())),
    );
    assert_eq!((bound, steps.take()), (Err("EPERM"), vec!["bind"]));
    let bound = read_only_bind(
        step("bind", Ok(())),
        step("remount", Err("EINVAL")),
        step("detach", Ok(())),
    );
    assert_eq!(
        (bound, steps.take()),
        (Err("EINVAL"), vec!["bind", "remount", "detach"])
    );
    let bound = read_only_bind(
        step("bind", Ok(())),
        step("remount", Err("EINVAL")),
        step("detach", Err("EBUSY")),
    );
    assert_eq!(
        (bound, steps.take()),
        (Err("EINVAL"), vec!["bind", "remount", "detach"])
    );
    let bound = read_only_bind(
        step("bind", Ok(())),
        step("remount", Ok(())),
        step("detach", Ok(())),
    );
    assert_eq!((bound, steps.take()), (Ok(()), vec!["bind", "remount"]));
}
