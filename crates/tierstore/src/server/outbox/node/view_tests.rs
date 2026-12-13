//! What an outbox shows of itself: the kept records and their drop, the losses named, the view of
//! the records not passed, the counts of the metrics, and the records the replay found.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use tierstore_journal::fake::MemFs;
use tierstore_limits::Manager;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::super::{Outbox, OutboxSettings, Replayed, Through};
use super::{LostRecord, LostWhy, View};
use crate::outbox_copier::{DropError, Failure, Kept, KeptRecord, Scope, Seq};
use crate::server::local_cache::testing::wait_until;
use crate::server::ops::ack::AckLevel;
use crate::server::outbox::LaneError;
use crate::server::outbox::files::{LaneFiles, LaneName};
use crate::server::outbox::format::Outcome;
use crate::server::outbox::node_tests::{behind, settings, slot};
use crate::server::outbox::replay_tests::{raw_fields, raw_record};
use crate::server::treefs::testing::{Logged, logged};
use crate::{Backend, Error, FaultyBackend, MemoryBackend, Op, TestClock, TokioSleeper};

/// The files, the upstream and the clock of an outbox that is opened again over the same files.
struct Rig {
    fs: MemFs<LaneName>,
    memory: Arc<MemoryBackend>,
    faulty: Arc<FaultyBackend>,
    clock: Arc<TestClock>,
}

impl Rig {
    fn new() -> Self {
        let memory = Arc::new(MemoryBackend::new());
        Self {
            fs: MemFs::default(),
            faulty: Arc::new(FaultyBackend::new(memory.clone())),
            memory,
            clock: Arc::new(TestClock::new()),
        }
    }

    /// The outbox over the files, with the settings the tests use and the changes `change` makes.
    fn open(&self, change: impl FnOnce(&mut OutboxSettings)) -> Arc<Outbox> {
        Arc::new(self.try_open(change).unwrap())
    }

    fn try_open(&self, change: impl FnOnce(&mut OutboxSettings)) -> Result<Outbox, LaneError> {
        let mut settings = settings();
        change(&mut settings);
        let upstream: Arc<dyn Backend> = self.faulty.clone();
        Outbox::open(
            Arc::new(self.fs.clone()),
            &settings,
            upstream,
            self.clock.clone(),
            Arc::new(TokioSleeper),
            Manager::unlimited(),
        )
    }
}

/// The loop of an outbox, until it is stopped.
struct Running {
    halt: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Running {
    fn start(outbox: &Arc<Outbox>) -> Self {
        let halt = Arc::new(Notify::new());
        let task = tokio::spawn({
            let (outbox, halt) = (Arc::clone(outbox), Arc::clone(&halt));
            async move { outbox.run(&halt).await }
        });
        Self { halt, task }
    }

    async fn stop(self) {
        self.halt.notify_one();
        self.task.await.unwrap();
    }
}

/// Writes a put of `key` behind, create-only or plain.
async fn write(outbox: &Outbox, key: &str, bytes: &'static [u8], create_only: bool) {
    let body = stream::iter([Ok(Bytes::from_static(bytes))]).boxed();
    let slot = slot(outbox, key);
    let behind = behind();
    let put = outbox.put(slot, &behind, key, create_only, None, body);
    put.await.unwrap();
}

fn bytes(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

fn lost(seq: u64, key: &str, why: LostWhy) -> LostRecord {
    LostRecord {
        seq,
        key: key.to_owned(),
        why,
    }
}

/// A create-only put of `wb/k` whose key holds other bytes upstream is kept as a conflict: the
/// outbox lists it, a barrier behind it gives up as kept, and the operator's drop makes it lost
/// `dropped`: named in the log, counted, out of the index and the copier, and the floor moves past
/// it. The drop counts no record passed. Catches a drop that leaves the record held in the index or
/// the floor.
#[tokio::test]
async fn a_conflict_is_listed_and_dropped_by_the_operator_and_counts_lost() {
    let rig = Rig::new();
    rig.memory.put("wb/k", bytes("theirs")).await.unwrap();
    let outbox = rig.open(|_| {});
    write(&outbox, "wb/k", b"mine", true).await;
    let running = Running::start(&outbox);
    wait_until("the record is kept", || outbox.kept().len() == 1).await;
    let kept = KeptRecord {
        seq: Seq(1),
        key: "wb/k".to_owned(),
        why: Kept::Conflict,
    };
    assert_eq!(outbox.kept(), vec![kept.clone()]);

    let metrics = outbox.metrics();
    assert_eq!(metrics.kept_records, 1);
    assert_eq!(metrics.unpassed_records, 1);
    assert_eq!(metrics.unpassed_bytes, 4);
    assert_eq!(metrics.failures[Failure::Exists as usize], 1);
    assert_eq!(metrics.lost, [0; 5]);
    let waited = outbox.barrier(&Scope::All, None, outbox.arrived(), Duration::from_secs(1));
    assert!(waited.await.is_err());
    assert_eq!(outbox.metrics().barrier_waits, [0, 0, 1]);

    let log = Logged::default();
    let dropped = {
        let _logging = logged(&log, tracing::Level::ERROR);
        outbox.drop_kept(1)
    };
    assert_eq!(dropped, Ok(kept));
    let line = "tierstore: outbox: record 1 of wb/k is lost: dropped by the operator while kept (its key holds other bytes upstream)";
    assert!(log.text().contains(line), "{}", log.text());
    assert_eq!(outbox.unpassed(), 0);
    assert!(outbox.lookup("wb/k").is_none());
    assert_eq!(outbox.kept(), Vec::new());
    let view = outbox.view(10);
    assert_eq!(view.lost, vec![lost(1, "wb/k", LostWhy::Dropped)]);
    let metrics = outbox.metrics();
    assert_eq!(metrics.lost, [0, 0, 0, 1, 0]);
    assert_eq!(metrics.passed, [0; 4]);
    assert_eq!(metrics.kept_records, 0);
    wait_until("the floor moved past it", || outbox.floor() == 2).await;
    assert_eq!(rig.memory.get("wb/k", None).await.unwrap(), "theirs");
    assert_eq!(outbox.drop_kept(1), Err(DropError::NotHeld));
    running.stop().await;
}

/// A record the upstream refuses with an answer that will not change is kept as a refusal, and
/// the drop names the refusal in the log.
#[tokio::test]
async fn a_refused_record_is_dropped_naming_the_refusal() {
    let rig = Rig::new();
    let denied = Error::Denied("no".to_owned());
    rig.faulty.fail_next_with(Op::Put, denied.clone());
    let outbox = rig.open(|_| {});
    write(&outbox, "wb/r", b"mine", true).await;
    let running = Running::start(&outbox);
    wait_until("the record is kept", || outbox.kept().len() == 1).await;
    let log = Logged::default();
    let dropped = {
        let _logging = logged(&log, tracing::Level::ERROR);
        outbox.drop_kept(1).unwrap()
    };
    assert_eq!(dropped.why, Kept::Refused(denied.clone()));
    let line = format!(
        "tierstore: outbox: record 1 of wb/r is lost: dropped by the operator while kept (the upstream refused it: {denied})"
    );
    assert!(log.text().contains(&line), "{}", log.text());
    assert_eq!(outbox.metrics().failures[Failure::Refused as usize], 1);
    running.stop().await;
}

/// Only a kept record is dropped: a record that waits is refused as not kept and stays held, and a
/// number the outbox holds no record of is refused as not held.
#[tokio::test]
async fn only_a_kept_record_is_dropped() {
    let rig = Rig::new();
    let outbox = rig.open(|_| {});
    write(&outbox, "wb/a", b"a", false).await;
    assert_eq!(outbox.drop_kept(1), Err(DropError::NotKept));
    assert_eq!(outbox.drop_kept(5), Err(DropError::NotHeld));
    assert_eq!(outbox.unpassed(), 1);
    assert_eq!(outbox.view(10).lost, Vec::new());
    assert_eq!(outbox.metrics().lost, [0; 5]);
}

/// A record kept because its body does not read back (a byte of it changed on the disk) is lost
/// `read_back` at the next settling: named in the log, counted, out of the copier and the index,
/// never stored upstream, and its failed attempt counted by its reason.
#[tokio::test]
async fn a_record_whose_body_does_not_read_back_is_lost_at_the_next_settling() {
    let rig = Rig::new();
    let outbox = rig.open(|_| {});
    write(&outbox, "wb/a", b"payload-of-a", false).await;
    let (name, at) = LaneFiles::list(&rig.fs)
        .unwrap()
        .into_iter()
        .find_map(|name| {
            let bytes = rig.fs.current(name)?;
            let at = bytes.windows(12).position(|w| w == b"payload-of-a")?;
            Some((name, at))
        })
        .unwrap();
    rig.fs
        .write_file(name, u64::try_from(at).unwrap(), b"XXXXXXXXXXXX")
        .unwrap();
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::ERROR);
    let running = Running::start(&outbox);
    wait_until("the record is lost", || outbox.lost() == 1).await;
    let text = log.text();
    let line = "tierstore: outbox: record 1 of wb/a is lost: its body does not read back (the read of its body failed: ";
    assert!(text.contains(line), "{text}");
    assert_eq!(
        outbox.view(10).lost,
        vec![lost(1, "wb/a", LostWhy::ReadBack)]
    );
    assert_eq!(outbox.kept(), Vec::new());
    assert_eq!(outbox.unpassed(), 0);
    assert!(outbox.lookup("wb/a").is_none());
    assert!(rig.memory.get("wb/a", None).await.is_err());
    let metrics = outbox.metrics();
    assert_eq!(metrics.lost, [0, 1, 0, 0, 0]);
    assert_eq!(metrics.failures[Failure::ReadBack as usize], 1);
    assert_eq!(metrics.kept_records, 0);
    running.stop().await;
}

/// The view of an outbox with records not passed: their count, the bytes of all their bodies, the
/// age of the oldest, and the oldest `keys` of them by sequence number; an outbox with none shows
/// none.
#[tokio::test]
async fn the_view_names_the_oldest_records_and_counts_all_of_them() {
    let rig = Rig::new();
    let outbox = rig.open(|_| {});
    let empty = View {
        records: 0,
        bytes: 0,
        oldest_ms: None,
        oldest: Vec::new(),
        lost: Vec::new(),
        more_lost: 0,
    };
    assert_eq!(outbox.view(10), empty);
    for (at, key) in [(1_000, "wb/a"), (2_000, "wb/b"), (5_000, "wb/c")] {
        rig.clock.set(at);
        write(&outbox, key, b"12345", false).await;
    }
    rig.clock.set(6_000);
    let view = outbox.view(2);
    let oldest = vec![(1, "wb/a".to_owned()), (2, "wb/b".to_owned())];
    let wanted = View {
        records: 3,
        bytes: 15,
        oldest_ms: Some(5_000),
        oldest,
        ..empty
    };
    assert_eq!(view, wanted);
    assert_eq!(outbox.view(0).oldest, Vec::new());
    assert_eq!(outbox.view(10).oldest.len(), 3);
    assert_eq!(outbox.metrics().oldest_unpassed_ms, Some(5_000));
}

/// Losses the start check names are counted `missing_at_start` and named; those carried from the
/// last report are named and not counted; the view lists the first `keys` of them, and the ledger's
/// own limit (`report_keys`) leaves the rest to the count of those not named, to which the count
/// the last report did not name (here 4) is added; the metrics do not count it.
#[tokio::test]
async fn missing_and_carried_losses_are_named_up_to_the_report_keys() {
    let rig = Rig::new();
    let outbox = rig.open(|settings| settings.report_keys = 3);
    let log = Logged::default();
    {
        let _logging = logged(&log, tracing::Level::ERROR);
        outbox.note_missing(vec![(7, "wb/m".to_owned()), (8, "wb/n".to_owned())]);
    }
    let line = "tierstore: outbox: record 7 of wb/m is lost: the last report lists it and the outbox at start does not have it";
    assert!(log.text().contains(line), "{}", log.text());
    let carried = vec![
        lost(9, "wb/c", LostWhy::SyncFailed),
        lost(10, "wb/d", LostWhy::Dropped),
    ];
    outbox.carry_lost(carried, 4);
    let named = vec![
        lost(7, "wb/m", LostWhy::MissingAtStart),
        lost(8, "wb/n", LostWhy::MissingAtStart),
        lost(9, "wb/c", LostWhy::SyncFailed),
    ];
    let view = outbox.view(10);
    assert_eq!((view.lost.clone(), view.more_lost), (named.clone(), 5));
    assert_eq!(outbox.metrics().lost, [0, 0, 2, 0, 0]);
    let view = outbox.view(2);
    assert_eq!(view.lost, named[..2]);
    assert_eq!(view.more_lost, 6);
}

/// What the replay found, taken once: the floor, and the sequence number of each record found,
/// those kept unread included; an outbox with no `state_prefix` records nothing.
#[tokio::test]
async fn the_replay_is_taken_once_with_its_floor_and_every_sequence_number() {
    let rig = Rig::new();
    let first = rig.open(|_| {});
    write(&first, "wb/a", b"a", false).await;
    write(&first, "wb/b", b"b", false).await;
    drop(first);
    let unread = raw_record(&raw_fields(1, 9, 1), b"body", 6, Outcome::Live);
    rig.fs.write_file(LaneName(10), 0, &unread).unwrap();
    rig.fs.sync_file(LaneName(10)).unwrap();
    rig.fs.sync_names().unwrap();

    let plain = rig.open(|_| {});
    assert_eq!(plain.take_replayed(), None);
    let outbox = rig.open(|settings| settings.state_prefix = Some("state/".to_owned()));
    let wanted = Replayed {
        floor: 0,
        seqs: BTreeSet::from([1, 2, 6]),
    };
    assert_eq!(outbox.take_replayed(), Some(wanted));
    assert_eq!(outbox.take_replayed(), None);
}

/// The counts the metrics read: the answers by level, a write through for `not_open`, and the
/// barriers that passed or gave up at their deadline.
#[tokio::test]
async fn the_metrics_count_answers_writes_through_and_barriers() {
    let rig = Rig::new();
    let outbox = rig.open(|_| {});
    for level in [
        AckLevel::Page,
        AckLevel::Disk,
        AckLevel::Hot,
        AckLevel::Hot,
        AckLevel::Cold,
    ] {
        outbox.acked(level);
    }
    outbox.not_open();
    let metrics = outbox.metrics();
    assert_eq!(metrics.acks, [1, 1, 2, 1]);
    let mut through = [0; Through::ALL.len()];
    through[Through::NotOpen as usize] = 1;
    assert_eq!(metrics.written_through, through);
    assert_eq!(outbox.written_through(Through::NotOpen), 1);

    let arrived = outbox.arrived();
    let passed = outbox.barrier(&Scope::All, None, arrived, Duration::from_secs(1));
    assert_eq!(passed.await, Ok(arrived));
    write(&outbox, "wb/a", b"a", false).await;
    let held = outbox.barrier(&Scope::All, None, outbox.arrived(), Duration::ZERO);
    assert!(held.await.is_err());
    assert_eq!(outbox.metrics().barrier_waits, [1, 1, 0]);
    assert_eq!(outbox.metrics().lane_bytes, lane_bytes(&rig));
}

/// The bytes of the lane files in `rig`.
fn lane_bytes(rig: &Rig) -> u64 {
    let names = LaneFiles::list(&rig.fs).unwrap();
    let lens = names.into_iter().filter_map(|name| rig.fs.current(name));
    lens.map(|bytes| u64::try_from(bytes.len()).unwrap()).sum()
}

/// The time each copy took, from its record's commit to its passing, on the injected clock: a
/// record copied, one found the same upstream, and a delete count; a put cancelled by the delete
/// behind it does not. The records passed are counted by how.
#[tokio::test]
async fn the_copy_times_are_those_of_the_records_that_reached_the_upstream() {
    let rig = Rig::new();
    rig.memory.put("wb/s", bytes("same")).await.unwrap();
    let outbox = rig.open(|_| {});
    rig.clock.set(1_000);
    write(&outbox, "wb/a", b"a", false).await;
    write(&outbox, "wb/s", b"same", true).await;
    write(&outbox, "wb/c", b"c", false).await;
    let behind = behind();
    let deleting = outbox.delete(slot(&outbox, "wb/c"), &behind, "wb/c");
    deleting.await.unwrap();
    rig.clock.set(1_300);
    let running = Running::start(&outbox);
    wait_until("every record passed", || outbox.unpassed() == 0).await;
    let metrics = outbox.metrics();
    assert_eq!(metrics.passed, [1, 1, 1, 1]);
    let mut buckets = [0; 16];
    buckets[6] = 3;
    assert_eq!(metrics.copy.buckets, buckets);
    assert_eq!((metrics.copy.count, metrics.copy.sum_ms), (3, 900));
    assert_eq!(metrics.unpassed_records, 0);
    assert_eq!(metrics.oldest_unpassed_ms, None);
    running.stop().await;
}

/// A lane file cut at a bad record by the replay is counted when the outbox opens, once for each
/// file, and the records before the cut are kept.
#[tokio::test]
async fn a_lane_tail_the_replay_cut_is_counted() {
    let rig = Rig::new();
    let first = rig.open(|_| {});
    write(&first, "wb/a", b"one", false).await;
    drop(first);
    let name = LaneName(1);
    let len = rig.fs.current(name).unwrap().len();
    rig.fs
        .write_file(name, u64::try_from(len).unwrap(), &[0xAB; 40])
        .unwrap();
    let again = rig.open(|_| {});
    assert_eq!(again.metrics().dropped_torn, 1);
    assert_eq!(again.unpassed(), 1);
    assert_eq!(rig.open(|_| {}).metrics().dropped_torn, 1);
}

/// Asserts the words of the reasons a write goes through, in the order of `Through as usize`: the
/// words of the metric's `reason` label, each once.
#[test]
fn the_reasons_a_write_goes_through_have_their_words_in_order() {
    let words: Vec<&str> = Through::ALL.iter().map(|why| why.label()).collect();
    let wanted = [
        "bytes",
        "records",
        "age",
        "sync_failed",
        "not_open",
        "unreadable",
        "unclaimed",
    ];
    assert_eq!(words, wanted);
    for (at, why) in Through::ALL.iter().enumerate() {
        assert_eq!(*why as usize, at);
    }
}

/// Asserts that an outbox gives back what it was opened with for the report: the prefix, the
/// interval, the number of keys, the upstream, the clock, the sleeper and the waits between the
/// attempts of a failed copy.
#[test]
fn the_outbox_gives_back_the_settings_the_report_is_written_with() {
    let rig = Rig::new();
    let outbox = rig.open(|settings| {
        settings.state_prefix = Some("state/".to_owned());
        settings.report_interval = Duration::from_secs(7);
        settings.report_keys = 3;
    });
    assert_eq!(outbox.state_prefix(), Some("state/"));
    assert_eq!(outbox.report_interval(), Duration::from_secs(7));
    assert_eq!(outbox.report_keys(), 3);
    let copier = settings().copier;
    assert_eq!(outbox.retry_waits(), (copier.retry_min, copier.retry_max));
    let _ = (outbox.upstream(), outbox.clock(), outbox.sleeper());
    let bare = rig.open(|_| {});
    assert_eq!(bare.state_prefix(), None);
    assert_eq!(bare.report_interval(), OutboxSettings::REPORT_INTERVAL);
    assert_eq!(bare.report_keys(), OutboxSettings::REPORT_KEYS);
}
