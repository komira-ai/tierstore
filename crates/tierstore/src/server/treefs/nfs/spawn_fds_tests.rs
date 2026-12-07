//! The commands of the mount while the process holds more descriptors than macOS lets a program be
//! started with: a test that runs the process's descriptor table full, in a child process of this
//! binary (the limit is the process's).
//!
//! macOS's `posix_spawn_file_actions_adddup2` refuses (`EBADF`) a descriptor of 10240 (`OPEN_MAX`)
//! or more, whatever the process's own limit. A program whose output is read through a pipe is
//! started with the pipe's end as its output, and a new pipe takes the lowest free numbers: once
//! every number below 10240 is held, every command fails with `Bad file descriptor`, the listing of
//! the mounts of the watch, `mount_nfs`, `umount` and `diskutil` alike. Linux checks the same
//! descriptors against the process's soft limit instead, so the child here holds every number below
//! 10240 and more above it, and then lowers its soft limit to 10240: as on such a Mac, no
//! descriptor below 10240 is free for a command, and none can be made above.

use std::fs::File;
use std::process::Command;
use std::time::Duration;

use super::{Ran, Runner, System};

/// The number macOS refuses a spawned program's descriptors from (`OPEN_MAX`).
const OPEN_MAX: u64 = 10240;

/// How many descriptors the child holds above [`OPEN_MAX`], as the nodes of the farm's Macs held
/// some thousand more.
const ABOVE: u64 = 64;

/// The marker the parent test sets for its child.
const CHILD_MARKER: &str = "TIERSTORE_TEST_SPAWN_FDS_CHILD";

/// The name of the test that starts the child.
const PARENT: &str = "a_command_runs_while_no_descriptor_below_10240_is_free";

/// Asserts that a command of the mount runs, and says what it printed, while the process holds
/// every descriptor number below 10240 and more above it, so that none it could start a program
/// with is free (the node of a farm Mac held 10,359 to 11,833, and every listing of the mounts of
/// its watch failed `Bad file descriptor (os error 9)` for the rest of the process's life). The
/// runner has run a command before the descriptors are taken, as the start of a node runs its
/// first look at the mount. The body runs in a child process of this binary, which this test
/// starts and whose success it asserts; the coverage counts of the child are kept by the profile
/// file it inherits.
#[test]
fn a_command_runs_while_no_descriptor_below_10240_is_free() {
    let exe = std::env::current_exe().unwrap();
    // The name libtest knows the child by: the module path without the name of the crate.
    let here = module_path!().split_once("::").unwrap().1;
    let name = format!("{here}::no_free_descriptor_below_10240_runs_a_command_all_the_same");
    let output = Command::new(exe)
        .args([
            "--exact",
            &name,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_MARKER, "1")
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

/// The body of [`PARENT`]. It fills the process's table of descriptors and lowers its limit, so it
/// runs in a process of its own, started by that test, which sets the marker; it refuses to run
/// otherwise.
#[test]
#[ignore = "it fills the process's descriptor table and lowers its limit, so it runs alone in a process of its own, started by a_command_runs_while_no_descriptor_below_10240_is_free"]
#[expect(
    clippy::disallowed_methods,
    reason = "the marker the parent test sets for the child it starts: a test's own plumbing, not configuration"
)]
fn no_free_descriptor_below_10240_runs_a_command_all_the_same() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    assert!(
        std::env::var_os(CHILD_MARKER).is_some(),
        "this test runs only as the child of {PARENT}"
    );
    // A limit no command here comes near: each ends by itself.
    let ample = Duration::from_secs(3600);
    let echo = |word: &str| vec!["/bin/echo".to_owned(), word.to_owned()];
    let runner = System::for_tests();
    // The first command, as a node's start runs its first look at the mount.
    let first = runner.run_within(&echo("first"), ample).unwrap();
    assert_eq!(first, printed("first\n"));
    let was = getrlimit(Resource::Nofile);
    let room = OPEN_MAX + ABOVE;
    assert!(
        was.maximum.is_none_or(|most| most >= room),
        "the hard limit of descriptors, {:?}, is below the {room} this test holds: raise it where \
         the test runs",
        was.maximum
    );
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(room),
            maximum: was.maximum,
        },
    )
    .unwrap();
    // Every number below the limit taken: the numbers below 10240, and ABOVE more.
    let mut held = Vec::new();
    let refused = loop {
        match File::open("/dev/null") {
            Ok(file) => held.push(file),
            Err(error) => break error,
        }
    };
    assert_eq!(refused.raw_os_error(), Some(24), "{refused}");
    // As on a Mac: nothing below 10240 is free, and nothing above it is any use to a command.
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(OPEN_MAX),
            maximum: was.maximum,
        },
    )
    .unwrap();
    let full = runner.run_within(&echo("full"), ample);
    drop(held);
    setrlimit(Resource::Nofile, was).unwrap();
    assert_eq!(full.unwrap(), printed("full\n"));
}

/// What a command that printed `out` and nothing else, and exited 0, gives.
fn printed(out: &str) -> Ran {
    Ran {
        success: true,
        stdout: out.to_owned(),
        stderr: String::new(),
        timed_out: false,
    }
}
