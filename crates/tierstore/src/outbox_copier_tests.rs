//! The outbox copier against an in-process upstream (`docs/design/ack-levels.md` 12.1, slice 3):
//! a memory bucket, under a counter of the calls that reach it and a gate that holds a chosen call
//! until the test releases it, with a clock and a timer the test moves by hand.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{FutureExt as _, StreamExt as _};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::outbox_copier::{
    Action, Bodies, Copier, CopierConfig, Counts, DropError, Failure, Group, Kept, KeptRecord,
    Passed, PutRecord, Record, Seq, WriteMode,
};
use crate::{
    Backend, ByteRange, Clock, Error, FaultyBackend, GateBackend, Listed, MemoryBackend, Meta,
    Mono, Op, PartBody, Phase, Sleeper, TreeDigest,
};

/// What the outbox gives back for a record's body.
#[derive(Clone)]
enum Shelved {
    /// These bytes, in two chunks.
    Body(Bytes),
    /// The read fails at once.
    Unreadable(Error),
    /// These bytes, then the error.
    BreaksAfter(Bytes, Error),
}

/// The outbox's bodies, by record.
#[derive(Default)]
struct Shelf {
    bodies: Mutex<BTreeMap<Seq, Shelved>>,
}

#[async_trait]
impl Bodies for Shelf {
    async fn open(&self, record: &Record) -> Result<PartBody<'static>, Error> {
        let shelved = lock(&self.bodies)[&record.seq].clone();
        let chunks = match shelved {
            Shelved::Body(body) => {
                let half = body.len() / 2;
                vec![Ok(body.slice(..half)), Ok(body.slice(half..))]
            }
            Shelved::Unreadable(error) => return Err(error),
            Shelved::BreaksAfter(body, error) => vec![Ok(body), Err(error)],
        };
        Ok(futures::stream::iter(chunks).boxed())
    }
}

/// A timer on the test's clock: a wait ends once the test has moved the clock past it.
struct Timer {
    clock: Arc<Mono>,
    moved: watch::Sender<u64>,
    asked: watch::Sender<Vec<Duration>>,
}

impl Timer {
    fn advance(&self, by: Duration) {
        self.clock.advance(by);
        self.moved.send_modify(|n| *n += 1);
    }

    fn asked(&self) -> Vec<Duration> {
        self.asked.borrow().clone()
    }

    /// Returns once the copier has asked for `count` waits.
    async fn until_asked(&self, count: usize) {
        let mut asked = self.asked.subscribe();
        asked.wait_for(|asked| asked.len() >= count).await.ok();
    }
}

#[async_trait]
impl Sleeper for Timer {
    async fn sleep(&self, duration: Duration) {
        let until = self.clock.now() + duration.as_millis() as u64;
        let mut moved = self.moved.subscribe();
        self.asked.send_modify(|asked| asked.push(duration));
        moved.wait_for(|_| self.clock.now() >= until).await.ok();
    }
}

/// A memory bucket whose plain put replaces the key, as Amazon S3's does.
struct Replacing {
    memory: Arc<MemoryBackend>,
}

#[async_trait]
impl Backend for Replacing {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.memory.put(key, body).await
    }

    async fn put_stream_replacing(
        &self,
        key: &str,
        _len: Option<u64>,
        body: PartBody<'_>,
        _claim: &crate::PutClaim,
    ) -> Result<Option<crate::PutAnswer>, Error> {
        let chunks: Vec<Bytes> = body
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<_, _>>()?;
        self.memory.delete(key).await?;
        self.memory.put(key, chunks.concat().into()).await?;
        Ok(None)
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.memory.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.memory.get(key, range).await
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        self.memory.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.memory.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.memory.list(prefix).await
    }
}

/// Stops the copier's loop when the test ends.
struct Running(JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The copier, running, over a memory bucket (`memory`), a counter of the calls that reach it
/// (`store`) and a gate in front of the counter (`gated`), so that a call the gate holds has not
/// reached the store.
struct Rig {
    memory: Arc<MemoryBackend>,
    store: Arc<FaultyBackend>,
    gated: Arc<GateBackend>,
    shelf: Arc<Shelf>,
    timer: Arc<Timer>,
    copier: Arc<Copier>,
    _running: Running,
}

fn config() -> CopierConfig {
    CopierConfig {
        copy_parallel: NonZeroUsize::MIN.saturating_add(15),
        retry_min: Duration::from_secs(1),
        retry_max: Duration::from_secs(60),
        max_records: NonZeroUsize::MIN.saturating_add(99),
    }
}

/// A rig whose upstream replaces a key on a plain put, as Amazon S3 does.
fn rig(config: CopierConfig) -> Rig {
    let memory = Arc::new(MemoryBackend::new());
    let replacing = Arc::new(Replacing {
        memory: memory.clone(),
    });
    rig_over(memory, replacing, config)
}

/// A rig whose upstream refuses a plain put of a key that exists (412), as a store that does not
/// replace a key does.
fn refusing_rig(config: CopierConfig) -> Rig {
    let memory = Arc::new(MemoryBackend::new());
    rig_over(memory.clone(), memory, config)
}

fn rig_over(memory: Arc<MemoryBackend>, base: Arc<dyn Backend>, config: CopierConfig) -> Rig {
    let store = Arc::new(FaultyBackend::new(base));
    let gated = Arc::new(GateBackend::new(store.clone()));
    let shelf = Arc::new(Shelf::default());
    let clock = Arc::new(Mono::new());
    let timer = Arc::new(Timer {
        clock: clock.clone(),
        moved: watch::Sender::new(0),
        asked: watch::Sender::new(Vec::new()),
    });
    let copier = Arc::new(Copier::new(
        gated.clone(),
        shelf.clone(),
        clock,
        timer.clone(),
        config,
    ));
    let running = Running(tokio::spawn({
        let copier = copier.clone();
        async move { copier.run().await }
    }));
    Rig {
        memory,
        store,
        gated,
        shelf,
        timer,
        copier,
        _running: running,
    }
}

fn group(name: &str) -> Group {
    Group(name.to_owned())
}

fn bytes(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

/// What a put record of `body` says of it.
fn put_of(body: &'static str, mode: WriteMode) -> Action {
    Action::Put(PutRecord {
        mode,
        len: body.len() as u64,
        sha256: TreeDigest::of(body.as_bytes()),
    })
}

impl Rig {
    fn commit(&self, seq: u64, key: &str, group_name: &str, action: Action) {
        let record = Record {
            seq: Seq(seq),
            key: key.to_owned(),
            group: group(group_name),
            action,
            generation: 0,
        };
        self.copier.commit(record).unwrap();
    }

    /// Commits a put of `body` to `key` in group `g`, whose body the outbox gives back whole.
    fn put(&self, seq: u64, key: &str, body: &'static str, mode: WriteMode) {
        self.shelve(seq, Shelved::Body(bytes(body)));
        self.commit(seq, key, "g", put_of(body, mode));
    }

    fn shelve(&self, seq: u64, shelved: Shelved) {
        lock(&self.shelf.bodies).insert(Seq(seq), shelved);
    }

    fn delete(&self, seq: u64, key: &str) {
        self.commit(seq, key, "g", Action::Delete);
    }

    /// Returns once `what` holds of the copier.
    async fn until(&self, what: impl Fn(&Copier) -> bool) {
        let mut progress = self.copier.subscribe();
        progress.wait_for(|_| what(&self.copier)).await.ok();
    }

    async fn stored(&self, key: &str) -> Bytes {
        self.memory.get(key, None).await.unwrap()
    }

    async fn absent(&self, key: &str) -> bool {
        matches!(self.memory.get(key, None).await, Err(Error::NotFound(_)))
    }

    /// The calls that reached the store on `key`, in order.
    fn calls_on(&self, key: &str) -> Vec<Op> {
        let log = self.store.call_log().into_iter();
        log.filter(|(_, on)| on == key).map(|(op, _)| op).collect()
    }
}

/// The failure counts of one failed attempt for `why`.
fn failed(why: Failure) -> [u64; 8] {
    let mut counts = [0; 8];
    counts[why as usize] = 1;
    counts
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 5.2: copies that finish out of order (3 before 2) move the group's watermark to 1, then to 3;
/// a record that passes as `same` or `cancelled` moves it too, and a held record of another group
/// does not hold it.
#[tokio::test]
async fn the_watermark_moves_only_over_passed_records() {
    let rig = rig(config());
    let second = rig.gated.gate(Op::Put, "w/2", Phase::Pre);
    let third = rig.gated.gate(Op::Put, "w/3", Phase::Pre);
    rig.put(1, "w/1", "one", WriteMode::Create);
    rig.put(2, "w/2", "two", WriteMode::Create);
    rig.put(3, "w/3", "three", WriteMode::Create);
    second.parked().await;
    third.parked().await;
    rig.until(|copier| copier.counts().created == 1).await;
    assert_eq!(rig.copier.watermark(&group("g")), Seq(1));

    assert!(third.release());
    rig.until(|copier| copier.counts().created == 2).await;
    assert_eq!(rig.copier.watermark(&group("g")), Seq(1));

    assert!(second.release());
    rig.until(|copier| copier.counts().created == 3).await;
    assert_eq!(rig.copier.watermark(&group("g")), Seq(3));

    // Record 4, of group h, is held; 5 finds its own bytes upstream; 6 is cancelled by 7.
    let other_group = rig.gated.gate(Op::Put, "h/4", Phase::Pre);
    rig.shelve(4, Shelved::Body(bytes("four")));
    rig.commit(4, "h/4", "h", put_of("four", WriteMode::Create));
    rig.memory.put("w/5", bytes("five")).await.unwrap();
    rig.put(5, "w/5", "five", WriteMode::Create);
    rig.put(6, "w/6", "six", WriteMode::Create);
    rig.delete(7, "w/6");
    rig.until(|copier| copier.counts().same == 1 && copier.counts().deleted == 1)
        .await;
    other_group.parked().await;
    let counts = rig.copier.counts();
    assert_eq!((counts.same, counts.cancelled), (1, 1));
    assert_eq!(rig.copier.watermark(&group("g")), Seq(7));
    assert_eq!(rig.copier.watermark(&group("h")), Seq(3));

    assert!(other_group.release());
    rig.until(|copier| copier.unpassed() == 0).await;
    assert_eq!(rig.copier.watermark(&group("h")), Seq(7));
}

/// 7.5: a delete of a key whose put has not started cancels the put: the upstream sees one
/// `DELETE` and no `PUT` of the key. A put of a key behind one in flight is cancelled the same way,
/// and the delete is sent after the copy in flight.
#[tokio::test]
async fn a_delete_of_an_uncopied_key_cancels_its_copy() {
    let rig = rig(config());
    rig.put(1, "d/k", "body", WriteMode::Create);
    rig.delete(2, "d/k");
    rig.until(|copier| copier.unpassed() == 0).await;
    assert_eq!(rig.calls_on("d/k"), vec![Op::Delete]);
    let expected = Counts {
        cancelled: 1,
        deleted: 1,
        ..Counts::default()
    };
    assert_eq!(rig.copier.counts(), expected);

    let held = rig.gated.gate(Op::Put, "d/j", Phase::Pre);
    rig.put(3, "d/j", "first", WriteMode::Create);
    held.parked().await;
    rig.put(4, "d/j", "second", WriteMode::Replace);
    rig.delete(5, "d/j");
    assert_eq!(rig.copier.counts().cancelled, 2);
    assert!(held.release());
    rig.until(|copier| copier.unpassed() == 0).await;
    assert_eq!(rig.calls_on("d/j"), vec![Op::Put, Op::Delete]);
    assert!(rig.absent("d/j").await);
}

/// 7.1: a put, a delete and a put of one key land upstream as put, delete, put; neither later
/// record is sent while the first is in flight, though a record of another key committed after
/// them is copied meanwhile.
#[tokio::test]
async fn the_records_of_one_key_land_upstream_in_order() {
    let rig = rig(config());
    let first = rig.gated.gate(Op::Put, "o/k", Phase::Pre);
    rig.put(1, "o/k", "one", WriteMode::Create);
    first.parked().await;
    rig.delete(2, "o/k");
    rig.put(3, "o/k", "three", WriteMode::Create);
    rig.put(4, "o/x", "other", WriteMode::Create);
    rig.until(|copier| copier.counts().created == 1).await;
    assert_eq!(rig.stored("o/x").await, bytes("other"));
    assert_eq!(rig.calls_on("o/k"), Vec::<Op>::new());

    assert!(first.release());
    rig.until(|copier| copier.unpassed() == 0).await;
    assert_eq!(rig.calls_on("o/k"), vec![Op::Put, Op::Delete, Op::Put]);
    assert_eq!(rig.stored("o/k").await, bytes("three"));
    assert_eq!(rig.copier.counts().cancelled, 0);
}

/// 7.4 and 4.3: a create-only copy that finds other bytes under its key upstream is kept as a
/// conflict, named in the kept list, holding its group, and neither retried nor written over; a
/// plain copy of a key that exists replaces it; a record of another key goes on.
#[tokio::test]
async fn a_create_only_node_key_found_upstream_with_other_bytes_is_a_conflict_and_a_plain_one_overwrites()
 {
    let rig = rig(config());
    rig.memory.put("n/a", bytes("theirs")).await.unwrap();
    rig.memory.put("n/b", bytes("theirs")).await.unwrap();
    rig.put(1, "n/a", "mine!!", WriteMode::Create);
    rig.put(2, "n/b", "mine!!", WriteMode::Replace);
    rig.put(3, "n/c", "c", WriteMode::Create);
    rig.until(|copier| copier.unpassed() == 1 && copier.kept().len() == 1)
        .await;
    let conflict = KeptRecord {
        seq: Seq(1),
        key: "n/a".to_owned(),
        why: Kept::Conflict,
    };
    assert_eq!(rig.copier.kept(), vec![conflict]);
    assert_eq!(rig.stored("n/a").await, bytes("theirs"));
    assert_eq!(rig.stored("n/b").await, bytes("mine!!"));
    assert_eq!(rig.stored("n/c").await, bytes("c"));
    assert_eq!(rig.copier.watermark(&group("g")), Seq(0));

    // Not retried: no wait was asked for, and a later record passes without another put of n/a.
    rig.timer.advance(Duration::from_secs(3600));
    rig.put(4, "n/d", "d", WriteMode::Create);
    rig.until(|copier| copier.counts().created == 3).await;
    assert_eq!(rig.calls_on("n/a"), vec![Op::Put, Op::Head, Op::Get]);
    assert_eq!(rig.timer.asked(), Vec::<Duration>::new());
}

/// 7.4: an upstream object with the record's SHA-256 passes the copy as `same`; one of equal size
/// and other bytes is a conflict, so the size alone does not decide; one of another size is a
/// conflict with no read of its body.
#[tokio::test]
async fn a_create_only_node_key_found_upstream_with_its_own_bytes_passes_same() {
    let rig = rig(config());
    rig.memory.put("s/same", bytes("mine!!")).await.unwrap();
    rig.memory.put("s/other", bytes("theirs")).await.unwrap();
    rig.memory
        .put("s/size", bytes("longer bytes"))
        .await
        .unwrap();
    rig.put(1, "s/same", "mine!!", WriteMode::Create);
    rig.put(2, "s/other", "mine!!", WriteMode::Create);
    rig.put(3, "s/size", "mine!!", WriteMode::Create);
    rig.until(|copier| copier.counts().same == 1 && copier.kept().len() == 2)
        .await;
    let keys: Vec<(Seq, String, Kept)> = rig
        .copier
        .kept()
        .into_iter()
        .map(|kept| (kept.seq, kept.key, kept.why))
        .collect();
    let expected = vec![
        (Seq(2), "s/other".to_owned(), Kept::Conflict),
        (Seq(3), "s/size".to_owned(), Kept::Conflict),
    ];
    assert_eq!(keys, expected);
    assert_eq!(rig.calls_on("s/same"), vec![Op::Put, Op::Head, Op::Get]);
    assert_eq!(rig.calls_on("s/other"), vec![Op::Put, Op::Head, Op::Get]);
    assert_eq!(rig.calls_on("s/size"), vec![Op::Put, Op::Head]);
    assert_eq!(rig.stored("s/other").await, bytes("theirs"));
    assert_eq!(rig.stored("s/size").await, bytes("longer bytes"));
}

/// 7.4 and 7.2: a `412` and then a `404` on the read-back, of the `HEAD` or of the read, is a
/// failed attempt retried after `retry_min`, not a conflict; the next attempt's put is created.
#[tokio::test]
async fn a_create_only_node_key_gone_before_its_read_back_is_retried() {
    let rig = rig(config());
    rig.memory.put("r/head", bytes("theirs")).await.unwrap();
    rig.memory.put("r/read", bytes("theirs")).await.unwrap();
    let head = rig.gated.gate(Op::Head, "r/head", Phase::Pre);
    let read = rig.gated.gate(Op::Get, "r/read", Phase::Pre);
    rig.put(1, "r/head", "mine!!", WriteMode::Create);
    rig.put(2, "r/read", "mine!!", WriteMode::Create);
    head.parked().await;
    read.parked().await;
    rig.memory.delete("r/head").await.unwrap();
    rig.memory.delete("r/read").await.unwrap();
    assert!(head.release());
    assert!(read.release());
    rig.until(|copier| copier.counts().failed_attempts == 2)
        .await;
    rig.timer.until_asked(1).await;
    assert_eq!(rig.timer.asked().last(), Some(&Duration::from_secs(1)));
    assert_eq!(rig.copier.kept(), Vec::new());
    assert!(rig.absent("r/head").await);

    rig.timer.advance(Duration::from_secs(1));
    rig.until(|copier| copier.unpassed() == 0).await;
    assert_eq!(rig.copier.counts().created, 2);
    assert_eq!(rig.stored("r/head").await, bytes("mine!!"));
    assert_eq!(rig.stored("r/read").await, bytes("mine!!"));
    assert_eq!(rig.calls_on("r/head"), vec![Op::Put, Op::Head, Op::Put]);
    assert_eq!(
        rig.calls_on("r/read"),
        vec![Op::Put, Op::Head, Op::Get, Op::Put]
    );
}

/// 7.2: a copy that fails for a reason that can pass is tried again after `retry_min`, doubling to
/// `retry_max`, for as many attempts as it takes, and is not sent again before its wait has passed
/// (a record of another key is copied meanwhile).
#[tokio::test]
async fn a_failed_copy_is_retried_from_retry_min_doubling_to_retry_max_with_no_limit() {
    let config = CopierConfig {
        retry_max: Duration::from_secs(3),
        ..config()
    };
    let rig = rig(config);
    rig.store.fail_next(Op::Put, 4);
    rig.put(1, "t/k", "body", WriteMode::Create);
    rig.timer.until_asked(1).await;
    rig.timer.advance(Duration::from_millis(999));
    rig.delete(2, "t/other");
    rig.until(|copier| copier.counts().deleted == 1).await;
    assert_eq!(rig.store.calls_on(Op::Put, "t/k"), 1);

    rig.timer.until_asked(2).await;
    rig.timer.advance(Duration::from_millis(1));
    rig.timer.until_asked(3).await;
    rig.timer.advance(Duration::from_secs(2));
    rig.timer.until_asked(4).await;
    rig.timer.advance(Duration::from_secs(3));
    rig.timer.until_asked(5).await;
    rig.timer.advance(Duration::from_secs(3));
    rig.until(|copier| copier.unpassed() == 0).await;
    let millis = [1000, 1, 2000, 3000, 3000].map(Duration::from_millis);
    assert_eq!(rig.timer.asked(), millis.to_vec());
    assert_eq!(rig.store.calls_on(Op::Put, "t/k"), 5);
    assert_eq!(rig.copier.counts().failed_attempts, 4);
    assert_eq!(rig.stored("t/k").await, bytes("body"));
}

/// 7.2: a refusal that will not pass (a 403 to a put or to a delete) keeps its record: it is
/// listed, not retried, holds its group and its key's later records, and later records of other
/// keys go on.
#[tokio::test]
async fn a_refusal_that_will_not_pass_is_kept_and_later_keys_go_on() {
    let rig = rig(config());
    let denied = Error::Denied("AccessDenied".to_owned());
    rig.store.fail_next_on(Op::Put, "f/put", denied.clone());
    rig.store.fail_next_on(Op::Delete, "f/gone", denied.clone());
    rig.put(1, "f/put", "body", WriteMode::Create);
    rig.delete(2, "f/gone");
    rig.put(3, "f/other", "other", WriteMode::Create);
    rig.put(4, "f/put", "again", WriteMode::Replace);
    rig.until(|copier| copier.counts().created == 1 && copier.kept().len() == 2)
        .await;
    let expected = vec![
        KeptRecord {
            seq: Seq(1),
            key: "f/put".to_owned(),
            why: Kept::Refused(denied.clone()),
        },
        KeptRecord {
            seq: Seq(2),
            key: "f/gone".to_owned(),
            why: Kept::Refused(denied),
        },
    ];
    assert_eq!(rig.copier.kept(), expected);
    assert_eq!(rig.copier.unpassed(), 3);
    assert_eq!(rig.calls_on("f/put"), vec![Op::Put]);
    assert_eq!(rig.copier.watermark(&group("g")), Seq(0));
    assert_eq!(rig.timer.asked(), Vec::<Duration>::new());
}

/// 4.3 and 7.2: a plain copy to an upstream that does not replace a key (it answers 412) is kept
/// as a refusal, with no read-back: a plain put has no "exists" outcome.
#[tokio::test]
async fn a_plain_copy_the_upstream_will_not_replace_is_kept_as_a_refusal() {
    let rig = refusing_rig(config());
    rig.memory.put("p/k", bytes("theirs")).await.unwrap();
    rig.put(1, "p/k", "mine", WriteMode::Replace);
    rig.until(|copier| copier.kept().len() == 1).await;
    let refused = Kept::Refused(Error::AlreadyExists("p/k".to_owned()));
    assert_eq!(rig.copier.kept()[0].why, refused);
    assert_eq!(rig.calls_on("p/k"), vec![Op::Put]);
    assert_eq!(rig.stored("p/k").await, bytes("theirs"));
}

/// 7.1: at most `copy_parallel` copies are in flight, taken in sequence order; the next starts
/// when one ends.
#[tokio::test]
async fn copies_run_at_most_copy_parallel_at_once_in_sequence_order() {
    let config = CopierConfig {
        copy_parallel: NonZeroUsize::MIN.saturating_add(1),
        ..config()
    };
    let rig = rig(config);
    let gates: Vec<_> = (1..=3)
        .map(|n| rig.gated.gate(Op::Put, &format!("c/{n}"), Phase::Pre))
        .collect();
    rig.put(1, "c/1", "one", WriteMode::Create);
    rig.put(2, "c/2", "two", WriteMode::Create);
    rig.put(3, "c/3", "three", WriteMode::Create);
    gates[0].parked().await;
    gates[1].parked().await;
    assert_eq!(gates[2].parked().now_or_never(), None);

    assert!(gates[1].release());
    gates[2].parked().await;
    assert!(gates[0].release());
    assert!(gates[2].release());
    rig.until(|copier| copier.unpassed() == 0).await;
    assert_eq!(rig.copier.counts().created, 3);
}

/// 7.2: a body read back from the outbox that is not the record's length and SHA-256 (short, or
/// other bytes), that cannot be read, or whose read fails part way, ends the upstream put before
/// it completes: nothing is stored, and the record is kept, not retried.
#[tokio::test]
async fn a_body_that_is_not_its_record_is_never_stored_and_is_kept() {
    let rig = rig(config());
    let mine = || put_of("mine!!", WriteMode::Create);
    rig.shelve(1, Shelved::Body(bytes("mine")));
    rig.commit(1, "b/short", "g", mine());
    rig.shelve(2, Shelved::Body(bytes("mine??")));
    rig.commit(2, "b/other", "g", put_of("mine!!", WriteMode::Replace));
    let unreadable = Error::Other("the lane cannot be read".to_owned());
    rig.shelve(3, Shelved::Unreadable(unreadable.clone()));
    rig.commit(3, "b/unreadable", "g", mine());
    let torn = Error::Other("the lane ends part way".to_owned());
    rig.shelve(4, Shelved::BreaksAfter(bytes("min"), torn.clone()));
    rig.commit(4, "b/broken", "g", mine());
    rig.until(|copier| copier.kept().len() == 4).await;
    let why: Vec<Kept> = rig.copier.kept().into_iter().map(|kept| kept.why).collect();
    let expected = vec![
        Kept::ReadBack(Error::BadDigest("b/short".to_owned())),
        Kept::ReadBack(Error::BadDigest("b/other".to_owned())),
        Kept::ReadBack(unreadable),
        Kept::ReadBack(torn),
    ];
    assert_eq!(why, expected);
    for key in ["b/short", "b/other", "b/unreadable", "b/broken"] {
        assert!(rig.absent(key).await, "{key}");
    }
    assert_eq!(rig.timer.asked(), Vec::<Duration>::new());
}

/// 7.5: a put whose attempt fails while a delete of its key waits behind it is cancelled rather
/// than retried: the delete is sent next, and the put never again.
#[tokio::test]
async fn a_put_that_fails_with_a_delete_behind_it_is_cancelled() {
    let rig = rig(config());
    let held = rig.gated.gate(Op::Put, "x/k", Phase::Pre);
    rig.put(1, "x/k", "body", WriteMode::Create);
    held.parked().await;
    rig.delete(2, "x/k");
    assert!(held.release_with(Error::Unavailable("reset".to_owned())));
    rig.until(|copier| copier.unpassed() == 0).await;
    let expected = Counts {
        cancelled: 1,
        deleted: 1,
        failed_attempts: 1,
        failures: failed(Failure::Unavailable),
        ..Counts::default()
    };
    assert_eq!(rig.copier.counts(), expected);
    assert_eq!(rig.calls_on("x/k"), vec![Op::Delete]);
    assert_eq!(rig.timer.asked(), Vec::<Duration>::new());
}

/// 6.5: a copier told to stop starts no copy from then on (a record waiting for its turn and one
/// waiting for its retry are left), and its loop ends only once the copy in flight has answered;
/// the records it did not copy stay unpassed, for the process that replays the outbox next.
/// Catches a hand-over that passes the cache lock while a copy is in flight, and a copier that
/// goes on copying in a process that handed its lock over.
#[tokio::test]
async fn a_stopped_copier_starts_no_copy_and_ends_once_its_copies_in_flight_answer() {
    let config = CopierConfig {
        copy_parallel: NonZeroUsize::MIN,
        ..config()
    };
    let rig = rig(config);
    let failing = rig.gated.gate(Op::Put, "s/0", Phase::Pre);
    let held = rig.gated.gate(Op::Put, "s/1", Phase::Pre);
    rig.put(1, "s/0", "zero", WriteMode::Create);
    rig.put(2, "s/1", "one", WriteMode::Create);
    rig.put(3, "s/2", "two", WriteMode::Create);
    failing.parked().await;
    assert!(failing.release_with(Error::Unavailable("reset".to_owned())));
    // `s/0` waits for its retry, `s/1` is in flight, `s/2` waits for its turn.
    rig.timer.until_asked(1).await;
    held.parked().await;

    rig.copier.stop();
    let waiting = tokio::spawn({
        let copier = rig.copier.clone();
        async move { copier.stopped().await }
    });
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert!(!waiting.is_finished(), "a copy is in flight");
    assert!(held.release());
    waiting.await.unwrap();

    // The loop has ended: the retry that falls due and the record behind start nothing.
    rig.timer.advance(Duration::from_secs(60));
    assert_eq!(rig.copier.unpassed(), 2);
    let expected = Counts {
        created: 1,
        failed_attempts: 1,
        failures: failed(Failure::Unavailable),
        ..Counts::default()
    };
    assert_eq!(rig.copier.counts(), expected);
    assert!(rig.calls_on("s/0").is_empty());
    assert_eq!(rig.calls_on("s/1"), vec![Op::Put]);
    assert!(rig.calls_on("s/2").is_empty());
    assert!(rig.absent("s/0").await);
    assert!(rig.absent("s/2").await);
    // Stopped already: a second wait returns at once.
    assert_eq!(rig.copier.stopped().now_or_never(), Some(()));
}

/// 6.5: a stopped copier whose loop is dropped with a copy in flight (the drain's end cuts it) is
/// stopped at once, its record unpassed; one whose loop never ran is stopped at once too, and its
/// loop, run after the stop, copies nothing and ends. Catches a hand-over that waits for ever on a
/// loop that is gone or was never started.
#[tokio::test]
async fn a_copier_whose_loop_is_cut_or_never_ran_is_stopped_at_once() {
    let rig = rig(config());
    let held = rig.gated.gate(Op::Put, "t/1", Phase::Pre);
    rig.put(1, "t/1", "one", WriteMode::Create);
    held.parked().await;
    rig.copier.stop();
    rig._running.0.abort();
    rig.copier.stopped().await;
    assert_eq!(rig.copier.unpassed(), 1);
    assert_eq!(rig.copier.counts(), Counts::default());

    let idle = Arc::new(Copier::new(
        rig.gated.clone(),
        rig.shelf.clone(),
        Arc::new(Mono::new()),
        rig.timer.clone(),
        config(),
    ));
    rig.shelve(1, Shelved::Body(bytes("one")));
    let record = Record {
        seq: Seq(1),
        key: "t/2".to_owned(),
        group: group("g"),
        action: put_of("one", WriteMode::Create),
        generation: 0,
    };
    idle.commit(record).unwrap();
    idle.stop();
    assert_eq!(idle.stopped().now_or_never(), Some(()));
    idle.run().await;
    assert_eq!(idle.unpassed(), 1);
    assert!(rig.calls_on("t/2").is_empty());
}

/// Section 14: the copier's settings default to 16 copies in flight, retries from 1 s doubling to
/// 60 s, and 1,000,000 records held.
#[test]
fn the_default_settings_are_those_of_the_design() {
    let config = CopierConfig::default();
    assert_eq!(config.copy_parallel.get(), 16);
    assert_eq!(config.retry_min, Duration::from_secs(1));
    assert_eq!(config.retry_max, Duration::from_secs(60));
    assert_eq!(config.max_records.get(), 1_000_000);
}

/// 5.2: a kept record is dropped by the operator: it passes as dropped, never sent again, and the
/// record of its key that waited behind it starts and lands upstream; a record that is waiting,
/// one that has passed and one never committed are refused. Catches a drop that leaves the loop
/// asleep so that the records behind the dropped one wait for the next commit.
#[tokio::test]
async fn a_dropped_kept_record_lets_the_next_record_of_its_key_land() {
    let rig = rig(config());
    rig.memory.put("d/k", bytes("theirs")).await.unwrap();
    rig.put(1, "d/k", "mine!!", WriteMode::Create);
    rig.until(|copier| copier.kept().len() == 1).await;
    rig.put(2, "d/k", "after", WriteMode::Replace);

    assert_eq!(rig.copier.drop_kept(Seq(2)), Err(DropError::NotKept));
    assert_eq!(rig.copier.drop_kept(Seq(3)), Err(DropError::NotHeld));
    let dropped = rig.copier.drop_kept(Seq(1)).unwrap();
    let expected = KeptRecord {
        seq: Seq(1),
        key: "d/k".to_owned(),
        why: Kept::Conflict,
    };
    assert_eq!(dropped, expected);
    rig.until(|copier| copier.unpassed() == 0).await;
    assert_eq!(rig.stored("d/k").await, bytes("after"));
    assert_eq!(rig.copier.drop_kept(Seq(1)), Err(DropError::NotHeld));
    let counts = rig.copier.counts();
    assert_eq!((counts.dropped, counts.created), (1, 1));
    assert_eq!(counts.failures, failed(Failure::Exists));
    let passed = vec![(Seq(1), Passed::Dropped), (Seq(2), Passed::Created)];
    assert_eq!(rig.copier.take_passed(), passed);
}
