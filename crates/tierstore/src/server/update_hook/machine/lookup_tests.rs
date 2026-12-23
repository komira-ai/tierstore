//! The programs and files a first install looks for, over a scratch root.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::super::ports::{Lookup, PortError, PortKind};
use super::testing::scratch;
use super::{HostLookup, PROGRAM_DIRS};

/// The message of a failure of the host port.
fn message(error: PortError) -> String {
    match error {
        PortError::Failed {
            kind: PortKind::Host,
            message,
        } => message,
        other => panic!("not a host failure: {other:?}"),
    }
}

/// Makes the file `path` (absolute, as on the host) under `root`.
fn place(root: &Path, path: &str) {
    let file = root.join(path.trim_start_matches('/'));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, b"").unwrap();
}

/// Asserts that a program is found in the first of the directories that has it, as the host's
/// path names it (not the root's), that a program in none of them is not found, and that a
/// directory of the program's name is passed over. Catches a look-up that finds a program the
/// host does not have, or names it by the path under the test's root.
#[test]
fn a_program_is_found_in_the_first_directory_that_has_it() {
    let (_guard, root) = scratch("lookup-program");
    let lookup = HostLookup::new(root.clone());
    assert_eq!(lookup.program("mkfs.xfs").unwrap(), None);
    place(&root, "/sbin/mkfs.xfs");
    assert_eq!(
        lookup.program("mkfs.xfs").unwrap(),
        Some(PathBuf::from("/sbin/mkfs.xfs"))
    );
    place(&root, "/usr/sbin/mkfs.xfs");
    assert_eq!(
        lookup.program("mkfs.xfs").unwrap(),
        Some(PathBuf::from("/usr/sbin/mkfs.xfs"))
    );
    fs::create_dir_all(root.join("usr/bin/nft")).unwrap();
    assert_eq!(lookup.program("nft").unwrap(), None);
    assert_eq!(PROGRAM_DIRS, ["/usr/sbin", "/usr/bin", "/sbin", "/bin"]);
}

/// Asserts that a link to a program counts as the program (a merged `/usr` links `/sbin` to
/// `/usr/sbin`), and a link to nothing does not.
#[test]
fn a_link_to_a_program_counts_and_a_dangling_one_does_not() {
    let (_guard, root) = scratch("lookup-link");
    let lookup = HostLookup::new(root.clone());
    place(&root, "/usr/lib/nft-real");
    fs::create_dir_all(root.join("usr/sbin")).unwrap();
    symlink(root.join("usr/lib/nft-real"), root.join("usr/sbin/nft")).unwrap();
    symlink(root.join("usr/lib/gone"), root.join("usr/sbin/losetup")).unwrap();
    assert_eq!(
        lookup.program("nft").unwrap(),
        Some(PathBuf::from("/usr/sbin/nft"))
    );
    assert_eq!(lookup.program("losetup").unwrap(), None);
}

/// Asserts that a directory that cannot be looked in (a file where the directory should be) fails
/// the look-up of a program and of a file, naming the path, instead of reading as nothing there.
/// Catches a first install that goes on past a host it cannot read.
#[test]
fn a_look_up_that_cannot_be_made_fails_naming_the_path() {
    let (_guard, root) = scratch("lookup-fault");
    let lookup = HostLookup::new(root.clone());
    place(&root, "/usr/sbin");
    let why = message(lookup.program("nft").unwrap_err());
    assert!(why.starts_with("/usr/sbin/nft: "), "{why}");
    let why = message(lookup.exists(Path::new("/usr/sbin/nft")).unwrap_err());
    assert!(why.starts_with("/usr/sbin/nft: "), "{why}");
}

/// Asserts that a file, a directory and a link (even one to nothing) exist, and a path with
/// nothing at it does not.
#[test]
fn anything_at_a_path_exists_and_nothing_does_not() {
    let (_guard, root) = scratch("lookup-exists");
    let lookup = HostLookup::new(root.clone());
    let guard = Path::new("/etc/tierstore/guard.nft");
    assert!(!lookup.exists(guard).unwrap());
    place(&root, "/etc/tierstore/guard.nft");
    assert!(lookup.exists(guard).unwrap());
    assert!(lookup.exists(Path::new("/etc/tierstore")).unwrap());
    symlink(root.join("nowhere"), root.join("dangling")).unwrap();
    assert!(lookup.exists(Path::new("/dangling")).unwrap());
}
