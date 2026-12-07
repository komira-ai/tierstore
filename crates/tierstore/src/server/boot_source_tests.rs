//! The identity of the boot and the boot id read from it: from the file, from the kernel where
//! there is no file (a Mac's `kern.bootsessionuuid`, also with no `/usr/sbin` on PATH), from
//! what a test's command prints, and each failure.

use std::path::{Path, PathBuf};

use tierstore_journal::BootId;
use tierstore_testkit::dir::TestDir;

use super::{BootSource, Otherwise};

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

/// Asserts that this machine's sources are the file of Linux, then the boot session UUID of
/// macOS read from the kernel: no program is named, so none is looked up through PATH.
#[test]
fn the_sources_of_the_machine_are_linuxs_file_then_the_macos_boot_session() {
    let system = BootSource::system();
    let expected = BootSource {
        file: PathBuf::from("/proc/sys/kernel/random/boot_id"),
        otherwise: Otherwise::Kernel("kern.bootsessionuuid"),
    };
    assert_eq!(system, expected);
}

/// Asserts that where the file cannot be read and the system is not macOS, the kernel gives no
/// identity, with an error that says so in full.
#[cfg(not(target_os = "macos"))]
#[test]
fn off_macos_the_kernel_gives_no_identity() {
    let source = BootSource {
        file: PathBuf::from("/nonexistent/boot_id"),
        otherwise: Otherwise::Kernel("kern.bootsessionuuid"),
    };
    assert_eq!(
        source.identity(),
        Err("sysctl kern.bootsessionuuid: read on macOS alone".to_owned())
    );
    assert_eq!(source.boot_id(), None);
}

/// Asserts that on a Mac a name the kernel does not have is an error that names it, and no boot
/// id.
#[cfg(target_os = "macos")]
#[test]
fn on_a_mac_a_name_the_kernel_lacks_is_an_error_that_names_it() {
    let source = BootSource {
        file: PathBuf::from("/nonexistent/boot_id"),
        otherwise: Otherwise::Kernel("kern.no_such_value_of_tierstore"),
    };
    let why = source.identity().unwrap_err();
    assert!(
        why.starts_with("sysctl kern.no_such_value_of_tierstore: "),
        "{why}"
    );
    assert_eq!(source.boot_id(), None);
}

/// What `/usr/sbin/sysctl -n kern.bootsessionuuid` prints, without the white space around it:
/// the identity of this boot as the Mac itself gives it, named by its absolute path.
#[cfg(target_os = "macos")]
fn printed_by_usr_sbin_sysctl() -> String {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Asserts that on a Mac this machine's boot identity is the boot session UUID that
/// `/usr/sbin/sysctl -n kern.bootsessionuuid` prints, and a boot id. Run here with the PATH of
/// the tests, and by the next test in a child whose PATH holds no directory at all.
#[cfg(target_os = "macos")]
#[test]
fn on_a_mac_the_boot_identity_is_the_boot_session_uuid() {
    let expected = printed_by_usr_sbin_sysctl();
    let system = BootSource::system();
    assert_eq!(system.identity(), Ok(expected.clone()));
    assert_eq!(system.boot_id(), Some(BootId::parse(&expected).unwrap()));
}

/// Asserts that on a Mac the boot identity is read where PATH does not hold `/usr/sbin` (a job's
/// environment, unlike launchd's): the test above, run alone in a child process of this test
/// binary whose PATH is `/nonexistent`, passes.
#[cfg(target_os = "macos")]
#[test]
fn on_a_mac_the_boot_identity_is_read_without_usr_sbin_on_path() {
    // The name libtest knows the test by: the module path without the name of the crate.
    let here = module_path!().split_once("::").unwrap().1;
    let name = format!("{here}::on_a_mac_the_boot_identity_is_the_boot_session_uuid");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture", "--test-threads=1"])
        .env("PATH", "/nonexistent")
        .output()
        .unwrap();
    let (out, err) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(output.status.success(), "{out}\n{err}");
    // The child ran the test, and did not find nothing to run.
    assert!(out.contains("1 passed"), "{out}\n{err}");
}
