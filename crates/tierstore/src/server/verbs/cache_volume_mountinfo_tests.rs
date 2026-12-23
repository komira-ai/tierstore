//! How `tierstore cache-volume` reads the host's list of mounts (`/proc/self/mountinfo`).

use super::{mounts_in, unescaped};

/// Asserts how a mount list is read: the mount point is the fifth field with its octal escapes
/// undone, the file system is the field after the `-` past the optional fields (of any number),
/// and a line of another form is passed over; an escape that is not three octal digits of a byte
/// is kept as it is.
#[test]
fn a_mount_list_is_read_as_the_kernel_writes_it() {
    let text = "21 0 8:1 / / rw shared:1 - ext4 /dev/sda1 rw\n\
                40 21 7:0 / /var/lib/a\\040b rw,noatime shared:2 master:1 - xfs /dev/loop0 rw\n\
                41 21 0:5 / /x rw - tmpfs tmpfs rw\n\
                short line\n\
                42 21 0:6 / /no-dash rw shared:3\n";
    let mounts = mounts_in(text);
    let listed: Vec<(String, &str)> = mounts
        .iter()
        .map(|m| (m.point.display().to_string(), m.fstype.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            ("/".to_owned(), "ext4"),
            ("/var/lib/a b".to_owned(), "xfs"),
            ("/x".to_owned(), "tmpfs"),
        ]
    );
    assert_eq!(unescaped("a\\011b\\134c\\012"), "a\tb\\c\n");
    assert_eq!(unescaped("a\\777b\\08x\\04"), "a\\777b\\08x\\04");
    // Three octal digits after anything but a backslash are kept as they are.
    assert_eq!(unescaped("a011"), "a011");
}
