//! The mount table as `tierstore mount` reads it: the mount point of each line, its escapes undone;
//! the steps of a read-only bind; the link that stands for a bind on macOS and on Linux without
//! `CAP_SYS_ADMIN`, which is ordinary file code and is tested on every system; and which Linux
//! process binds.

use std::cell::RefCell;
use std::io::ErrorKind;
use std::path::PathBuf;

use super::{Link, Mounter as _, System, Way, mount_points, read_only_bind, system};
#[cfg(target_os = "linux")]
use super::{admin, mounter_of};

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
    assert_eq!(System.way(), Way::Bind);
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

/// Asserts that the system's mounter on macOS is the link.
#[cfg(not(target_os = "linux"))]
#[test]
fn the_mounter_of_macos_makes_links() {
    assert_eq!(System.way(), Way::Link);
    assert_eq!(system().way(), Way::Link);
}

/// Asserts what the link does: it is made only where nothing is (a path that is a link already, or
/// a directory, is refused and left as it was), to a directory that need not be there (the node's
/// mount may be away); a path is mounted while it is a link, also one that points at nothing; an
/// unmount removes a link and refuses anything else, leaving it; and a path that cannot be looked
/// at is an error, not "not mounted".
#[test]
fn a_link_is_made_only_where_nothing_is_and_only_a_link_is_removed() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "mount-link-system");
    assert_eq!(Link.way(), Way::Link);
    let (at, from) = (dir.path().join("tree"), dir.path().join("absent/tree"));
    assert!(!Link.mounted(&at).unwrap());
    Link.bind(&from, &at).unwrap();
    assert_eq!(std::fs::read_link(&at).unwrap(), from);
    assert!(Link.mounted(&at).unwrap());
    let again = Link.bind(&dir.path().join("other"), &at).unwrap_err();
    assert_eq!(again.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_link(&at).unwrap(), from);
    Link.unmount(&at).unwrap();
    assert!(std::fs::symlink_metadata(&at).is_err());
    assert!(!Link.mounted(&at).unwrap());
    let absent = Link.unmount(&at).unwrap_err();
    assert_eq!(
        (absent.kind(), absent.to_string()),
        (ErrorKind::InvalidInput, "not a link".to_owned())
    );

    let held = dir.path().join("held");
    std::fs::create_dir(&held).unwrap();
    assert!(!Link.mounted(&held).unwrap());
    let refused = Link.bind(&from, &held).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::AlreadyExists);
    assert_eq!(
        Link.unmount(&held).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert!(std::fs::metadata(&held).unwrap().is_dir());

    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let below = file.join("inner");
    assert_eq!(
        Link.mounted(&below).unwrap_err().kind(),
        ErrorKind::NotADirectory
    );
    assert_eq!(
        Link.unmount(&below).unwrap_err().kind(),
        ErrorKind::NotADirectory
    );
}

/// Asserts that on Linux a process binds only with `CAP_SYS_ADMIN` in the effective set of its
/// status (`CapEff:`), whatever else it has, and is given the link otherwise; that a set that
/// cannot be read is taken as a yes (the bind is tried and its refusal said); and that the system's
/// mounter is chosen by this process's own status.
#[cfg(target_os = "linux")]
#[test]
fn on_linux_only_a_process_with_cap_sys_admin_binds() {
    let status = |effective: &str| -> std::io::Result<String> {
        Ok(format!(
            "Name:\ttierstore\nCapInh:\t0000000000000000\nCapPrm:\t000001ffffffffff\nCapEff:\t{effective}\nCapBnd:\t000001ffffffffff\n"
        ))
    };
    // Root's whole set; CAP_SYS_ADMIN alone (bit 21); every bit but it; none.
    assert!(admin(&status("000001ffffffffff")));
    assert!(admin(&status("0000000000200000")));
    assert!(!admin(&status("000001ffffdfffff")));
    assert!(!admin(&status("0000000000000000")));
    // What cannot be read is taken as a yes: no file, no `CapEff:` line, a value that is not hex.
    assert!(admin(&Err(std::io::Error::from(ErrorKind::NotFound))));
    assert!(admin(&Ok("Name:\ttierstore\n".to_owned())));
    assert!(admin(&status("not hex")));
    assert_eq!(mounter_of(&status("0000000000200000")).way(), Way::Bind);
    assert_eq!(mounter_of(&status("0000000000000000")).way(), Way::Link);
    let own = std::fs::read_to_string("/proc/self/status");
    assert_eq!(system().way(), mounter_of(&own).way());
}
