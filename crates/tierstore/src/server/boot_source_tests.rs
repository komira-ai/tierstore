//! The identity of the boot and the boot id read from it: from the file, from what the command
//! prints where there is no file (a Mac's `sysctl -n kern.bootsessionuuid`), and each failure.

use std::path::Path;

use tierstore_journal::BootId;
use tierstore_testkit::dir::TestDir;

use super::BootSource;

/// A boot session UUID as `sysctl -n kern.bootsessionuuid` prints it on a Mac: uppercase.
const MAC_UUID: &str = "0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0";

/// Asserts that the identity is read from the file when there is one, without its trailing
/// newline, and that the command is not run then.
#[test]
fn the_identity_is_read_from_the_file_when_there_is_one() {
    let dir = TestDir::under(std::env::temp_dir(), "boot-source-file");
    let file = dir.path().join("boot_id");
    std::fs::write(&file, "aaaa-bbbb\n").unwrap();
    let source = BootSource::of(&file, "false", &[]);
    assert_eq!(source.identity().unwrap(), "aaaa-bbbb");
}

/// Asserts that without the file the identity is what the command prints, and that a Mac's
/// uppercase boot session UUID, printed with its newline, is the boot id of its digits.
#[test]
fn without_the_file_the_boot_id_is_what_the_command_prints() {
    let nothing = Path::new("/nonexistent/boot_id");
    let source = BootSource::of(nothing, "echo", &[MAC_UUID]);
    assert_eq!(source.identity().unwrap(), MAC_UUID);
    assert_eq!(source.boot_id(), Some(BootId::parse(MAC_UUID).unwrap()));
    assert_eq!(
        source.boot_id().unwrap().to_string(),
        MAC_UUID.to_lowercase()
    );
}

/// Asserts that an identity that cannot be read is an error that says why, each by its whole
/// message where the message is the source's own: an empty identity, a command that fails; and
/// one that names a command that is not there.
#[test]
fn an_identity_that_cannot_be_read_is_an_error_that_says_why() {
    let nothing = Path::new("/nonexistent/boot_id");
    let empty = BootSource::of(nothing, "echo", &["-n"]).identity();
    assert_eq!(empty, Err("the boot's identity is empty".to_owned()));
    let absent = BootSource::of(nothing, "/nonexistent/program", &[])
        .identity()
        .unwrap_err();
    assert!(absent.starts_with("/nonexistent/program: "), "{absent}");
    let failing = BootSource::of(nothing, "sh", &["-c", "echo no such sysctl >&2; exit 1"]);
    assert_eq!(failing.identity(), Err("sh no such sysctl".to_owned()));
}

/// Asserts that no boot id is had where the identity cannot be read or is not a UUID, so that
/// the read path restores every cell `recheck`.
#[test]
fn an_identity_that_is_not_a_uuid_gives_no_boot_id() {
    let nothing = Path::new("/nonexistent/boot_id");
    assert_eq!(BootSource::of(nothing, "false", &[]).boot_id(), None);
    assert_eq!(BootSource::of(nothing, "echo", &["boot-1"]).boot_id(), None);
    assert_eq!(BootSource::fixed().identity().unwrap(), "boot-1");
}

/// Asserts that this machine's sources are the file of Linux, then the boot session UUID of macOS.
#[test]
fn the_sources_of_the_machine_are_linuxs_file_then_the_macos_sysctl() {
    let system = BootSource::system();
    let expected = BootSource::of(
        Path::new("/proc/sys/kernel/random/boot_id"),
        "sysctl",
        &["-n", "kern.bootsessionuuid"],
    );
    assert_eq!(system, expected);
}
