//! The mount point as the listing of the mounts is matched against it (`Mounter::is_mounted`):
//! when the path is resolved, over a fake listing and scratch directories.

use std::sync::Arc;

use super::Mounter;
use super::tests::Lister;
use crate::server::treefs::nfs::config::NfsSettings;
use tierstore_testkit::dir::TestDir;

/// Asserts that a mount point that is not there at the first look (a start makes it only where it
/// mounts) is resolved again once it is: through a parent that is a link, the listing names the
/// resolved path, and a later look of the same mounter finds the mount there. Catches a mounter
/// that keeps the path as written for good when the first look could not resolve it, whose watch
/// would then not see its own mount.
#[test]
fn a_mount_point_made_after_the_first_look_is_resolved_at_the_next() {
    let dir = TestDir::under(std::env::temp_dir(), "nfs-resolved-later");
    let parent = dir.path().join("real");
    std::fs::create_dir(&parent).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&parent, &link).unwrap();
    let listed = std::fs::canonicalize(&parent).unwrap().join("mnt");
    let listing = format!(
        "127.0.0.1:/ on {} (nfs, nodev, read-only)\n",
        listed.display()
    );
    let mounter = Mounter::new(
        Arc::new(Lister(Some(listing))),
        &NfsSettings::default(),
        link.join("mnt"),
        0,
    );
    assert!(
        !mounter.is_mounted().unwrap(),
        "not there: compared as named"
    );
    std::fs::create_dir(&listed).unwrap();
    assert!(
        mounter.is_mounted().unwrap(),
        "made: found by the path it resolves to"
    );
}
