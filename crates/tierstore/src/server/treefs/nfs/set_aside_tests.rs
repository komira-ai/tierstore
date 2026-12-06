//! The set-aside of a mount point the kernel holds (`Mounter::set_aside`), on scratch
//! directories: no command is run.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{Mounter, System};
use crate::server::treefs::nfs::fixtures::loopback;
use tierstore_testkit::dir::TestDir;

/// The mounter of `path`, run by the user of the test.
fn mounter(path: &Path) -> Mounter {
    Mounter::new(
        Arc::new(System::for_tests()),
        &loopback(),
        path.to_owned(),
        rustix::process::geteuid().as_raw(),
    )
}

/// A scratch directory and the mount point `mnt` in it, of mode 0750, with a file in it.
fn held(name: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::under(std::env::temp_dir(), name);
    let path = dir.path().join("mnt");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("left"), b"what the held directory had").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
    (dir, path)
}

/// Asserts that a mount point set aside is renamed to `<name>.held-1` beside it, the same
/// directory (its inode, and the file it had), and that a new empty directory is made at the mount
/// point with the owner and the mode the held one had; and that a second set-aside takes
/// `<name>.held-2`, the name before it being taken. Catches a set-aside that empties or removes
/// the held directory, one that leaves the mount point missing or with another mode or owner (the
/// owner check of the mount would refuse it), and one that renames over an earlier held directory.
#[test]
fn a_held_mount_point_is_renamed_beside_it_and_made_again_as_it_was() {
    let (dir, path) = held("nfs-set-aside");
    let before = std::fs::metadata(&path).unwrap();
    let mounter = mounter(&path);

    let aside = mounter.set_aside().unwrap();
    assert_eq!(aside, dir.path().join("mnt.held-1"));
    let moved = std::fs::metadata(&aside).unwrap();
    assert_eq!((moved.dev(), moved.ino()), (before.dev(), before.ino()));
    assert_eq!(
        std::fs::read(aside.join("left")).unwrap(),
        b"what the held directory had"
    );
    let made = std::fs::metadata(&path).unwrap();
    assert!(made.is_dir());
    assert_ne!(made.ino(), before.ino());
    assert_eq!(made.mode() & 0o7777, 0o750);
    assert_eq!((made.uid(), made.gid()), (before.uid(), before.gid()));
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);

    assert_eq!(mounter.set_aside().unwrap(), dir.path().join("mnt.held-2"));
    assert!(std::fs::metadata(&path).unwrap().is_dir());
}

/// Asserts that a mount point that cannot be set aside is left as it is and the error says why,
/// in full: one that is a file and not a directory, one that is missing, and `/`, which has no
/// parent to rename it in. Catches a set-aside that renames a file the mount would not take, or
/// one that fails without saying which path.
#[test]
fn a_mount_point_that_cannot_be_set_aside_is_left_and_says_why() {
    let dir = TestDir::under(std::env::temp_dir(), "nfs-set-aside-refused");
    let file = dir.path().join("mnt");
    std::fs::write(&file, b"a file").unwrap();
    assert_eq!(
        mounter(&file).set_aside().unwrap_err().to_string(),
        format!(
            "setting {} aside and making it again: not a directory",
            file.display()
        )
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"a file");
    assert!(std::fs::symlink_metadata(dir.path().join("mnt.held-1")).is_err());

    let missing = dir.path().join("absent");
    let said = mounter(&missing).set_aside().unwrap_err().to_string();
    assert_eq!(
        said,
        format!(
            "setting {} aside and making it again: {}",
            missing.display(),
            std::io::Error::from(rustix::io::Errno::NOENT)
        )
    );

    assert_eq!(
        mounter(Path::new("/")).set_aside().unwrap_err().to_string(),
        "setting / aside and making it again: a path with no parent"
    );
}
