//! The connection of a mount in mount tables written by the test, and its count of waiting
//! requests in a control directory of the test's.

use super::*;

const MOUNTINFO_TEXT: &str = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
41 22 0:52 / /m/fs rw,nosuid,nodev,relatime shared:30 - fuse.tierstore-fs tierstore rw,user_id=0,group_id=0
42 22 0:53 / /m/other rw - fuse.other other rw
43 22 0:60 / /m/fs rw - fuse.tierstore-fs tierstore rw,user_id=0,group_id=0
44 22 0:61 / /m/with\\040space rw - fuse.tierstore-fs tierstore rw
45 22 0:62 / /m/tmp rw - tmpfs tmpfs rw
46 22 0:x / /m/odd rw - fuse odd rw
47 22 0:63 - fuse short rw
bad line
";

/// Asserts that the connection of a mount point is the minor number of the topmost FUSE mount
/// there, with the table's escapes undone, and that a point with no FUSE mount, or a line the
/// table does not have the fields of, has none.
#[test]
fn the_connection_is_the_minor_of_the_topmost_fuse_mount() {
    let of = |point: &str| connection_of(MOUNTINFO_TEXT, Path::new(point));
    assert_eq!(of("/m/fs"), Some(60));
    assert_eq!(of("/m/other"), Some(53));
    assert_eq!(of("/m/with space"), Some(61));
    assert_eq!(of("/m/tmp"), None);
    assert_eq!(of("/m/odd"), None);
    assert_eq!(of("/m/none"), None);
    assert_eq!(connection_of("1 2 0:5 /\n", Path::new("/")), None);
    assert_eq!(unescaped("a\\040b\\134c\\9xy\\"), "a b\\c\\9xy\\");
    assert_eq!(unescaped("\\777"), "\\777");
}

/// Asserts that the count of a connection is read from its `waiting` file, and that a missing
/// file or one that is not a count is said with its path.
#[test]
fn the_count_is_read_from_the_connections_waiting_file() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-gauge");
    let connections = dir.path();
    std::fs::create_dir_all(connections.join("60")).unwrap();
    std::fs::write(connections.join("60/waiting"), "3\n").unwrap();
    assert_eq!(waiting_in(connections, 60), Ok(3));
    std::fs::write(connections.join("60/waiting"), "x\n").unwrap();
    let path = connections.join("60/waiting");
    assert_eq!(
        waiting_in(connections, 60),
        Err(format!("{}: \"x\\n\" is not a count", path.display()))
    );
    let missing = connections.join("61/waiting");
    assert_eq!(
        waiting_in(connections, 61),
        Err(format!(
            "{}: No such file or directory (os error 2)",
            missing.display()
        ))
    );
}
