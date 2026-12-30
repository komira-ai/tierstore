//! The lock of the mount: one holder at a time, held throughout a hand-over of its descriptor, and
//! free once the last descriptor of it is closed.
//!
//! A holder of the lock only closes its descriptor, so the tests that find the lock free once the
//! last descriptor is closed run alone in a child process of the test binary ([`alone`]): a process
//! that another test of the binary starts holds a copy of every descriptor of the process between
//! its fork and its exec, and with it the lock.

use tierstore_testkit::dir::TestDir;

use super::{Held, MountLock, path_in};
use crate::server::allocations_testing::alone;
use crate::server::treefs::testing::{Rig, sample};

/// The settings of a mount whose runtime directory is not made yet.
fn settings(dir: &TestDir) -> crate::server::treefs::config::FsSettings {
    let rig = Rig::new("tfs-lock-settings", sample());
    let mut settings = rig.settings();
    settings.runtime_dir = dir.path().join("run");
    settings
}

/// Asserts that the lock of the mount is taken once: a second take while it is held finds it
/// held, and it is free again once its holder drops it; the runtime directory is made for it.
/// Catches a lock two starts both take, which lets the second abort the mount the first serves.
/// Run alone in a child process ([`one_holder_at_a_time`]).
#[test]
fn the_lock_of_the_mount_has_one_holder_at_a_time() {
    alone(module_path!(), "one_holder_at_a_time");
}

/// The body of [`the_lock_of_the_mount_has_one_holder_at_a_time`].
#[test]
#[ignore = "it asserts the lock free once its descriptor is closed, so it runs alone in a process of its own, started by the_lock_of_the_mount_has_one_holder_at_a_time"]
fn one_holder_at_a_time() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-lock-once");
    let settings = settings(&dir);
    let first = MountLock::try_take(&settings).unwrap().expect("free");
    assert!(settings.runtime_dir.join("mount.lock").is_file());
    assert_eq!(first.path(), path_in(&settings.runtime_dir));
    assert!(MountLock::try_take(&settings).unwrap().is_none());
    drop(first);
    assert!(MountLock::try_take(&settings).unwrap().is_some());
}

/// Asserts that a descriptor of the lock handed over holds it: once the holder that handed it
/// drops its own descriptor (the give-up of the one hand-over), the lock is still held, by the
/// descriptor the taker received, and free only once that one is dropped too. Catches a hand-over
/// that frees the lock between the give-up and the taker's serving, in which a fresh start could
/// abort the mount being handed over. Run alone in a child process
/// ([`held_throughout_a_hand_over`]).
#[test]
fn the_lock_is_held_throughout_a_hand_over_of_its_descriptor() {
    alone(module_path!(), "held_throughout_a_hand_over");
}

/// The body of [`the_lock_is_held_throughout_a_hand_over_of_its_descriptor`].
#[test]
#[ignore = "it asserts the lock free once its last descriptor is closed, so it runs alone in a process of its own, started by the_lock_is_held_throughout_a_hand_over_of_its_descriptor"]
fn held_throughout_a_hand_over() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-lock-handed");
    let settings = settings(&dir);
    let held = Held::of(MountLock::try_take(&settings).unwrap());
    assert!(held.holds());
    let (path, fd) = held.share().unwrap().expect("a copy");
    let received = MountLock::received(fd, &path).unwrap();
    held.drop_own();
    assert!(!held.holds());
    assert!(held.share().unwrap().is_none());
    assert!(MountLock::try_take(&settings).unwrap().is_none());
    drop(received);
    assert!(MountLock::try_take(&settings).unwrap().is_some());
}

/// Asserts that a received descriptor that is not the lock file at the path is refused, and that
/// `hold` keeps the lock it holds already. Catches a taker that holds a descriptor of another file
/// as the lock of the mount.
#[test]
fn a_descriptor_that_is_not_the_lock_file_is_refused() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-lock-other");
    let settings = settings(&dir);
    let other = dir.path().join("other");
    std::fs::write(&other, b"").unwrap();
    let fd = std::os::fd::OwnedFd::from(std::fs::File::open(&other).unwrap());
    let refused = MountLock::received(fd, &path_in(&settings.runtime_dir)).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidData);

    let held = Held::default();
    assert!(!held.holds());
    held.hold(MountLock::try_take(&settings).unwrap().expect("free"));
    let second = dir.path().join("second");
    let mut elsewhere = settings.clone();
    elsewhere.runtime_dir = second;
    held.hold(MountLock::try_take(&elsewhere).unwrap().expect("free"));
    let (path, _) = held.share().unwrap().expect("held");
    assert_eq!(path, path_in(&settings.runtime_dir));
}

/// Asserts that a runtime directory that cannot be made is the start's error, naming it.
#[test]
fn a_runtime_directory_that_cannot_be_made_is_the_error() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-lock-nodir");
    let mut settings = settings(&dir);
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    settings.runtime_dir = file.join("run");
    let error = MountLock::try_take(&settings).unwrap_err();
    assert!(error.to_string().contains("fs.runtime_dir"), "{error}");
    // A lock file that cannot be opened (a directory there) is the error too, naming the lock.
    settings.runtime_dir = dir.path().join("run");
    std::fs::create_dir_all(path_in(&settings.runtime_dir)).unwrap();
    let error = MountLock::try_take(&settings).unwrap_err();
    assert!(error.to_string().contains("the mount lock"), "{error}");
}
