//! The core in a process that took a connection over: file handles of the process before it.

use super::super::Errno;
use crate::server::local_cache::trees::testing::fs_at;
use crate::server::treefs::handle;
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::{Live, walk};
use crate::server::treefs::testing::{Logged, logged};
use crate::server::treefs::testing::{Rig, sample};

/// The inode numbers of the sample tree, which is tree number 1.
fn empty() -> u64 {
    ino::of(1, 5)
}
fn include() -> u64 {
    ino::of(1, 6)
}
fn header() -> u64 {
    ino::of(1, 7)
}

/// A rig over the sample tree with the tree attached.
fn rig(name: &str) -> Rig {
    let rig = Rig::new(name, sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.attach(&root);
    rig
}

/// Asserts that a read of a handle the process before gave out makes the open again once: the
/// handle of an empty file is an empty open in the successor, which reads no bytes, a second call
/// makes nothing again, the release ends the open, and a handle of the successor's own generation
/// that is not open is left alone and read `EINVAL`.
#[test]
fn a_handle_an_earlier_process_gave_is_made_again_once_and_released() {
    let rig = rig("tfs-adopt-again");
    let next = rig.successor();
    let foreign = handle::make(1, 77);
    assert_eq!(next.read(foreign, 0), Err(Errno::Inval));
    assert!(next.read_reopens(foreign));
    assert_eq!(next.reopen_foreign(empty(), foreign, 0), Ok(()));
    assert_eq!(next.open_files(), 1);
    assert!(!next.read_reopens(foreign));
    assert_eq!(next.read(foreign, 0), Ok(Vec::new()));
    assert_eq!(next.reopen_foreign(empty(), foreign, 0), Ok(()));
    assert_eq!(next.open_files(), 1);
    next.release(foreign);
    assert_eq!(next.open_files(), 0);
    let own = handle::make(2, 9);
    assert!(!next.read_reopens(own));
    assert_eq!(next.reopen_foreign(header(), own, 0), Ok(()));
    assert_eq!(next.read(own, 0), Err(Errno::Inval));
}

/// Asserts that the handle of a file with bytes of a tree that has no session is `EIO` when it is
/// made again, as an open of it now would be, and leaves no open; that a directory is `EISDIR`
/// and a link `EINVAL`, as an open of them is, and a name that is not there `EIO` (a read is never
/// answered `ENOENT`).
#[test]
fn a_foreign_handle_of_a_file_with_no_session_or_of_no_file_is_refused() {
    let rig = rig("tfs-adopt-refused");
    let foreign = handle::make(1, 77);
    let next = rig.successor();
    assert_eq!(next.reopen_foreign(header(), foreign, 0), Err(Errno::Io));
    assert_eq!(
        next.reopen_foreign(include(), foreign + 1, 0),
        Err(Errno::IsDir)
    );
    assert_eq!(
        next.reopen_foreign(ino::of(1, 8), foreign + 3, 0),
        Err(Errno::Inval)
    );
    assert_eq!(
        next.reopen_foreign(ino::of(1, 99), foreign + 2, 0),
        Err(Errno::Io)
    );
    assert_eq!(next.open_files(), 0);
}

/// Asserts that the handle of a passthrough open an earlier release gave out (bit 63 set) is told
/// by its generation as any other: a read the kernel sends for it makes the open again, and its
/// release ends that open.
#[test]
fn a_handle_an_earlier_release_marked_passthrough_is_an_earlier_process_handle() {
    let rig = rig("tfs-adopt-marked");
    let marked = (1 << 63) | handle::make(1, 5);
    let next = rig.successor();
    assert!(next.read_reopens(marked));
    assert_eq!(next.reopen_foreign(empty(), marked, 0), Ok(()));
    assert_eq!(next.open_files(), 1);
    next.release(marked);
    assert_eq!(next.open_files(), 0);
}

/// Asserts that the handles of a placed tree that an earlier process gave out are made again as
/// those of a tree of manifests are: the handle of the empty file as an empty open, that of a
/// symbolic link is `EINVAL`, and that of a file with bytes, whose placement has no session of the
/// read path, is `EIO`.
#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_handle_of_a_placed_file_is_as_for_a_manifest_tree() {
    let live = Live::new("tfs-adopt-placed-kinds").await;
    let _ = live.place(vec![fs_at("jobs/1f3a/root")]);
    let (zero, link, other) = live
        .on_core(|core| {
            (
                walk(core, &["jobs", "1f3a", "root", "zero"]),
                walk(core, &["jobs", "1f3a", "root", "link"]),
                walk(core, &["jobs", "1f3a", "root", "bin", "other"]),
            )
        })
        .await;
    let next = live.successor();
    let foreign = handle::make(1, 77);
    let (empty, linked, bytes) = tokio::task::spawn_blocking(move || {
        (
            next.reopen_foreign(zero, foreign, 0),
            next.reopen_foreign(link, foreign + 1, 0),
            next.reopen_foreign(other, foreign + 2, 0),
        )
    })
    .await
    .unwrap();
    assert_eq!(empty, Ok(()));
    assert_eq!(linked, Err(Errno::Inval));
    assert_eq!(bytes, Err(Errno::Io));
}

/// Asserts that a read of a handle the process before gave out, of a tree that is gone since (no
/// manifest of it in the cache or upstream), is `EIO` said on stderr, never `ENOENT`; while an
/// open of the same inode, which may say the file is not there, is still `ENOENT`.
#[test]
fn a_read_of_an_earlier_processs_handle_whose_tree_is_gone_is_an_io_error_said() {
    let rig = rig("tfs-adopt-gone");
    let fh = handle::make(1, 5);
    rig.core.detach_tree(1);
    for entry in std::fs::read_dir(&rig.cache).unwrap() {
        let _ = std::fs::remove_dir_all(entry.unwrap().path());
    }
    // The upstream's store keeps what it published, so the tree is made gone by the answer the
    // upstream gives for each of its manifests.
    let gone: Vec<String> = {
        let mut built = rig.upstream.built.lock().unwrap();
        let gone = built.manifests.keys().cloned().collect();
        built.manifests.clear();
        gone
    };
    for digest in gone {
        let _ = rig
            .upstream
            .failing
            .lock()
            .unwrap()
            .insert(digest, "upstream 404".to_owned());
    }
    let next = rig.successor();
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    assert_eq!(next.reopen_foreign(header(), fh, 0), Err(Errno::Io));
    drop(guard);
    let want = format!(
        "tierstore fs: cannot read the inode {} at 0: the file was opened by the process before \
         this one, and its tree is gone",
        header()
    );
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(said.last(), Some(&want), "{}", log.text());
    assert_eq!(next.open_files(), 0);
    assert_eq!(next.open(header(), false).map(|_| ()), Err(Errno::NoEnt));
}
