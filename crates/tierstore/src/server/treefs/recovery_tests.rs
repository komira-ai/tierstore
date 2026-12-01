//! A process that takes a connection over, with the kernel's end of `/dev/fuse` played by the
//! test (`fakedev.rs`): no mount, no privilege. The connection was set up by an earlier process,
//! which left its state in the runtime directory.

use std::sync::Arc;
use std::time::Duration;

use tsfuse::abi::{InitFlags, fopen};

use super::config::FsSettings;
use super::fakedev::{self, Message};
use super::fills::Calls;
use super::init_record::{self, Record, RecordError};
use super::ino;
use super::live_testing::{Live, walk};
use super::run::{Prepared, Running};
use super::start::StartError;
use super::testing::{Rig, sample, until};
use crate::server::local_cache::served::Session;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::{FakeDisk, never_expires};
use crate::server::local_cache::{CacheConfig, LocalCache, Tick};
use crate::{Backend, TestClock};

/// The rig and its settings, with the record the process that mounted left.
fn left_behind(name: &str, resend: bool) -> (Rig, FsSettings) {
    let rig = Rig::new(name, sample());
    let record = Record::first(fakedev::outcome(resend), "mount-1".to_owned());
    init_record::write(&rig.runtime, &record).unwrap();
    let settings = rig.settings();
    (rig, settings)
}

/// A process over the connection of `device`.
fn adopt(rig: &Rig, settings: &FsSettings, device: std::os::fd::OwnedFd, resend: bool) -> Running {
    let running = adopt_over(&rig.calls(), settings, device, resend);
    rig.reads(running.core());
    running
}

/// A process over the connection of `device` that calls `calls`.
fn adopt_over(
    calls: &Calls,
    settings: &FsSettings,
    device: std::os::fd::OwnedFd,
    resend: bool,
) -> Running {
    let prepared = Prepared::load(settings).unwrap();
    Running::adopt((settings, calls), prepared, device, (None, resend)).unwrap()
}

/// Asserts that a reply answers the request `unique` with success.
fn answered(message: &Message, unique: u64) {
    assert_eq!((message.unique, message.error), (unique, 0), "{message:?}");
}

/// What a process before left, over a tree that is placed and served: a live core over the bench's
/// small tree placed at `jobs/one` and served from the read path through the mount protocol, whose
/// pack has its one cell present (the files `bin/tool` and `bin/other` are the pack's first two
/// blobs, read through the tree's session), the record of the connection, and the settings and the
/// calls of a process that takes it over.
struct Left {
    settings: FsSettings,
    calls: Calls,
    live: Live,
    _served: Served,
    _session: Arc<Session>,
    /// Last: the cache's work, which the core's requests wait for, runs on it.
    _runtime: tokio::runtime::Runtime,
}

/// The state of [`Left`] over the scratch directories called `name`, whose connection's record is
/// `record`.
fn left_serving(name: &str, record: &Record) -> Left {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (live, served, session) = runtime.block_on(async {
        let live = Live::new(name).await;
        let served = Served::new(&format!("{name}-served"), 1 << 30, 1 << 40);
        assert!(live.cache.serve_trees(served.trees.clone()));
        let digest = live.place_served(&served, &live.bench.list(), "jobs/one");
        let session = served.trees.open(&digest).await.expect("a session");
        (live, served, session)
    });
    if let Some(tree) = session.tree() {
        served.publish_first(tree, live.bench.pack.bytes());
    }
    init_record::write(&live.runtime, record).unwrap();
    Left {
        settings: live.settings(),
        calls: Calls {
            cache: live.cache.clone(),
            trees: Some(live.bench.store.clone()),
            runtime: runtime.handle().clone(),
        },
        live,
        _served: served,
        _session: session,
        _runtime: runtime,
    }
}

impl Left {
    /// The bytes of the pack's blob `blob`: the file of the small tree that is a member of it.
    fn blob(&self, blob: usize) -> Vec<u8> {
        let (_, offset, size) = self.live.bench.pack.blobs[blob].clone();
        let (offset, size) = (offset as usize, size as usize);
        self.live.bench.pack.bytes()[offset..offset + size].to_vec()
    }

    /// The process over the connection of `device`, which takes it over.
    fn adopt(&self, device: std::os::fd::OwnedFd) -> Running {
        adopt_over(&self.calls, &self.settings, device, false)
    }
}

/// The record of a connection that the first process of a mount left: no resend.
fn first_record() -> Record {
    Record::first(fakedev::outcome(false), "mount-1".to_owned())
}

/// Asserts that a process that takes a connection over serves the request that was queued while
/// no one read, with no handshake: the kernel sent `INIT` once and it was not sent again.
#[test]
fn a_takeover_serves_what_was_queued_with_no_handshake() {
    let (rig, settings) = left_behind("tfs-rec-queued", false);
    let (device, kernel) = fakedev::pair();
    kernel.getattr(5, ino::ROOT);
    let running = adopt(&rig, &settings, device, false);
    answered(&kernel.reply(), 5);
    kernel.lookup(6, ino::ROOT, "trees");
    answered(&kernel.reply(), 6);
    drop(running);
}

/// Asserts that a takeover records itself as the next generation, going on with the mount id of the
/// mount, and keeps the outcome of the handshake.
#[test]
fn a_takeover_records_the_next_generation_and_keeps_the_mount_id() {
    let (rig, settings) = left_behind("tfs-rec-generation", false);
    let (device, _kernel) = fakedev::pair();
    let running = adopt(&rig, &settings, device, false);
    let record = init_record::read(&rig.runtime).unwrap();
    assert_eq!(record.generation, 2);
    assert_eq!(record.mount_id, "mount-1");
    assert_eq!(record.outcome, fakedev::outcome(false));
    assert_eq!(running.outcome(), fakedev::outcome(false));
    let (device, _kernel) = fakedev::pair();
    let again = adopt(&rig, &settings, device, false);
    assert_eq!(init_record::read(&rig.runtime).unwrap().generation, 3);
    drop(again);
}

/// Asserts the resend: where the connection was set up with `FUSE_NOTIFY_RESEND` and the takeover
/// follows a crash, the kernel is sent the notification (code 7, the header alone); where the
/// connection was not, or the takeover follows a hand-over, nothing is sent.
#[test]
fn a_takeover_asks_for_the_requests_again_only_where_the_kernel_can_send_them() {
    let (rig, settings) = left_behind("tfs-rec-resend", true);
    let (device, kernel) = fakedev::pair();
    let running = adopt(&rig, &settings, device, true);
    let note = kernel.reply();
    assert_eq!((note.unique, note.error, note.body.len()), (0, 7, 0));
    assert!(running.outcome().flags.contains(InitFlags::HAS_RESEND));
    // A request the kernel sent again carries the resend bit and is answered under its id.
    let again = 9 | (1 << 63);
    kernel.getattr(again, ino::ROOT);
    answered(&kernel.reply(), again);
    drop(running);

    let (device, kernel) = fakedev::pair();
    let after_handover = adopt(&rig, &settings, device, false);
    kernel.assert_silent();
    drop(after_handover);

    let (rig, settings) = left_behind("tfs-rec-no-resend", false);
    let (device, kernel) = fakedev::pair();
    let no_resend = adopt(&rig, &settings, device, true);
    kernel.assert_silent();
    drop(no_resend);
}

/// Asserts that a notification the kernel refuses is only said: the takeover goes on.
#[test]
fn a_refused_resend_is_said_and_the_takeover_goes_on() {
    let (rig, settings) = left_behind("tfs-rec-refused", true);
    let (device, kernel) = fakedev::pair();
    // The kernel's end is gone, so the notification cannot be written.
    drop(kernel);
    let running = adopt(&rig, &settings, device, true);
    assert!(running.resend_failed());
    drop(running);
}

/// Asserts the order of a takeover after a crash: the kernel is asked to send the requests again
/// before any reader starts, so that a request the new readers have taken is not put back and run
/// twice. The first thing the kernel hears is the notification, and a request that was queued is
/// answered once, after it.
#[test]
fn the_kernel_is_asked_to_send_requests_again_before_the_readers_start() {
    let (rig, settings) = left_behind("tfs-rec-resend-first", true);
    let (device, kernel) = fakedev::pair();
    kernel.getattr(5, ino::ROOT);
    let running = adopt(&rig, &settings, device, true);
    let note = kernel.reply();
    assert_eq!((note.unique, note.error), (0, 7));
    answered(&kernel.reply(), 5);
    kernel.assert_silent();
    assert!(!running.resend_failed());
    drop(running);
}

/// Asserts the pause of a hand-over: after `quiesce` no request is read (a request that comes waits
/// for the next reader) and the core is held, so that it detaches no idle tree of the successor's;
/// and `resume` lets the hold go, reads again and answers what waited.
#[test]
fn a_quiesced_process_reads_nothing_and_a_resumed_one_answers_what_waited() {
    let (rig, settings) = left_behind("tfs-rec-quiesce", false);
    let (device, kernel) = fakedev::pair();
    let running = adopt(&rig, &settings, device, false);
    kernel.getattr(1, ino::ROOT);
    answered(&kernel.reply(), 1);
    assert!(!running.core().is_held());
    running.quiesce();
    assert!(running.core().is_held());
    kernel.getattr(2, ino::ROOT);
    kernel.assert_silent();
    running.resume().unwrap();
    assert!(!running.core().is_held());
    answered(&kernel.reply(), 2);
    kernel.getattr(3, ino::ROOT);
    answered(&kernel.reply(), 3);
}

/// Calls its function when dropped: gives the cache its write role back when a test fails, so
/// that the request that waits for it ends.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// The cache of `rig`'s directory and upstream, opened as the binary's is: it takes the lock of its
/// directory, and is read-write while it holds it.
fn locked_cache(rig: &Rig) -> LocalCache {
    let mut config = CacheConfig::new(&rig.cache, 1 << 30, vec![("cas/".to_owned(), true)]);
    never_expires(&mut config);
    let backend: Arc<dyn Backend> = rig.upstream.clone();
    let handle = rig.work.handle();
    let _entered = handle.enter();
    let (disk, clock) = (Arc::new(FakeDisk::new()), Arc::new(TestClock::new()));
    LocalCache::open_locked(config, backend, disk, clock).unwrap()
}

/// Asserts that while a hand-over waits for the announcement of the mount's placements to the
/// node's cache, which the cache does not take while it has no write role (it lost the lock of its
/// directory), the readers still answer: a request the kernel sends once the quiesce waits is
/// answered. Once the cache takes the lock again the announcement is made, the quiesce returns
/// with the core held, reads nothing more, and a resume answers what waited. The announcement is
/// the one the start's own thread sends (`core_of`), over a cache that was read-only before the
/// start, so that one attempt is being sent, and waits for the write role, from the first look.
/// Catches a quiesce that stops the readers before it waits for the announcement, which leaves the
/// mount answering nothing for as long as the cache has no write role.
#[test]
fn the_readers_answer_while_a_hand_over_waits_for_the_announcement() {
    let (rig, mut settings) = left_behind("tfs-rec-quiesce-announce", false);
    // Longer than the test: the announcement ends by the write role coming back, not by its wait.
    settings.fetch_timeout = Duration::from_secs(600);
    let cache = locked_cache(&rig);
    // The cache loses its lock file before the start: read-only until its next tick takes the
    // lock again. The start's thread then finds it so at its one attempt.
    std::fs::remove_file(rig.cache.join(".lock")).unwrap();
    assert_eq!(cache.tick().unwrap(), Tick::Lost);
    let _back = OnDrop(|| {
        let _ = cache.tick();
    });
    let calls = Calls {
        cache: cache.clone(),
        trees: None,
        runtime: rig.work.handle(),
    };
    let (device, kernel) = fakedev::pair();
    let watchers = cache.mode_watchers();
    let running = Arc::new(adopt_over(&calls, &settings, device, false));
    until(|| cache.mode_watchers() > watchers && running.core().announcing());
    let quiescing = Arc::clone(&running);
    let quiesce = std::thread::spawn(move || quiescing.quiesce());
    assert_eq!(
        running.reading_now(),
        Some(true),
        "the readers stopped before the quiesce waited for the announcement"
    );
    kernel.getattr(7, ino::ROOT);
    answered(&kernel.reply(), 7);
    assert!(!quiesce.is_finished());
    assert!(running.core().announcing());
    assert_eq!(cache.tick().unwrap(), Tick::Took);
    quiesce.join().unwrap();
    assert!(running.core().is_held());
    kernel.getattr(8, ino::ROOT);
    kernel.assert_silent();
    running.resume().unwrap();
    answered(&kernel.reply(), 8);
}

/// Asserts that the descriptor and the control socket a hand-over offers are copies of the process's
/// own: the descriptor is the same connection.
#[test]
fn the_offer_of_a_hand_over_is_copies_of_the_connection_and_the_control_socket() {
    let (rig, settings) = left_behind("tfs-rec-share", false);
    let (device, kernel) = fakedev::pair();
    let running = adopt(&rig, &settings, device, false);
    let (copy, listener) = running.share().unwrap();
    assert!(std::os::unix::net::UnixStream::connect(&settings.control_socket).is_ok());
    drop(listener);
    // The process quiesces; a successor serving the copy answers what waits.
    running.quiesce();
    kernel.getattr(4, ino::ROOT);
    let next = adopt(&rig, &settings, copy, false);
    answered(&kernel.reply(), 4);
    drop(next);
    running.give_up();
}

/// Asserts the handles of a process before: a file with bytes of a placed tree, open in it, is read
/// (its first six bytes, then a hundred from offset 2, through the tree's session) and released
/// through the next, which makes the open again from the inode.
#[test]
fn a_file_open_across_a_takeover_is_read_and_released_by_the_next_process() {
    let left = left_serving("tfs-rec-handles", &first_record());
    let tool = left.blob(0);
    let (device, kernel) = fakedev::pair();
    let first = left.adopt(device);
    let header = walk(first.core(), &["jobs", "one", "bin", "tool"]);
    kernel.open(1, header);
    let opened = kernel.reply();
    answered(&opened, 1);
    let fh = opened.handle();
    kernel.read(2, header, (fh, 0, 6));
    let first_read = kernel.reply();
    answered(&first_read, 2);
    assert_eq!(first_read.body, tool[..6]);
    first.quiesce();
    let copy = first.device().unwrap();
    drop(first);

    // The next process knows no such handle; the first read makes the open again.
    let next = left.adopt(copy);
    assert_eq!(next.core().open_files(), 0);
    kernel.read(3, header, (fh, 2, 100));
    let second_read = kernel.reply();
    answered(&second_read, 3);
    assert_eq!(second_read.body, tool[2..102]);
    assert_eq!(next.core().open_files(), 1);
    kernel.release(4, header, fh);
    answered(&kernel.reply(), 4);
    assert_eq!(next.core().open_files(), 0);
}

/// Asserts that what a takeover cannot read is an error that names it, and nothing is served: no
/// record, a table of another layout, a cache that is not there.
#[test]
fn a_takeover_that_cannot_read_the_state_says_what_and_serves_nothing() {
    let rig = Rig::new("tfs-rec-nostate", sample());
    let settings = rig.settings();
    let error = Prepared::load(&settings).err().unwrap();
    assert!(matches!(error, StartError::Record(RecordError::Io { .. })));
    assert!(error.to_string().contains("/init"), "{error}");
    init_record::write(
        &rig.runtime,
        &Record::first(fakedev::outcome(false), "m".to_owned()),
    )
    .unwrap();
    std::fs::write(rig.runtime.join("trees"), b"not a table").unwrap();
    let error = Prepared::load(&settings).err().unwrap();
    assert!(matches!(error, StartError::Table(_)));
    std::fs::remove_file(rig.runtime.join("trees")).unwrap();
    let error = Prepared::load(&settings).err().unwrap();
    assert!(matches!(error, StartError::Table(_)));

    let (rig, settings) = left_behind("tfs-rec-nocache", false);
    let prepared = Prepared::load(&settings).unwrap();
    let (device, _kernel) = fakedev::pair();
    let lost = FsSettings {
        cache_path: rig.dir.path().join("none"),
        ..settings
    };
    let error = Running::adopt((&lost, &rig.calls()), prepared, device, (None, false))
        .err()
        .unwrap();
    assert!(error.to_string().contains("fs.cache_path"), "{error}");
}

/// The record of a connection whose `INIT` an earlier release answered with passthrough.
fn passthrough_record() -> Record {
    let mut with = first_record();
    with.outcome.flags = with.outcome.flags.union(InitFlags::PASSTHROUGH);
    with.outcome.capabilities = with.outcome.capabilities.union(InitFlags::PASSTHROUGH);
    with.outcome.max_stack_depth = 1;
    with
}

/// The flags and the backing id of the answer to an open (`OpenOut`: the handle, then the flags,
/// then the id).
fn open_terms(answer: &Message) -> (u32, i32) {
    let flags = u32::from_ne_bytes(answer.body[8..12].try_into().unwrap());
    let backing = i32::from_ne_bytes(answer.body[12..16].try_into().unwrap());
    (flags, backing)
}

/// Asserts that a process that takes over a connection an earlier release answered with
/// passthrough (the record has the flag, and the file of the ids that release kept, which names the
/// blobs of two files of the placed tree, is in the runtime directory) answers the open of each of
/// those files as a cached open with no backing id; and that it neither reads nor writes that
/// file, which stays as it was at a takeover, a pause, a resume and a leave, and does not stop a
/// takeover where it is a directory that cannot be read.
#[test]
fn a_takeover_of_a_connection_with_passthrough_answers_cached_opens_and_leaves_the_backing_table() {
    let left = left_serving("tfs-rec-backing", &passthrough_record());
    let blobs = &left.live.bench.pack.blobs;
    let table = format!("{} 7 2 exact\n{} 8 1\n", blobs[0].0, blobs[1].0);
    let backing = left.live.runtime.join("backing");
    std::fs::write(&backing, &table).unwrap();
    let file = || std::fs::read_to_string(&backing).unwrap();
    let (device, kernel) = fakedev::pair();
    let running = left.adopt(device);
    let files = [
        ["jobs", "one", "bin", "tool"],
        ["jobs", "one", "bin", "other"],
    ];
    for (unique, names) in (1..).zip(files) {
        let node = walk(running.core(), &names);
        kernel.open(unique, node);
        let opened = kernel.reply();
        answered(&opened, unique);
        assert_eq!(open_terms(&opened), (fopen::KEEP_CACHE, 0), "{names:?}");
    }
    running.quiesce();
    assert_eq!(file(), table);
    running.resume().unwrap();
    assert_eq!(file(), table);
    running.leave();
    assert_eq!(file(), table);

    std::fs::remove_file(&backing).unwrap();
    std::fs::create_dir(&backing).unwrap();
    let (device, kernel) = fakedev::pair();
    kernel.getattr(3, ino::ROOT);
    let again = left.adopt(device);
    answered(&kernel.reply(), 3);
    assert!(backing.is_dir());
    drop(again);
}

/// Asserts that a takeover asks nothing of the mount point: it is the live mount, whose root the
/// kernel does not cache, so a `stat` or a `mkdir` of it is a request to the process that is not
/// serving yet. The mount point here is a path under a file, which every call that looks at it
/// refuses; a takeover that serves the connection never looks.
#[test]
fn a_takeover_never_looks_at_the_mount_point() {
    let (rig, settings) = left_behind("tfs-rec-nomount", false);
    let file = rig.dir.path().join("a-file");
    std::fs::write(&file, "x").unwrap();
    let settings = FsSettings {
        mountpoint: file.join("mnt"),
        ..settings
    };
    let (device, kernel) = fakedev::pair();
    kernel.getattr(5, ino::ROOT);
    let running = adopt(&rig, &settings, device, false);
    answered(&kernel.reply(), 5);
    assert!(!settings.mountpoint.exists());
    assert!(!file.join("mnt").is_dir());
    drop(running);
}
