use std::path::{Path, PathBuf};

use tierstore_testkit::dir::TestDir;

use super::{Mount, describe, facts, measure, parse_mountinfo, unescape};
use crate::Error;
use crate::clock::SteppingClock;

const TABLE: &str = "\
36 1 8:1 / / rw - ext4 /dev/sda1 rw
40 36 8:2 /data/deep /data/deep rw - ext4 /dev/sdb1 rw
37 36 8:2 / /data rw - xfs /dev/nvme0n1p1 rw
38 37 0:30 / /data/with\\040space rw - tmpfs tmpfs rw
39 36 0:31 / /mnt/o rw - overlay overlay rw
a line with no separator
41 36 0:32 / - bad
42 36 0:33 / /mnt/short rw - onlytype
";

fn mount(fstype: &str, point: &str, source: &str) -> Mount {
    Mount {
        fstype: fstype.to_owned(),
        point: PathBuf::from(point),
        source: source.to_owned(),
    }
}

/// Asserts that the mount of a directory is the one whose mount point is the longest prefix of
/// it, whatever the order of the table, that the escape of a space is undone, and that lines
/// that are not mounts are passed over.
#[test]
fn the_mount_of_a_directory_is_the_longest_prefix() {
    let find = |dir: &str| parse_mountinfo(TABLE, Path::new(dir));
    assert_eq!(
        find("/data/x/y"),
        Some(mount("xfs", "/data", "/dev/nvme0n1p1"))
    );
    assert_eq!(
        find("/data/deep/y"),
        Some(mount("ext4", "/data/deep", "/dev/sdb1"))
    );
    assert_eq!(
        find("/data/with space/a"),
        Some(mount("tmpfs", "/data/with space", "tmpfs"))
    );
    assert_eq!(find("/home"), Some(mount("ext4", "/", "/dev/sda1")));
    assert_eq!(
        find("/mnt/o/x").map(|m| m.fstype),
        Some("overlay".to_owned())
    );
    assert_eq!(parse_mountinfo("", Path::new("/data")), None);
}

/// Asserts the octal escapes: a space, text without one, a backslash that is not an escape, and
/// one at the very end.
#[test]
fn octal_escapes_are_undone() {
    assert_eq!(unescape("a\\040b"), "a b");
    assert_eq!(unescape("plain"), "plain");
    assert_eq!(unescape("a\\zzzb"), "a\\zzzb");
    assert_eq!(unescape("end\\"), "end\\");
}

/// Asserts the line that says what the file system is, and that it says plainly when the file
/// system is not a disk (tmpfs, overlay), and when no mount is known.
#[test]
fn the_facts_line_says_when_it_is_not_a_disk() {
    assert_eq!(
        describe(Some(&mount("xfs", "/data", "/dev/nvme0n1p1"))),
        "file system: xfs on /dev/nvme0n1p1, mounted at /data"
    );
    assert_eq!(
        describe(Some(&mount("tmpfs", "/tmp", "tmpfs"))),
        "file system: tmpfs on tmpfs, mounted at /tmp; this is tmpfs, so fsync numbers are not a disk's"
    );
    assert!(
        describe(Some(&mount("overlay", "/", "overlay")))
            .ends_with("fsync numbers are not a disk's")
    );
    assert!(describe(None).starts_with("file system: unknown"));
}

/// Asserts that the facts of a real directory and of one that does not exist are each one line.
#[test]
fn facts_of_a_directory_are_one_line() {
    let dir = TestDir::under(std::env::temp_dir(), "readbench-hotput-facts");
    for path in [dir.path().to_path_buf(), dir.path().join("missing")] {
        let line = facts(&path);
        assert!(line.starts_with("file system: "), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }
}

/// Asserts that each of the four primitives is run `runs` times, that each run is timed between
/// two readings of the clock, and that the files are made.
#[test]
fn each_primitive_is_timed_once_per_run() {
    let dir = TestDir::under(std::env::temp_dir(), "readbench-hotput-floor");
    let samples = measure(dir.path(), 16, 3, &SteppingClock::default()).unwrap();
    let names: Vec<&str> = samples.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "create+write+fsync file",
            "hard_link+fsync dir",
            "rename over+fsync dir",
            "fsync dir, nothing dirty"
        ]
    );
    for (name, us) in &samples {
        assert_eq!(us, &vec![10, 10, 10], "{name}");
    }
    let made = std::fs::read_dir(dir.path()).unwrap().count();
    // link-source, rename-target, then create-, link- of each run and no rename-: moved over.
    assert_eq!(made, 2 + 3 + 3);
    assert_eq!(
        std::fs::read(dir.path().join("create-0")).unwrap(),
        [0xAB; 16]
    );
}

/// Asserts that a directory that does not exist is an error naming it, and that a name that is
/// taken is one too.
#[test]
fn a_directory_that_cannot_be_used_is_an_error() {
    let dir = TestDir::under(std::env::temp_dir(), "readbench-hotput-floor-bad");
    let missing = dir.path().join("missing");
    let clock = SteppingClock::default();
    let err = measure(&missing, 1, 1, &clock).unwrap_err();
    assert!(matches!(err, Error::Io { what: "create", .. }), "{err}");
    // A second measure in the same directory finds the names of the first taken.
    measure(dir.path(), 1, 1, &clock).unwrap();
    let again = measure(dir.path(), 1, 1, &clock).unwrap_err();
    assert!(matches!(again, Error::Io { what: "link", .. }), "{again}");
}
