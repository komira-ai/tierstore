//! The node's report: when it is written, what it names, how a restart reads it, and what it does
//! when the upstream fails. The loop runs on an outbox whose sleeper a test steps: the loop asks
//! for a wait, the test looks at the upstream, and lets the wait end.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{FutureExt as _, StreamExt as _, stream};
use serde_json::{Value, json};
use tierstore_journal::fake::MemFs;
use tierstore_limits::Manager;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;

use super::files::{LaneFiles, LaneName};
use super::format::Level;
use super::node::{Behind, LostWhy, Outbox, OutboxSettings};
use super::node_id::NodeId;
use super::node_tests::{behind, settings, slot};
use super::report::{key_of, report, reports_of};
use super::testing::HeldSyncs;
use crate::server::local_cache::testing::wait_until;
use crate::server::treefs::testing::{Logged, logged};
use crate::{Backend, FaultyBackend, MemoryBackend, Op, Sleeper, TestClock};

/// The `state_prefix` the outboxes of these tests report under.
const STATE: &str = "state/";

/// The default `report_interval`.
const INTERVAL: Duration = Duration::from_secs(10);

/// A sleeper whose waits a test ends: it writes down each wait it is asked for and waits for the
/// test to let it go.
struct Stepped {
    asked: mpsc::UnboundedSender<Duration>,
    go: Semaphore,
}

#[async_trait]
impl Sleeper for Stepped {
    async fn sleep(&self, duration: Duration) {
        let _ = self.asked.send(duration);
        let _ = self.go.acquire().await.map(|permit| permit.forget());
    }
}

/// The test's end of a [`Stepped`] sleeper.
struct Steps {
    sleeper: Arc<Stepped>,
    asked: mpsc::UnboundedReceiver<Duration>,
}

impl Steps {
    fn new() -> Self {
        let (asked, waits) = mpsc::unbounded_channel();
        let go = Semaphore::new(0);
        Self {
            sleeper: Arc::new(Stepped { asked, go }),
            asked: waits,
        }
    }

    /// Returns the length of the wait the loop is now in, once it is in one: what it had to do
    /// before it is done.
    async fn reached(&mut self) -> Duration {
        self.asked.recv().await.unwrap()
    }

    /// Ends the wait the loop is in.
    fn go(&self) {
        self.sleeper.go.add_permits(1);
    }
}

/// The files, the upstream and the clock of the outboxes of one test.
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

    /// This rig's upstream and clock over the files `fs`: a node whose disk was replaced by an
    /// older copy of it, which holds the node's id (written at its first start, before any lane
    /// file) and none of the lane files.
    fn over(&self, fs: MemFs<LaneName>) -> Self {
        self.keep_id_in(&fs);
        Self {
            fs,
            memory: self.memory.clone(),
            faulty: self.faulty.clone(),
            clock: self.clock.clone(),
        }
    }

    /// The outbox over the files, reporting under [`STATE`], as `change` alters its settings.
    fn open(&self, change: impl FnOnce(&mut OutboxSettings)) -> (Arc<Outbox>, Steps) {
        self.open_over(Arc::new(self.fs.clone()), change)
    }

    /// The same over other files.
    fn open_over(
        &self,
        files: Arc<dyn LaneFiles>,
        change: impl FnOnce(&mut OutboxSettings),
    ) -> (Arc<Outbox>, Steps) {
        self.keep_id_in(files.as_ref());
        let mut settings = settings();
        settings.state_prefix = Some(STATE.to_owned());
        change(&mut settings);
        let steps = Steps::new();
        let upstream: Arc<dyn Backend> = self.faulty.clone();
        let outbox = Outbox::open(
            files,
            &settings,
            upstream,
            self.clock.clone(),
            steps.sleeper.clone(),
            Manager::unlimited(),
        )
        .unwrap();
        (Arc::new(outbox), steps)
    }

    /// Writes this rig's node id into `files` if they hold none: every outbox of the rig is the
    /// same node, whichever files it is opened over.
    fn keep_id_in(&self, files: &dyn LaneFiles) {
        if files.read_node().unwrap().is_none() {
            let id = NodeId::kept_in(&self.fs).unwrap();
            files.write_node(format!("{id}\n").as_bytes()).unwrap();
        }
    }

    /// The prefix of the keys of the reports of the node: under the id its outbox directory keeps
    /// (made here if the outbox has not been opened yet, and read by the outbox when it is).
    fn reports(&self) -> String {
        let node = NodeId::kept_in(&self.fs).unwrap();
        reports_of(STATE, node.as_str())
    }

    /// The numbers of the reports the upstream holds, in order.
    async fn numbers(&self) -> Vec<u64> {
        let prefix = self.reports();
        let listed = self.memory.list(&prefix).await.unwrap();
        let key = |at: &str| at.rsplit('/').next().unwrap().parse().unwrap();
        listed.iter().map(|listed| key(&listed.key)).collect()
    }

    /// The report number `n`, as JSON.
    async fn read(&self, n: u64) -> Value {
        let bytes = self.memory.get(&key_of(&self.reports(), n), None).await;
        serde_json::from_slice(&bytes.unwrap()).unwrap()
    }

    /// Puts `body` as the report number `n`.
    async fn put(&self, n: u64, body: &Value) {
        let key = key_of(&self.reports(), n);
        let body = Bytes::from(body.to_string());
        self.memory.put(&key, body).await.unwrap();
    }
}

/// What a report shows, as the JSON the loop writes.
#[derive(Default)]
struct Shown {
    n: u64,
    time_ms: u64,
    bytes: u64,
    age: Option<u64>,
    oldest: Vec<(u64, &'static str)>,
    more_unpassed: u64,
    lost: Vec<(u64, &'static str, &'static str)>,
    more_lost: u64,
}

impl Shown {
    fn value(&self) -> Value {
        let listed = u64::try_from(self.oldest.len()).unwrap();
        let records = listed + self.more_unpassed;
        json!({
            "format": 1,
            "n": self.n,
            "time_ms": self.time_ms,
            "unpassed": {"records": records, "bytes": self.bytes, "oldest_age_ms": self.age},
            "oldest": self.oldest.iter().map(|(seq, key)| json!({"seq": seq, "key": key})).collect::<Vec<_>>(),
            "more_unpassed": self.more_unpassed,
            "lost": self.lost.iter().map(|(seq, key, why)| json!({"seq": seq, "key": key, "why": why})).collect::<Vec<_>>(),
            "more_lost": self.more_lost,
        })
    }
}

/// The loop of the report of `outbox`, running until the test stops it.
fn start(outbox: &Arc<Outbox>) -> JoinHandle<()> {
    let outbox = Arc::clone(outbox);
    tokio::spawn(async move { report(&outbox).await })
}

async fn stop(task: JoinHandle<()>) {
    task.abort();
    let _ = task.await;
}

/// Writes a put of `key` behind at `behind`.
async fn put_as(outbox: &Outbox, behind: &Behind, key: &str, bytes: &'static str) {
    let body = stream::iter([Ok(Bytes::from_static(bytes.as_bytes()))]).boxed();
    let slot = slot(outbox, key);
    outbox
        .put(slot, behind, key, false, None, body)
        .await
        .unwrap();
}

/// Writes a put of `key` behind, as a `disk` write.
async fn put(outbox: &Outbox, key: &str, bytes: &'static str) {
    put_as(outbox, &behind(), key, bytes).await;
}

/// The report is written at the start, and not written again while what it shows does not change,
/// whatever the time does; it is written again after the next wait once a record is committed, as
/// the report of the next number with the clock's time and the age of the oldest record, and the
/// report before it is deleted. The waits are `report_interval`.
#[tokio::test]
async fn a_report_is_written_at_the_start_and_when_what_it_shows_changes() {
    let rig = Rig::new();
    rig.clock.set(5_000);
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);

    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [1]);
    let first = Shown {
        n: 1,
        time_ms: 5_000,
        bytes: 3,
        age: Some(0),
        oldest: vec![(1, "wb/a")],
        ..Shown::default()
    };
    assert_eq!(rig.read(1).await, first.value());

    rig.clock.advance(10_000);
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [1], "only the time moved");
    assert_eq!(rig.read(1).await, first.value());

    put(&outbox, "wb/b", "de").await;
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [2], "the report before is deleted");
    let second = Shown {
        n: 2,
        time_ms: 15_000,
        bytes: 5,
        age: Some(10_000),
        oldest: vec![(1, "wb/a"), (2, "wb/b")],
        ..Shown::default()
    };
    assert_eq!(rig.read(2).await, second.value());
    stop(task).await;
}

/// The records that pass are no longer in the report: after the copier sent the record and the
/// outbox settled it, the next report shows none not passed.
#[tokio::test]
async fn a_report_is_written_when_the_records_pass() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.read(1).await["unpassed"]["records"], 1);

    let copying = tokio::spawn({
        let outbox = Arc::clone(&outbox);
        async move { outbox.copier().run().await }
    });
    wait_until("the record is copied", || {
        outbox.copier().counts().created == 1
    })
    .await;
    outbox.settle().await;
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [2]);
    assert_eq!(
        rig.read(2).await,
        Shown {
            n: 2,
            ..Shown::default()
        }
        .value()
    );
    stop(copying).await;
    stop(task).await;
}

/// A node that starts with the reports of an earlier run goes on at the next number, and a start
/// whose outbox shows what the last report did writes nothing until it changes: the report of the
/// first run is the only one until a record is committed, and is then deleted by the report that
/// follows it.
#[tokio::test]
async fn the_numbers_go_on_after_a_restart() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    stop(task).await;
    assert_eq!(rig.numbers().await, [1]);

    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [1], "nothing changed");
    put(&outbox, "wb/b", "de").await;
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [2]);
    assert_eq!(
        rig.read(2).await["oldest"],
        json!([
            {"seq": 1, "key": "wb/a"},
            {"seq": 2, "key": "wb/b"},
        ])
    );
    assert_eq!(outbox.metrics().lost, [0; 5]);
    stop(task).await;
}

/// A node that comes back with an outbox that lacks the records its last report lists (a disk
/// restored from an older copy: the lane files are not there) finds them
/// missing at its start: each is named in the log, counted `missing_at_start`, and the next report
/// lists them as lost, with no record not passed.
#[tokio::test]
async fn a_node_back_with_an_empty_outbox_reports_what_it_lost() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    put(&outbox, "wb/b", "de").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    stop(task).await;
    assert_eq!(rig.numbers().await, [1]);

    let back = rig.over(MemFs::default());
    let (outbox, mut steps) = back.open(|_| {});
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::ERROR);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);

    let text = log.text();
    for (seq, key) in [(1, "wb/a"), (2, "wb/b")] {
        let line = format!(
            "tierstore: outbox: record {seq} of {key} is lost: the last report lists it and the outbox at start does not have it"
        );
        assert!(text.contains(&line), "{key}: {text}");
    }
    assert_eq!(outbox.metrics().lost, [0, 0, 2, 0, 0]);
    assert_eq!(back.numbers().await, [2]);
    let lost = Shown {
        n: 2,
        lost: vec![
            (1, "wb/a", "missing_at_start"),
            (2, "wb/b", "missing_at_start"),
        ],
        ..Shown::default()
    };
    assert_eq!(back.read(2).await, lost.value());
    stop(task).await;
}

/// A node that starts again after it reported losses names them again in its reports without
/// counting them again, and writes nothing while they are all that changed since: the losses of
/// the last report are in its view with the reason they had, its count of the losses of this run
/// is none, and no report is written.
#[tokio::test]
async fn a_restart_names_the_losses_of_the_last_report_again_without_counting_them() {
    let rig = Rig::new();
    let lost = Shown {
        n: 4,
        lost: vec![(1, "wb/a", "dropped"), (2, "wb/b", "sync_failed")],
        ..Shown::default()
    };
    rig.put(4, &lost.value()).await;
    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);

    assert_eq!(outbox.metrics().lost, [0; 5]);
    let view = outbox.view(10);
    let named: Vec<_> = view
        .lost
        .iter()
        .map(|it| (it.seq, it.key.as_str(), it.why))
        .collect();
    assert_eq!(
        named,
        [
            (1, "wb/a", LostWhy::Dropped),
            (2, "wb/b", LostWhy::SyncFailed)
        ]
    );
    assert_eq!(rig.numbers().await, [4], "the report is what it was");
    stop(task).await;
}

/// A record the last report lists whose number is below the floor of the replay is not missing: the
/// record had passed, and the floor moved on, between that report and the stop. No loss is named,
/// and the report that follows shows no record.
#[tokio::test]
async fn a_record_that_passed_since_the_last_report_is_not_missing() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    stop(task).await;
    let copying = tokio::spawn({
        let outbox = Arc::clone(&outbox);
        async move { outbox.copier().run().await }
    });
    wait_until("the record is copied", || {
        outbox.copier().counts().created == 1
    })
    .await;
    outbox.settle().await;
    stop(copying).await;
    assert_eq!(outbox.floor(), 2);

    let (outbox, mut steps) = rig.open(|_| {});
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::ERROR);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(log.text(), "");
    assert_eq!(outbox.metrics().lost, [0; 5]);
    assert_eq!(rig.numbers().await, [2]);
    assert_eq!(
        rig.read(2).await,
        Shown {
            n: 2,
            ..Shown::default()
        }
        .value()
    );
    stop(task).await;
}

/// The start check is made once: with the replay already taken, nothing is compared with the last
/// report, and no record of it is counted lost.
#[tokio::test]
async fn a_start_checked_before_is_not_checked_again() {
    let rig = Rig::new();
    let listed = Shown {
        n: 1,
        oldest: vec![(7, "wb/x")],
        bytes: 1,
        ..Shown::default()
    };
    rig.put(1, &listed.value()).await;
    let (outbox, mut steps) = rig.open(|_| {});
    assert!(outbox.take_replayed().is_some());
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(outbox.metrics().lost, [0; 5]);
    assert_eq!(rig.numbers().await, [2]);
    stop(task).await;
}

/// The fields a later release put in its reports are kept: a last report with a field this release
/// does not know, at the top level, is read, and the report that follows has the field, as it
/// was, with the fields this release writes.
#[tokio::test]
async fn the_fields_of_a_later_release_are_carried_into_the_next_report() {
    let rig = Rig::new();
    let mut later = Shown {
        n: 7,
        ..Shown::default()
    }
    .value();
    later["claims"] = json!({"generation": 3, "prefixes": ["wb/"]});
    later["format_note"] = json!("from a later release");
    rig.put(7, &later).await;
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);

    assert_eq!(rig.numbers().await, [8]);
    let report = rig.read(8).await;
    assert_eq!(report["claims"], later["claims"]);
    assert_eq!(report["format_note"], later["format_note"]);
    assert_eq!(report["oldest"], json!([{"seq": 1, "key": "wb/a"}]));
    stop(task).await;
}

/// A report that cannot be put is put at the next wait, under the same number: nothing is
/// written at the first tick, the failure is logged with its number, and the next tick writes the
/// report number 1.
#[tokio::test]
async fn a_report_that_fails_to_write_is_written_at_a_later_tick() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    rig.faulty.fail_next(Op::Put, 1);
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::WARN);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, Vec::<u64>::new());
    assert_eq!(
        log.text(),
        "tierstore: outbox: the report number 1 is not written yet: backend unavailable: Put failed on purpose\n"
    );
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [1]);
    stop(task).await;
}

/// An upstream that fails the read of the last report is asked again after the copier's retry
/// wait, and no report is written until it answers: two failed listings make two waits of the
/// copier's minimum, with no put in between, and the report is written after the third listing.
#[tokio::test]
async fn an_upstream_that_fails_the_first_read_is_retried_before_any_report_is_written() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    rig.faulty.fail_next(Op::List, 2);
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::WARN);
    let task = start(&outbox);

    let wait = Duration::from_millis(1);
    assert_eq!(steps.reached().await, wait);
    assert_eq!(rig.faulty.calls(Op::Put), 0);
    steps.go();
    assert_eq!(steps.reached().await, wait);
    assert_eq!(rig.faulty.calls(Op::Put), 0);
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.faulty.calls(Op::Put), 1);
    assert_eq!(rig.numbers().await, [1]);
    let line = format!(
        "tierstore: outbox: the last report under {} is not read yet: backend unavailable: List failed on purpose\n",
        rig.reports()
    );
    assert_eq!(log.text(), format!("{line}{line}"));
    stop(task).await;
}

/// The same for the get of the report the listing found: it is read again, and the report it holds
/// is compared with the outbox as it is, so none is written when nothing changed.
#[tokio::test]
async fn a_failed_get_of_the_last_report_is_retried() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    stop(task).await;

    let (outbox, mut steps) = rig.open(|_| {});
    rig.faulty.fail_next(Op::Get, 1);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, Duration::from_millis(1));
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.faulty.calls(Op::Get), 2);
    assert_eq!(rig.numbers().await, [1]);
    stop(task).await;
}

/// A last report that does not read as a report is logged, with the error, and passed: the next
/// report is written under the next number and the one that did not read is deleted.
#[tokio::test]
async fn a_last_report_that_does_not_read_is_logged_and_replaced() {
    let rig = Rig::new();
    let key = key_of(&rig.reports(), 4);
    rig.memory.put(&key, Bytes::new()).await.unwrap();
    let (outbox, mut steps) = rig.open(|_| {});
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::ERROR);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);

    let error = serde_json::from_slice::<Value>(b"").unwrap_err();
    assert_eq!(
        log.text(),
        format!(
            "tierstore: outbox: the last report, number 4, does not read ({error}): what it lists is not checked against the start\n"
        )
    );
    assert_eq!(rig.numbers().await, [5]);
    stop(task).await;
}

/// A key under the reports' prefix that is not a report number (not 20 digits, a letter among
/// them, or a number too large) is not taken for the last report, and is left where it is.
#[tokio::test]
async fn a_key_that_is_not_a_report_number_is_not_the_last_report() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    stop(task).await;
    let prefix = rig.reports();
    let strays = ["latest", "0000000000000000000x", "99999999999999999999"];
    for stray in strays {
        let key = format!("{prefix}{stray}");
        rig.memory
            .put(&key, Bytes::from_static(b"x"))
            .await
            .unwrap();
    }

    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    let listed = rig.memory.list(&prefix).await.unwrap();
    let keys: Vec<_> = listed.iter().map(|listed| listed.key.clone()).collect();
    let expected = [
        key_of(&prefix, 2),
        format!("{prefix}0000000000000000000x"),
        format!("{prefix}99999999999999999999"),
        format!("{prefix}latest"),
    ];
    assert_eq!(keys, expected);
    stop(task).await;
}

/// A delete of the report before that fails leaves it and is logged by key; the report after it
/// deletes its own predecessor.
#[tokio::test]
async fn a_report_that_cannot_be_deleted_is_left_and_logged() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::WARN);
    rig.faulty.fail_next(Op::Delete, 1);
    put(&outbox, "wb/a", "abc").await;
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [1, 2]);
    assert_eq!(
        log.text(),
        format!(
            "tierstore: outbox: the report {} before the last one is not deleted: backend unavailable: Delete failed on purpose\n",
            key_of(&rig.reports(), 1)
        )
    );
    put(&outbox, "wb/b", "de").await;
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [1, 3]);
    stop(task).await;
}

/// A report whose number another writer took (the put is refused as existing) is not written
/// over: the loop goes on at the next number at the next tick; once its own has landed it deletes
/// the report it wrote before (number 1), and leaves the one it found taken.
#[tokio::test]
async fn a_taken_number_is_passed_at_the_next_tick() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    rig.memory
        .put(&key_of(&rig.reports(), 2), Bytes::from_static(b"theirs"))
        .await
        .unwrap();
    put(&outbox, "wb/a", "abc").await;
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(
        rig.numbers().await,
        [1, 2],
        "the report of another is not replaced"
    );
    assert_eq!(
        rig.memory
            .get(&key_of(&rig.reports(), 2), None)
            .await
            .unwrap(),
        "theirs"
    );
    steps.go();
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(
        rig.numbers().await,
        [2, 3],
        "our report before is deleted, the taken one is left"
    );
    assert_eq!(
        rig.read(3).await["oldest"],
        json!([{"seq": 1, "key": "wb/a"}])
    );
    stop(task).await;
}

/// A reason in a last report that this release does not know is left out of the losses named
/// again, and logged with its record; the reasons it knows are named. The record of the unknown
/// reason, and the losses the last report did not list (`more_lost`), are carried as a count: the
/// view, and so every report after, shows them in `more_lost`, and the metrics do not count them.
#[tokio::test]
async fn a_loss_of_a_reason_a_later_release_has_is_logged_and_not_named_again() {
    let rig = Rig::new();
    let last = Shown {
        n: 1,
        lost: vec![
            (3, "wb/c", "cut_by_a_later_release"),
            (4, "wb/d", "dropped"),
        ],
        more_lost: 6,
        ..Shown::default()
    };
    rig.put(1, &last.value()).await;
    let (outbox, mut steps) = rig.open(|_| {});
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::WARN);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(
        log.text(),
        "tierstore: outbox: the last report names record 3 of wb/c lost for \"cut_by_a_later_release\", which this release does not know: it is counted among the losses not named\n"
    );
    let named = outbox.view(10).lost;
    assert_eq!(named.len(), 1);
    assert_eq!((named[0].seq, named[0].why), (4, LostWhy::Dropped));
    assert_eq!(outbox.view(10).more_lost, 1 + 6);
    assert_eq!(outbox.metrics().lost, [0; 5]);
    stop(task).await;
}

/// A failed sync whose records do not read back: the report names them by key, with the reason
/// `sync_failed`, beside the record that stays.
#[tokio::test]
async fn a_failed_sync_names_the_records_it_lost_in_the_report() {
    let held = Arc::new(HeldSyncs::new(MemFs::<LaneName>::default()));
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open_over(held.clone(), |settings| {
        settings.lanes.lane_bytes = 1 << 20;
    });
    put(&outbox, "wb/z", "synced").await;
    let page = Behind {
        level: Level::Page,
        ..behind()
    };
    put_as(&outbox, &page, "wb/a", "in the page cache").await;
    held.drop_pages_at_next_sync();
    let body = stream::iter([Ok(Bytes::from_static(b"to be synced"))]).boxed();
    let slot = slot(&outbox, "wb/b");
    let failed = outbox.put(slot, &behind(), "wb/b", false, None, body).await;
    assert!(failed.is_err(), "{failed:?}");

    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    let shown = Shown {
        n: 1,
        bytes: 6,
        age: Some(0),
        oldest: vec![(1, "wb/z")],
        lost: vec![(2, "wb/a", "sync_failed"), (3, "wb/b", "sync_failed")],
        ..Shown::default()
    };
    assert_eq!(rig.read(1).await, shown.value());
    stop(task).await;
}

/// A report names at most `report_keys` of the records not passed and of the losses, and counts
/// the rest: of three records one is listed and two are counted, of two losses one is listed and
/// one counted.
#[tokio::test]
async fn the_report_names_no_more_keys_than_report_keys_and_counts_the_rest() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|settings| settings.report_keys = 1);
    for key in ["wb/a", "wb/b", "wb/c"] {
        put(&outbox, key, "x").await;
    }
    outbox.note_missing(vec![(8, "wb/x".to_owned()), (9, "wb/y".to_owned())]);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    let shown = Shown {
        n: 1,
        bytes: 3,
        age: Some(0),
        oldest: vec![(1, "wb/a")],
        more_unpassed: 2,
        lost: vec![(8, "wb/x", "missing_at_start")],
        more_lost: 1,
        ..Shown::default()
    };
    assert_eq!(rig.read(1).await, shown.value());
    stop(task).await;
}

/// The wait between reports is the `report_interval` of the settings.
#[tokio::test]
async fn the_wait_between_reports_is_the_report_interval() {
    let rig = Rig::new();
    let three = Duration::from_secs(3);
    let (outbox, mut steps) = rig.open(|settings| settings.report_interval = three);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, three);
    stop(task).await;
}

/// An outbox that was stopped (a hand-over of the cache lock) writes no report: the process
/// that takes the lock does.
#[tokio::test]
async fn a_stopped_outbox_writes_no_report() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    outbox.stop();
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, Vec::<u64>::new());
    assert_eq!(rig.faulty.calls(Op::Put), 0);
    stop(task).await;
}

/// An outbox with no `state_prefix` has nothing to report: the loop asks for no wait
/// and calls no upstream, and does not end.
#[tokio::test]
async fn an_outbox_without_a_state_prefix_reports_nothing() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|settings| settings.state_prefix = None);
    assert!(report(&outbox).now_or_never().is_none());
    assert!(steps.asked.try_recv().is_err());
    assert_eq!(rig.faulty.call_log(), Vec::new());
}

/// The report this release writes is JSON of format 1 that reads back as itself, and its key is the
/// prefix and the number in 20 digits.
#[test]
fn the_report_is_format_1_json_under_a_key_of_20_digits() {
    let value = Shown {
        n: 3,
        time_ms: 9,
        ..Shown::default()
    }
    .value();
    assert_eq!(value["format"], 1);
    assert_eq!(
        key_of("state/nodes/a/report/", 3),
        "state/nodes/a/report/00000000000000000003"
    );
    let parsed: super::report::Report = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), value);
}

/// A node with no readable last report takes the replay anyway, so it is not held for the life
/// of the process: after the first report the replay is gone.
#[tokio::test]
async fn the_replay_is_taken_when_there_is_no_last_report() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(outbox.take_replayed(), None);
    stop(task).await;
}

/// A last report over the bound (64 KiB and 2 KiB a key of `report_keys`) is not read: its error
/// is logged with its size and the bound, its number is kept (the next report is the next
/// number), and what it lists is not checked against the start.
#[tokio::test]
async fn a_last_report_over_the_bound_is_not_read() {
    let rig = Rig::new();
    let mut big = Shown {
        n: 4,
        ..Shown::default()
    }
    .value();
    big["pad"] = json!("x".repeat(64 * 1024 + 3 * 2 * 1024));
    let size = big.to_string().len();
    rig.put(4, &big).await;
    let (outbox, mut steps) = rig.open(|settings| settings.report_keys = 3);
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::ERROR);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);

    let bound = 64 * 1024 + 3 * 2 * 1024;
    assert_eq!(
        log.text(),
        format!(
            "tierstore: outbox: the last report, number 4, is {size} bytes, over the {bound} this node reads: it is not read, and what it lists is not checked against the start\n"
        )
    );
    assert_eq!(rig.numbers().await, [5]);
    assert!(rig.read(5).await.get("pad").is_none());
    stop(task).await;
}

/// A field of a later release over 64 KiB is not carried into the reports, and is logged with its
/// name and size; a smaller one is.
#[tokio::test]
async fn a_carried_field_over_64_kib_is_dropped_and_logged() {
    let rig = Rig::new();
    let mut later = Shown {
        n: 2,
        ..Shown::default()
    }
    .value();
    let huge = json!("y".repeat(64 * 1024));
    let size = huge.to_string().len();
    later["huge"] = huge;
    later["small"] = json!("kept");
    rig.put(2, &later).await;
    let (outbox, mut steps) = rig.open(|settings| settings.report_keys = 1000);
    put(&outbox, "wb/a", "abc").await;
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::ERROR);
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);

    assert_eq!(
        log.text(),
        format!(
            "tierstore: outbox: the field \"huge\" of the last report is {size} bytes, over the 65536 this node carries: it is dropped\n"
        )
    );
    let report = rig.read(3).await;
    assert_eq!(report["small"], "kept");
    assert!(report.get("huge").is_none());
    stop(task).await;
}

/// A report key of 20 digits above `u64::MAX` is not a report number.
#[test]
fn a_key_of_20_digits_above_u64_max_is_not_a_number() {
    assert_eq!(
        super::report::number_of("r/", "r/99999999999999999999"),
        None
    );
    assert_eq!(
        super::report::number_of("r/", "r/00000000000000000007"),
        Some(7)
    );
}

mod handover;
