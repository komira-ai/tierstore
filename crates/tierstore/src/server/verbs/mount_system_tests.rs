//! The mount table as `tierstore mount` reads it: the mount point of each line, its escapes undone;
//! the steps of a read-only bind; the links of a process that may not bind, and which process may.

use std::cell::RefCell;
use std::path::PathBuf;

use super::{Links, Mounter as _, mount_points, read_only_bind};
#[cfg(target_os = "linux")]
use super::{System, admin};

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

/// Asserts what a link in place of a bind is: one is made where nothing is and not over a file
/// that is there; a path is a tree's link only when it is a link to a directory under the node's
/// mount (not a link elsewhere, a directory, or nothing); a link is removed, and anything else is
/// refused and left; a path below a file cannot be looked at; and links never bind.
#[test]
fn a_link_is_made_where_nothing_is_and_only_a_link_under_the_mount_is_a_trees() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "mount-links");
    let links = Links {
        mount: dir.path().join("fs"),
    };
    assert!(!links.can_bind());
    let at = dir.path().join("at");
    assert!(!links.mounted(&at).unwrap());
    links.bind(&links.mount.join("tree"), &at).unwrap();
    assert_eq!(std::fs::read_link(&at).unwrap(), links.mount.join("tree"));
    assert!(links.mounted(&at).unwrap());
    let again = links.bind(&links.mount.join("other"), &at).unwrap_err();
    assert_eq!(again.raw_os_error(), Some(17), "EEXIST: {again}");
    links.unmount(&at).unwrap();
    assert!(std::fs::symlink_metadata(&at).is_err());

    std::os::unix::fs::symlink(dir.path(), &at).unwrap();
    assert!(!links.mounted(&at).unwrap(), "a link elsewhere");
    assert!(!links.mounted(dir.path()).unwrap(), "a directory");
    let refused = links.unmount(dir.path()).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.to_string()),
        (
            std::io::ErrorKind::InvalidInput,
            "not a link, so not one tierstore mount made".to_owned()
        )
    );
    assert!(dir.path().is_dir());
    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let below = links.mounted(&file.join("inner")).unwrap_err();
    assert_eq!(below.raw_os_error(), Some(20), "ENOTDIR: {below}");
    assert!(links.unmount(&file.join("inner")).is_err());
}

/// Asserts that a process binds only with `CAP_SYS_ADMIN` in its effective set, whatever else it
/// has; that capabilities that cannot be read are taken as a yes (the bind is tried and its refusal
/// said); and that the system's mounter answers by this process's own capabilities.
#[cfg(target_os = "linux")]
#[test]
fn only_a_process_with_cap_sys_admin_binds() {
    use rustix::thread::CapabilitySet;
    assert!(admin(Ok(CapabilitySet::SYS_ADMIN | CapabilitySet::CHOWN)));
    assert!(!admin(Ok(
        CapabilitySet::CHOWN | CapabilitySet::DAC_OVERRIDE
    )));
    assert!(!admin(Ok(CapabilitySet::empty())));
    assert!(admin(Err(rustix::io::Errno::PERM)));
    let own = rustix::thread::capabilities(None).map(|sets| sets.effective);
    assert_eq!(System.can_bind(), admin(own));
}
