//! The epoch of the boot.

use std::path::Path;

use tierstore_testkit::dir::TestDir;

use super::{epoch, epoch_of};
use crate::server::boot_source::BootSource;
use crate::server::treefs::nfs::error::NfsError;

/// Asserts that the same identity gives the same epoch and another gives another, and that a
/// file's trailing newline is no part of it.
#[test]
fn the_epoch_follows_the_boot_identity_in_the_file() {
    let dir = TestDir::under(std::env::temp_dir(), "nfs-boot-file");
    let file = dir.path().join("boot_id");
    std::fs::write(&file, "aaaa-bbbb\n").unwrap();
    let source = BootSource::of(&file, "false", &[]);
    let first = epoch(&source).unwrap();
    assert_eq!(first, epoch(&BootSource::of(&file, "false", &[])).unwrap());
    assert_eq!(first, epoch_of("aaaa-bbbb"));
    std::fs::write(&file, "cccc-dddd\n").unwrap();
    assert_ne!(epoch(&source).unwrap(), first);
}

/// Asserts that without the file the epoch is that of what the command prints, and that an epoch
/// is never 0, which is the epoch of a table that has none.
#[test]
fn the_epoch_follows_what_the_command_prints_when_there_is_no_file() {
    let source = BootSource::of(Path::new("/nonexistent/boot_id"), "echo", &["-n", "boot-7"]);
    assert_eq!(epoch(&source).unwrap(), epoch_of("boot-7"));
    assert_ne!(epoch_of(""), 0);
}

/// Asserts that an identity that cannot be read is [`NfsError::Boot`] with the source's reason.
#[test]
fn an_identity_that_cannot_be_read_is_an_error_that_says_why() {
    let nothing = Path::new("/nonexistent/boot_id");
    let empty = epoch(&BootSource::of(nothing, "echo", &["-n"])).unwrap_err();
    assert!(
        matches!(empty, NfsError::Boot(ref why) if why == "the boot's identity is empty"),
        "{empty}"
    );
}
