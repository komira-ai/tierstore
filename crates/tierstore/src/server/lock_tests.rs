//! The lock file: one holder, the name checked against the file, links and file systems refused.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tierstore_testkit::dir::TestDir;

use super::lock::{NETWORK, Received, check_lock_path, check_type, take_waiting, try_take};

/// Asserts that the lock is held by the one that took it until it is dropped: a second try, while
/// the first is held, gets nothing and is not an error; the file is made with mode 0600; and a
/// try after the drop takes it. It would catch a lock that two processes can hold.
#[test]
fn the_lock_has_one_holder_until_it_is_dropped() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-holder");
    let path = dir.path().join("instance.lock");
    let first = try_take(&path).unwrap().expect("the first try takes it");
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(try_take(&path).unwrap().is_none());
    assert!(try_take(&path).unwrap().is_none());
    drop(first);
    let again = try_take(&path).unwrap();
    assert!(again.is_some(), "a try after the drop takes it");
}

/// Asserts that a lock says it is current while its name leads to the file it holds, and is not
/// when the file was moved away, replaced by another file, removed, or turned into a link. It
/// would catch a holder that takes a lock on a file nothing else will look at for the lock.
#[test]
fn a_lock_is_current_only_while_its_name_leads_to_its_file() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-current");
    let path = dir.path().join("instance.lock");
    let lock = try_take(&path).unwrap().unwrap();
    assert!(lock.is_current());
    let moved = dir.path().join("moved");
    std::fs::rename(&path, &moved).unwrap();
    assert!(!lock.is_current(), "moved away");
    std::fs::write(&path, b"").unwrap();
    assert!(!lock.is_current(), "replaced by another file");
    std::fs::remove_file(&path).unwrap();
    assert!(!lock.is_current(), "removed");
    std::os::unix::fs::symlink(&moved, &path).unwrap();
    assert!(!lock.is_current(), "a link to the very file");
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&moved, &path).unwrap();
    assert!(lock.is_current(), "put back");
}

/// Asserts that a lock file that is a link is refused with an error and not followed, and that a
/// path whose directory is not there is an error, not a lock that is not held.
#[test]
fn a_link_and_a_missing_directory_are_errors() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-link");
    let target = dir.path().join("target");
    std::fs::write(&target, b"").unwrap();
    let link = dir.path().join("link.lock");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(try_take(&link).is_err());
    assert!(try_take(&dir.path().join("none/instance.lock")).is_err());
}

/// Asserts that the types of the network file systems are refused with the path in the message,
/// and the types of local ones are not: it would catch a lock file on an NFS mount, whose lock is
/// not a promise between hosts, taken as if it were one.
#[test]
fn a_network_file_system_is_refused() {
    let path = Path::new("/mnt/shared/instance.lock");
    for magic in NETWORK {
        let why = check_type(magic, path).unwrap_err().to_string();
        assert!(why.contains("/mnt/shared/instance.lock"), "{why}");
        assert!(why.contains("network file system"), "{why}");
    }
    // ext4, tmpfs, xfs, btrfs.
    for magic in [0xEF53, 0x0102_1994, 0x5846_5342, 0x9123_683E] {
        assert!(check_type(magic, path).is_ok(), "{magic:#x}");
    }
}

/// Asserts that the file systems whose locks are not a promise between processes on one host
/// are refused by name: FUSE (sshfs, glusterfs, virtiofs), Lustre, GPFS, OCFS2, 9p and AFS, as
/// well as NFS, SMB, CIFS and Ceph. It would catch a lock file on a FUSE mount taken as if the
/// lock were kept.
#[test]
fn the_file_systems_that_do_not_keep_a_lock_are_refused_by_type() {
    let path = Path::new("/mnt/shared/instance.lock");
    let named = [
        ("nfs", 0x6969),
        ("smb", 0x517B),
        ("cifs", 0xFF53_4D42),
        ("smb2", 0xFE53_4D42),
        ("ceph", 0x00C3_6400),
        ("fuse", 0x6573_5546),
        ("lustre", 0x0BD0_0BD0),
        ("gpfs", 0x4750_4653),
        ("ocfs2", 0x7461_636F),
        ("9p", 0x0102_1997),
        ("afs", 0x5346_414F),
    ];
    for (name, magic) in named {
        assert!(check_type(magic, path).is_err(), "{name}");
    }
}

/// Asserts that a lock path must be absolute and name a file, with the words a refusal uses.
#[test]
fn a_lock_path_is_an_absolute_path_that_names_a_file() {
    assert_eq!(
        check_lock_path(Path::new("/var/lib/t/instance.lock")),
        Ok(())
    );
    let relative = check_lock_path(Path::new("instance.lock"));
    assert_eq!(relative, Err("must be an absolute path"));
    let empty = check_lock_path(Path::new(""));
    assert_eq!(empty, Err("must be an absolute path"));
    let root = check_lock_path(Path::new("/"));
    assert_eq!(root, Err("must name a file, not a directory"));
}

/// Asserts that a copy of a held lock's descriptor holds the same lock: with the holder dropped
/// disarmed (it closes, it does not unlock) a third try still finds the lock held while the copy
/// is open, and takes it once the copy is closed too. It would catch a hand-over in which the
/// process that gave the lock unlocks it on its way out, under its successor. Run alone in a
/// child process ([`shared_lock_outlives_its_holder`]): a process that another test of this
/// binary starts holds a copy of every descriptor of the process between its fork and its exec,
/// and with it a lock that is only closed.
#[test]
fn a_shared_lock_outlives_its_disarmed_holder_and_ends_with_the_last_descriptor() {
    crate::server::allocations_testing::alone(module_path!(), "shared_lock_outlives_its_holder");
}

/// The body of [`a_shared_lock_outlives_its_disarmed_holder_and_ends_with_the_last_descriptor`].
#[test]
#[ignore = "it asserts the lock free once its last descriptor is closed, so it runs alone in a process of its own, started by a_shared_lock_outlives_its_disarmed_holder_and_ends_with_the_last_descriptor"]
fn shared_lock_outlives_its_holder() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-shared");
    let path = dir.path().join("instance.lock");
    let mut first = try_take(&path).unwrap().unwrap();
    assert_eq!(first.path(), path);
    let copy = first.share().unwrap();
    first.disarm();
    drop(first);
    assert!(try_take(&path).unwrap().is_none(), "the copy holds it");
    drop(copy);
    assert!(
        try_take(&path).unwrap().is_some(),
        "the last descriptor closed"
    );
}

/// Asserts that the one explicit unlock frees the lock for every descriptor of it: with a copy
/// still open, a third try takes the lock once the holder unlocked. It would catch an unlock that
/// leaves a successor that died holding nothing in the way of the one started after it.
#[test]
fn an_unlock_frees_the_lock_for_every_descriptor_of_it() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-unlock");
    let path = dir.path().join("instance.lock");
    let first = try_take(&path).unwrap().unwrap();
    let _copy = first.share().unwrap();
    first.unlock().unwrap();
    assert!(try_take(&path).unwrap().is_some());
}

/// Asserts that a received descriptor of the lock is checked against the path: the file at the
/// path is taken, and a descriptor of another file, of a directory, or of a file that the path no
/// longer leads to is refused with words that name the path. It would catch a successor that
/// believes it holds the lock of a file nothing else looks at.
#[test]
fn a_received_lock_must_be_the_regular_file_at_the_path() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-received");
    let path = dir.path().join("instance.lock");
    let held = try_take(&path).unwrap().unwrap();
    let received = Received::of(held.share().unwrap(), &path).unwrap();
    assert!(received.is_current());
    let other = dir.path().join("other");
    std::fs::write(&other, b"").unwrap();
    let file = std::fs::File::open(&other).unwrap();
    let refused = Received::of(file.into(), &path).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidData);
    let named = format!("the lock descriptor is not the file at {}", path.display());
    assert_eq!(refused.to_string(), named);
    let directory = std::fs::File::open(dir.path()).unwrap();
    let refused = Received::of(directory.into(), &path).unwrap_err();
    let named = format!(
        "the lock descriptor for {} is not a regular file",
        path.display()
    );
    assert_eq!(refused.to_string(), named);
    std::fs::remove_file(&path).unwrap();
    assert!(!received.is_current(), "the path leads nowhere");
    let refused = Received::of(held.share().unwrap(), &path).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidData);
}

/// Asserts that a received lock dropped before it is the writer's only closes, so the process it
/// came from keeps the lock; and that the writer it becomes unlocks when it is dropped, as a lock
/// taken does. It would catch a successor that naks or fails and frees the lock of the process
/// that goes on writing.
#[test]
fn a_received_lock_only_closes_until_it_is_the_writer() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-writer");
    let path = dir.path().join("instance.lock");
    let mut held = try_take(&path).unwrap().unwrap();
    drop(Received::of(held.share().unwrap(), &path).unwrap());
    assert!(try_take(&path).unwrap().is_none(), "still the holder's");
    let received = Received::of(held.share().unwrap(), &path).unwrap();
    held.disarm();
    drop(held);
    let writer = received.into_writer();
    assert!(try_take(&path).unwrap().is_none(), "the writer's");
    drop(writer);
    assert!(try_take(&path).unwrap().is_some());
}

/// Asserts that taking a free lock by waiting does not wait: the wait hook is not called, the file
/// is made with mode 0600, and the lock is held until the result is dropped.
#[test]
fn a_waiting_take_of_a_free_lock_does_not_wait() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-wait-free");
    let path = dir.path().join("instance.lock");
    let waited = std::cell::Cell::new(false);
    let taken = take_waiting(&path, || waited.set(true)).unwrap();
    assert!(!waited.get());
    assert!(taken.is_current());
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(try_take(&path).unwrap().is_none());
    drop(taken);
    assert!(try_take(&path).unwrap().is_some());
}

/// Asserts that a waiting take of a held lock calls the wait hook once, before it waits, and
/// returns the lock after the holder has dropped it: the second thread reports that it found the
/// lock held, the holder drops it then, and the take returns the lock.
#[test]
fn a_waiting_take_goes_on_when_the_holder_drops_the_lock() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-wait-held");
    let path = dir.path().join("instance.lock");
    let holder = try_take(&path).unwrap().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = {
        let path = path.clone();
        std::thread::spawn(move || take_waiting(&path, move || tx.send(()).unwrap()).unwrap())
    };
    rx.recv().unwrap();
    drop(holder);
    let taken = waiter.join().unwrap();
    assert!(taken.is_current());
    assert!(try_take(&path).unwrap().is_none(), "the waiter holds it");
}

/// Asserts that a waiting take whose lock was taken on a file that the holder removed before it
/// let go does not return that lock, which nothing else looks at: it takes the lock of the file
/// the name leads to now (the lock it returns is current).
#[test]
fn a_waiting_take_of_a_removed_file_takes_the_file_the_name_leads_to() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-wait-removed");
    let path = dir.path().join("instance.lock");
    let holder = try_take(&path).unwrap().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = {
        let path = path.clone();
        std::thread::spawn(move || take_waiting(&path, move || tx.send(()).unwrap()).unwrap())
    };
    rx.recv().unwrap();
    std::fs::remove_file(&path).unwrap();
    drop(holder);
    let taken = waiter.join().unwrap();
    assert!(taken.is_current());
}

/// Asserts that a waiting take of a path that is a link, or whose directory is not there, is an
/// error and does not wait.
#[test]
fn a_waiting_take_of_a_link_or_a_missing_directory_is_an_error() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-lock-wait-link");
    let target = dir.path().join("target");
    std::fs::write(&target, b"").unwrap();
    let link = dir.path().join("link.lock");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(take_waiting(&link, || {}).is_err());
    assert!(take_waiting(&dir.path().join("none/instance.lock"), || {}).is_err());
}
