//! The core in a process that took a connection over: file handles of the process before it.

use super::super::Errno;
use crate::server::local_cache::Tick;
use crate::server::local_cache::trees::testing::{Bench, fs_at};
use crate::server::lock::Received;
use crate::server::treefs::handle;
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::{Live, walk};
use crate::server::treefs::testing::open_cached;
use crate::server::treefs::testing::{Rig, sample};

/// The inode numbers of the sample tree, which is tree number 1.
fn tool() -> u64 {
    ino::of(1, 4)
}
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

/// Asserts that a read of a handle the process before gave out makes the cached open again and
/// answers the bytes, that a second read uses the open it made, and that the release ends it.
#[test]
fn a_read_of_a_handle_an_earlier_process_gave_makes_the_open_again() {
    let rig = rig("tfs-adopt-read");
    let fh = open_cached(&rig.core, header(), false).unwrap();
    let next = rig.successor();
    assert_eq!(next.read(fh, 0, 6), Err(Errno::Inval));
    assert_eq!(next.read_open(header(), fh, 0, 6).unwrap(), b"int a;");
    assert_eq!(next.open_files(), 1);
    assert_eq!(next.read_open(header(), fh, 4, 100).unwrap(), b"a;");
    next.release(fh);
    assert_eq!(next.open_files(), 0);
    // The first process's own handle is still its own.
    assert_eq!(rig.core.read_open(header(), fh, 0, 3).unwrap(), b"int");
}

/// Asserts that the handle of an empty file is made again as an empty open, that a name that is not
/// a file is `EINVAL` and one that is not there `EIO` (a read is never answered `ENOENT`), and that
/// a handle of this process that is not open is `EINVAL` as before.
#[test]
fn a_foreign_handle_of_something_that_is_not_a_readable_file_is_refused() {
    let rig = rig("tfs-adopt-refused");
    let foreign = handle::make(1, 77);
    let next = rig.successor();
    assert_eq!(
        next.read_open(empty(), foreign, 0, 10).unwrap(),
        Vec::<u8>::new()
    );
    assert_eq!(
        next.read_open(include(), foreign + 1, 0, 10),
        Err(Errno::Inval)
    );
    assert_eq!(
        next.read_open(ino::of(1, 99), foreign + 2, 0, 10),
        Err(Errno::Io)
    );
    let own = handle::make(2, 9);
    assert_eq!(next.read_open(header(), own, 0, 10), Err(Errno::Inval));
}

/// Asserts that the handle of a passthrough open an earlier release gave out (bit 63 set) is told
/// by its generation as any other: a read the kernel sends for it makes a cached open of the file
/// and answers its bytes, and its release ends that open.
#[test]
fn a_handle_an_earlier_release_marked_passthrough_is_an_earlier_process_handle() {
    let rig = rig("tfs-adopt-marked");
    let marked = (1 << 63) | handle::make(1, 5);
    let next = rig.successor();
    assert_eq!(next.read_open(tool(), marked, 0, 4).unwrap(), b"tool");
    assert_eq!(next.open_files(), 1);
    next.release(marked);
    assert_eq!(next.open_files(), 0);
}

/// Asserts that a read of a handle of a placed file that the process before gave out makes the
/// open again as the file's span of the pack: the bytes are the file's, not the first bytes of the
/// pack, a read from the middle and one past the end are clipped to the file, and the release ends
/// the open.
#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_handle_of_a_placed_file_is_made_again_as_its_span() {
    let live = Live::new("tfs-adopt-placed").await;
    let _ = live.place(vec![fs_at("jobs/1f3a/root")]);
    let (ino, fh) = live
        .on_core(|core| {
            let ino = walk(core, &["jobs", "1f3a", "root", "bin", "other"]);
            let fh = open_cached(core, ino, false).unwrap();
            (ino, fh)
        })
        .await;
    let other = live.bench.pack.content(1).to_vec();
    assert_ne!(other[..100], live.bench.pack.content(0)[..100]);
    let next = live.successor();
    let (whole, middle, tail, past, open, closed) = tokio::task::spawn_blocking(move || {
        assert_eq!(next.read(fh, 0, 10), Err(Errno::Inval));
        let whole = next.read_open(ino, fh, 0, u32::MAX).unwrap();
        let middle = next.read_open(ino, fh, 100, 50).unwrap();
        let tail = next.read_open(ino, fh, 1990, 100).unwrap();
        let past = next.read_open(ino, fh, 2000, 100).unwrap();
        let open = next.open_files();
        next.release(fh);
        (whole, middle, tail, past, open, next.open_files())
    })
    .await
    .unwrap();
    assert_eq!(whole, other);
    assert_eq!(middle, other[100..150]);
    assert_eq!(tail, other[1990..]);
    assert!(past.is_empty());
    assert_eq!((open, closed), (1, 0));
}

/// Asserts that the process that takes the mount over reads a file the process before it opened,
/// under a placement made after the successor's tree store was opened, as soon as its cache takes
/// the write role it was handed: the read is the file's bytes, not `EIO`. The successor reaches
/// its own cache and tree store in process, as the one process of a build node does; its store
/// read the directory at its start, before the placement was made, while the cache was read-only.
/// It would catch a successor that answers such a read from the store as it read it at its start
/// until its loop reads the directory again, which is how the jobs that mapped their input files
/// were killed with SIGBUS (exit 135) at an update.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_opened_before_the_hand_over_under_a_newer_placement_is_read_by_the_successor() {
    let live = Live::in_process_with(
        "tfs-adopt-newer-placement",
        |bench| bench.rig.locked(),
        std::time::Duration::from_secs(30),
    )
    .await;
    let waiting = live.bench.rig.locked();
    let store = Bench::reopen(waiting.clone());
    // Made after the successor's store read the directory, and opened by a job through the mount
    // of the process before it.
    let made = live.place(vec![fs_at("jobs/1f3a/root")]);
    assert!(store.placement(&made.placement).is_none());
    let (ino, fh) = live
        .on_core(|core| {
            let ino = walk(core, &["jobs", "1f3a", "root", "bin", "other"]);
            let fh = open_cached(core, ino, false).unwrap();
            (ino, fh)
        })
        .await;
    let next = live.successor_over((&waiting, &store));
    let holder = live.cache.clone();
    let took = tokio::task::spawn_blocking(move || {
        let (path, fd) = holder.lock_to_hand().unwrap().unwrap();
        let received = Received::of(fd, &path).unwrap();
        holder.hand_writes();
        waiting.take_handed(received).unwrap()
    })
    .await
    .unwrap();
    assert_eq!(took, Tick::Took);
    let read = tokio::task::spawn_blocking(move || next.read_open(ino, fh, 0, u32::MAX))
        .await
        .unwrap();
    assert_eq!(read, Ok(live.bench.pack.content(1).to_vec()));
}

/// Asserts that the handles of the other kinds of member of a placed tree that an earlier process
/// gave out are treated as those of a tree of manifests: the handle of the empty file is made
/// again as an empty open, and that of a symbolic link is `EINVAL`.
#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_handle_of_a_placed_empty_file_or_link_is_as_for_a_manifest_tree() {
    let live = Live::new("tfs-adopt-placed-kinds").await;
    let _ = live.place(vec![fs_at("jobs/1f3a/root")]);
    let (zero, link) = live
        .on_core(|core| {
            (
                walk(core, &["jobs", "1f3a", "root", "zero"]),
                walk(core, &["jobs", "1f3a", "root", "link"]),
            )
        })
        .await;
    let next = live.successor();
    let foreign = handle::make(1, 77);
    let (empty, linked) = tokio::task::spawn_blocking(move || {
        (
            next.read_open(zero, foreign, 0, 10),
            next.read_open(link, foreign + 1, 0, 10),
        )
    })
    .await
    .unwrap();
    assert_eq!(empty, Ok(Vec::new()));
    assert_eq!(linked, Err(Errno::Inval));
}

/// Asserts that a read of a handle the process before gave out, of a tree that is gone since (no
/// manifest of it in the cache or upstream), is `EIO` said on stderr, never `ENOENT`; while an
/// open of the same inode, which may say the file is not there, is still `ENOENT`.
#[test]
fn a_read_of_an_earlier_processs_handle_whose_tree_is_gone_is_an_io_error_said() {
    use crate::server::treefs::testing::{Logged, logged};
    let rig = rig("tfs-adopt-gone");
    let fh = open_cached(&rig.core, header(), false).unwrap();
    assert!(rig.core.detach_tree(1).is_empty());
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
    assert_eq!(next.read_open(header(), fh, 0, 6), Err(Errno::Io));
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
