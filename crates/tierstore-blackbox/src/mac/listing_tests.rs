//! The listing of the mounts read at a mount point, as tierstore's watch reads it.

use std::path::Path;

use super::*;

const POINT: &str = "/private/var/tierstore/fs";

fn at_point(listing: &str) -> At {
    at(listing, Path::new(POINT), Path::new(POINT))
}

/// Asserts that the export of tierstore's loopback NFS front, alone at the point among other
/// mounts, is tierstore's mount.
#[test]
fn the_loopback_nfs_export_alone_at_the_point_is_tierstores() {
    let listing = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                   127.0.0.1:/ on /private/var/tierstore/fs (nfs, nodev, nosuid, read-only, mounted by _tierstore)\n\
                   /dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse)\n";
    assert_eq!(at_point(listing), At::Ours);
}

/// Asserts that no line at the point is nothing mounted, and that a line at a path that only
/// begins with the point's is not at the point.
#[test]
fn no_line_at_the_point_is_nothing() {
    assert_eq!(at_point(""), At::Nothing);
    let beside = "127.0.0.1:/ on /private/var/tierstore/fs2 (nfs, nodev)\n";
    assert_eq!(at_point(beside), At::Nothing);
}

/// Asserts that a disk image, an NFS export of another server, a non-NFS file system of the
/// loopback address, and a directory of the loopback export (the check's other file system,
/// `127.0.0.1:/trees`) at the point are each another file system, with their line.
#[test]
fn another_file_system_at_the_point_is_named_by_its_line() {
    for line in [
        "/dev/disk4s1 on /private/var/tierstore/fs (hfs, local, nodev, nosuid, noowners, mounted by root)",
        "127.0.0.1:/trees on /private/var/tierstore/fs (nfs, nodev, nosuid, read-only, mounted by mac-check)",
        "192.0.2.7:/ on /private/var/tierstore/fs (nfs, nodev, nosuid)",
        "127.0.0.1:/ on /private/var/tierstore/fs (smbfs, nodev)",
    ] {
        assert_eq!(at_point(&format!("{line}\n")), At::Other(line.to_owned()));
    }
}

/// Asserts that two file systems at the point, one over the other, are both named, in the
/// listing's order, whichever is tierstore's.
#[test]
fn two_file_systems_at_the_point_are_stacked() {
    let ours = "127.0.0.1:/ on /private/var/tierstore/fs (nfs, nodev, nosuid, read-only)";
    let image = "/dev/disk4s1 on /private/var/tierstore/fs (hfs, local, nodev)";
    assert_eq!(
        at_point(&format!("{ours}\n{image}\n")),
        At::Stacked(vec![ours.to_owned(), image.to_owned()])
    );
}

/// Asserts that a line that names the point as it resolves (mount prints the resolved path)
/// counts, when the point as written is a link.
#[test]
fn the_point_as_it_resolves_counts() {
    let listing = "127.0.0.1:/ on /private/var/tierstore/fs (nfs, nodev)\n";
    assert_eq!(
        at(listing, Path::new("/var/tierstore/fs"), Path::new(POINT)),
        At::Ours
    );
}

/// Asserts the words of each state, which the check's failures quote.
#[test]
fn each_state_says_what_is_mounted() {
    assert_eq!(At::Nothing.to_string(), "nothing is mounted there");
    assert_eq!(At::Ours.to_string(), "tierstore's mount");
    assert_eq!(
        At::Other("x on y (hfs)".to_owned()).to_string(),
        "another file system: x on y (hfs)"
    );
    assert_eq!(
        At::Stacked(vec!["a".to_owned(), "b".to_owned()]).to_string(),
        "2 file systems: a; b"
    );
}
