//! The lock an install of the copy at `SERVICE_BINARY` holds on the copy's directory, so that two
//! installs at once (the start of both instances of the unit template) take turns.

use std::fs::{self, File};
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use rustix::io::Errno;
use rustix::pipe::pipe;

use super::super::SERVICE_BINARY;
use super::service_binary::ServiceBinary;
use super::testing::{me, scratch};

/// How many looks at the lock the test makes before it says the install never took it. Each look
/// follows a yield; the install thread needs a handful of them to start.
const LOOKS: u32 = 5_000_000;

/// The directories of the copy, below the root, outermost first.
const DIRS: [&str; 4] = [
    "usr",
    "usr/local",
    "usr/local/libexec",
    "usr/local/libexec/tierstore",
];

/// The copy's directory under `root`, made with its parents as an earlier install leaves them
/// (mode 0755).
fn copy_dir(root: &Path) -> PathBuf {
    for dir in DIRS {
        let path = root.join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    root.join(DIRS[3])
}

fn open_dir(dir: &Path) -> OwnedFd {
    open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap()
}

/// Asserts that while an install is reading the new binary (here a pipe that has not been
/// written yet, so the install cannot finish) another holder of the copy's directory cannot take
/// its lock, and that once the install is done the lock is free and the copy holds the bytes it
/// read. It would catch two installs that write one temporary file at once: the second would
/// remove the first's file under it, or write into it. Run alone in a child process
/// ([`install_holds_the_lock`]): an install's lock is given up by the close of its descriptor, and
/// a process that another test of this binary starts holds a copy of every descriptor of the
/// process between its fork and its exec.
#[test]
fn an_install_holds_the_lock_of_the_directory_until_it_is_done() {
    crate::server::allocations_testing::alone(module_path!(), "install_holds_the_lock");
}

/// The body of [`an_install_holds_the_lock_of_the_directory_until_it_is_done`].
#[test]
#[ignore = "it asserts the lock free once the install's descriptor is closed, so it runs alone in a process of its own, started by an_install_holds_the_lock_of_the_directory_until_it_is_done"]
fn install_holds_the_lock() {
    let (_guard, root) = scratch("binary-lock");
    let dir = copy_dir(&root);
    let (reader, writer) = pipe().unwrap();
    let mut source = File::from(reader);
    let locked = open_dir(&dir);
    std::thread::scope(|scope| {
        let install = scope.spawn(|| {
            ServiceBinary::new(&root, me())
                .install(&mut source)
                .map_err(|fault| fault.0)
        });
        let mut looks = 0;
        loop {
            match flock(&locked, FlockOperation::NonBlockingLockExclusive) {
                Err(Errno::WOULDBLOCK) => break,
                Ok(()) => {
                    flock(&locked, FlockOperation::Unlock).unwrap();
                    looks += 1;
                    assert!(looks < LOOKS, "the install never took the lock");
                    std::thread::yield_now();
                }
                Err(other) => panic!("flock: {other}"),
            }
        }
        let mut writer = File::from(writer);
        writer.write_all(b"binary of 0.5.0").unwrap();
        drop(writer);
        install.join().unwrap().unwrap();
    });
    assert_eq!(
        fs::read_to_string(root.join(SERVICE_BINARY.trim_start_matches('/'))).unwrap(),
        "binary of 0.5.0"
    );
    flock(&locked, FlockOperation::NonBlockingLockExclusive).unwrap();
}
