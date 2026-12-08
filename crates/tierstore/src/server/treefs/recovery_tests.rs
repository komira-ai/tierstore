//! A process that takes a connection over, with the kernel's end of `/dev/fuse` played by the
//! test (`fakedev.rs`): no mount, no privilege. The connection was set up by an earlier process,
//! which left its state in the runtime directory.

use std::sync::Arc;
use std::time::Duration;

use tsfuse::abi::InitFlags;

use super::backing;
use super::config::FsSettings;
use super::fakedev::{self, Message};
use super::fills::Calls;
use super::init_record::{self, Record, RecordError};
use super::ino;
use super::run::{Prepared, Running};
use super::start::StartError;
use super::testing::{Rig, sample, sha, until};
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
    adopt_over(&rig.calls(), settings, device, resend)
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

/// The `FUSE_NOTIFY_INVAL_INODE` of `ino` from `off` (negative: the attributes alone), as the
/// kernel's end gets it.
fn inval(ino: u64, off: i64) -> Message {
    Message {
        unique: 0,
        error: 2,
        body: [ino.to_le_bytes(), off.to_le_bytes(), 0i64.to_le_bytes()].concat(),
    }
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

/// Asserts that while a hand-over waits for the unpin of a detach decided before it, which the
/// node's cache does not take while it has no write role (it lost the lock of its directory), the
/// readers still answer: a request the kernel sends once the quiesce waits is answered. Once the
/// cache takes the lock again the unpin is made, the quiesce returns with the core held, reads
/// nothing more, and a resume answers what waited. Catches a quiesce that stops the readers before
/// it waits for the unpins, which leaves the mount answering nothing for as long as the cache has
/// no write role.
#[test]
fn the_readers_answer_while_a_hand_over_waits_for_an_unpin() {
    let (rig, mut settings) = left_behind("tfs-rec-quiesce-unpin", false);
    // Longer than the test: the unpin ends by the write role coming back, not by its wait.
    settings.fetch_timeout = Duration::from_secs(600);
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let cache = locked_cache(&rig);
    let calls = Calls {
        cache: cache.clone(),
        trees: None,
        runtime: rig.work.handle(),
    };
    let (device, kernel) = fakedev::pair();
    let running = Arc::new(adopt_over(&calls, &settings, device, false));
    let _ = running.core().attach(&root, "run-1").unwrap();
    // The cache loses its lock file: read-only until its next tick takes the lock again.
    std::fs::remove_file(rig.cache.join(".lock")).unwrap();
    assert_eq!(cache.tick().unwrap(), Tick::Lost);
    let _back = OnDrop(|| {
        let _ = cache.tick();
    });
    let watchers = cache.mode_watchers();
    let detaching = Arc::clone(&running);
    let detach = std::thread::spawn(move || detaching.core().detach("run-1"));
    until(|| cache.mode_watchers() > watchers);
    let quiescing = Arc::clone(&running);
    let quiesce = std::thread::spawn(move || quiescing.quiesce());
    // The quiesce waits for the unpin.
    until(|| running.core().freeing_awaited());
    assert_eq!(
        running.reading_now(),
        Some(true),
        "the readers stopped before the quiesce waited for the unpin"
    );
    kernel.getattr(7, ino::ROOT);
    answered(&kernel.reply(), 7);
    assert!(!quiesce.is_finished());
    assert_eq!(cache.tick().unwrap(), Tick::Took);
    quiesce.join().unwrap();
    assert!(detach.join().unwrap().is_some());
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

/// Asserts the handles of a process before: a file open in it is read and released through the
/// next, which makes the open again from the inode and has the kernel drop what it kept of the
/// file; and that the first open of a file in a process has the kernel drop its attributes.
#[test]
fn a_file_open_across_a_takeover_is_read_and_released_by_the_next_process() {
    let (rig, settings) = left_behind("tfs-rec-handles", false);
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let (device, kernel) = fakedev::pair();
    let first = adopt(&rig, &settings, device, false);
    let _ = first.core().attach(&root, "run-1").unwrap();
    let header = ino::of(1, 7);
    kernel.open(1, header);
    // The first open of the file in the process: the kernel is told to drop its attributes
    // first, inline (`pages.rs`).
    assert_eq!(kernel.reply(), inval(header, -1));
    let opened = kernel.reply();
    answered(&opened, 1);
    let fh = opened.handle();
    kernel.read(2, header, (fh, 0, 6));
    let first_read = kernel.reply();
    assert_eq!(first_read.body, b"int a;");
    first.quiesce();
    let copy = first.device().unwrap();
    drop(first);

    // The next process knows no such handle; the first read makes the open again.
    let next = adopt(&rig, &settings, copy, false);
    assert_eq!(next.core().open_files(), 0);
    kernel.read(3, header, (fh, 2, 100));
    // The open made again drops what the kernel kept of the file from the process before, from
    // a thread of its own: its notification comes before or after the reply.
    let (mut told, mut second_read) = (kernel.reply(), kernel.reply());
    if told.unique != 0 {
        std::mem::swap(&mut told, &mut second_read);
    }
    assert_eq!(told, inval(header, 0));
    answered(&second_read, 3);
    assert_eq!(second_read.body, b"t a;");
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

/// Writes the record of a connection whose `INIT` an earlier release answered with passthrough,
/// and the file of the ids it kept.
fn with_passthrough(rig: &Rig, table: &str) {
    let mut with = Record::first(fakedev::outcome(false), "mount-1".to_owned());
    with.outcome.flags = with.outcome.flags.union(InitFlags::PASSTHROUGH);
    with.outcome.capabilities = with.outcome.capabilities.union(InitFlags::PASSTHROUGH);
    with.outcome.max_stack_depth = 1;
    init_record::write(&rig.runtime, &with).unwrap();
    std::fs::write(rig.runtime.join(backing::FILE), table).unwrap();
}

/// Asserts that the backing ids an earlier release kept are adopted where the connection has
/// passthrough, the file written again with no count marked exact; and that where the connection
/// has none they are not, and the file is left as it is.
#[test]
fn the_backing_ids_of_an_earlier_release_are_adopted_where_the_connection_has_passthrough() {
    let (rig, settings) = left_behind("tfs-rec-backing", false);
    let table = format!("{} 7 2 exact\n{} 8 1\n", sha(b"tool bytes"), sha(b"int a;"));
    std::fs::write(rig.runtime.join(backing::FILE), &table).unwrap();
    let (device, _kernel) = fakedev::pair();
    let plain = adopt(&rig, &settings, device, false);
    assert_eq!(plain.core().adopted_ids(), 0);
    assert_eq!(
        std::fs::read_to_string(rig.runtime.join(backing::FILE)).unwrap(),
        table
    );
    drop(plain);

    with_passthrough(&rig, &table);
    let (device, _kernel) = fakedev::pair();
    let backed = adopt(&rig, &settings, device, false);
    assert_eq!(backed.core().adopted_ids(), 2);
    let kept = std::fs::read_to_string(rig.runtime.join(backing::FILE)).unwrap();
    let mut want = [
        format!("{} 7 2\n", sha(b"tool bytes")),
        format!("{} 8 1\n", sha(b"int a;")),
    ];
    want.sort();
    assert_eq!(kept, want.concat());
}

/// Asserts that a process that serves adopted ids writes the file of them at no pause, resume or
/// leave, and keeps the ids through a hand-over that does not complete: the ids are the
/// connection's, and the file is the one the next process reads.
#[test]
fn a_pause_a_resume_and_a_leave_write_no_backing_table_and_keep_the_ids() {
    let (rig, settings) = left_behind("tfs-rec-leave", false);
    let table = format!("{} 7 2\n", sha(b"tool bytes"));
    with_passthrough(&rig, &table);
    let (device, _kernel) = fakedev::pair();
    let running = adopt(&rig, &settings, device, false);
    let file = || std::fs::read_to_string(rig.runtime.join(backing::FILE)).unwrap();
    running.quiesce();
    assert_eq!(file(), table);
    running.resume().unwrap();
    assert_eq!(file(), table);
    assert_eq!(running.core().adopted_ids(), 1);
    running.leave();
    assert_eq!(file(), table);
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
