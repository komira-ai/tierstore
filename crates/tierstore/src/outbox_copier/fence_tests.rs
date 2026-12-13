//! The copier's fence at work (`docs/design/write-behind-ownership.md` 5.2, 12.1): two nodes, each
//! a copier running over its own counter and gate in front of one memory bucket, copy records of
//! two generations of one key. Time is not involved: a call is held on an explicit step.

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use tokio::task::JoinHandle;

use super::copy_tests::{OTHER, bytes_of, generation_of, seed};
use super::{
    Action, Bodies, Claimed, Copier, CopierConfig, Group, Passed, PutRecord, Record, Seq, WriteMode,
};
use crate::{
    Backend, Error, FaultyBackend, GateBackend, MemoryBackend, Mono, Op, PartBody, Phase, Sleeper,
    TreeDigest,
};

/// The body of every put record of a node: what that node wrote.
struct Fixed(&'static str);

#[async_trait]
impl Bodies for Fixed {
    async fn open(&self, _record: &Record) -> Result<PartBody<'static>, Error> {
        Ok(futures::stream::iter([Ok(Bytes::from_static(self.0.as_bytes()))]).boxed())
    }
}

/// A sleeper whose wait never ends: no record of these tests is retried.
struct Never;

#[async_trait]
impl Sleeper for Never {
    async fn sleep(&self, _duration: Duration) {
        futures::future::pending().await
    }
}

/// Stops the copier's loop when the test ends.
struct Running(JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One node: its copier, running, over a counter of the calls that reach the shared bucket and a
/// gate in front of the counter.
struct Node {
    store: Arc<FaultyBackend>,
    gated: Arc<GateBackend>,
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

/// A node over `memory` whose put records hold `body`.
fn node(memory: &Arc<MemoryBackend>, body: &'static str) -> Node {
    let store = Arc::new(FaultyBackend::new(memory.clone()));
    let gated = Arc::new(GateBackend::new(store.clone()));
    let copier = Arc::new(Copier::new(
        gated.clone(),
        Arc::new(Fixed(body)),
        Arc::new(Mono::new()),
        Arc::new(Never),
        config(),
    ));
    let running = Running(tokio::spawn({
        let copier = copier.clone();
        async move { copier.run().await }
    }));
    Node {
        store,
        gated,
        copier,
        _running: running,
    }
}

/// What a put record of `body` does.
fn put_of(body: &'static str) -> Action {
    Action::Put(PutRecord {
        mode: WriteMode::Replace,
        len: body.len() as u64,
        sha256: TreeDigest::of(body.as_bytes()),
    })
}

fn bytes(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

impl Node {
    /// Commits record `seq` of `key` at `generation`, in the group `g`.
    fn commit(&self, seq: u64, key: &str, generation: u64, action: Action) {
        let record = Record {
            seq: Seq(seq),
            key: key.to_owned(),
            group: Group("g".to_owned()),
            action,
            generation,
        };
        self.copier.commit(record).unwrap();
    }

    /// Returns once every record has passed.
    async fn idle(&self) {
        let mut progress = self.copier.subscribe();
        let idle = |_: &u64| self.copier.unpassed() == 0;
        progress.wait_for(idle).await.ok();
    }

    /// The kind of each call on `key` that reached the bucket, in order.
    fn ops(&self, key: &str) -> Vec<Op> {
        let log = self.store.call_log().into_iter();
        log.filter(|(_, on)| on == key).map(|(op, _)| op).collect()
    }
}

/// 5.2: node N's `If-Match` put of generation G is held in the store while node M copies G + 1.
/// On release it is refused (412), N's next `HEAD` shows G + 1, N's record passes as fenced, and
/// the store holds M's bytes, written at G + 1.
#[tokio::test]
async fn a_lower_generation_overwrite_never_replaces_a_higher_one() {
    let memory = Arc::new(MemoryBackend::new());
    memory.put("k", bytes("old")).await.unwrap();
    let (n, m) = (node(&memory, "from n"), node(&memory, "from m"));
    let held = n.gated.gate(Op::PutIfMatch, "k", Phase::Pre);
    n.commit(1, "k", 3, put_of("from n"));
    held.parked().await;

    m.commit(1, "k", 4, put_of("from m"));
    m.idle().await;
    assert_eq!(m.copier.take_passed(), [(Seq(1), Passed::Created)]);
    assert_eq!(bytes_of(&memory, "k").await, bytes("from m"));

    assert!(held.release());
    n.idle().await;
    assert_eq!(n.copier.take_passed(), [(Seq(1), Passed::Fenced(4))]);
    let counts = n.copier.counts();
    assert_eq!((counts.fenced, counts.created), (1, 0));
    assert_eq!(n.ops("k"), [Op::Head, Op::PutIfMatch, Op::Head]);
    assert_eq!(bytes_of(&memory, "k").await, bytes("from m"));
    assert_eq!(generation_of(&memory, "k").await, Some(4));
}

/// 5.2: node N's `HEAD` follows node M's copy of G + 1: it shows G + 1, and N sends no write at
/// all.
#[tokio::test]
async fn a_lower_generation_head_after_the_higher_write_sends_nothing() {
    let memory = Arc::new(MemoryBackend::new());
    memory.put("k", bytes("old")).await.unwrap();
    let (n, m) = (node(&memory, "from n"), node(&memory, "from m"));
    m.commit(1, "k", 4, put_of("from m"));
    m.idle().await;

    n.commit(1, "k", 3, put_of("from n"));
    n.idle().await;
    assert_eq!(n.copier.take_passed(), [(Seq(1), Passed::Fenced(4))]);
    assert_eq!(n.ops("k"), [Op::Head]);
    assert_eq!(n.store.calls(Op::Put) + n.store.calls(Op::PutIfMatch), 0);
    assert_eq!(bytes_of(&memory, "k").await, bytes("from m"));
    assert_eq!(generation_of(&memory, "k").await, Some(4));
}

/// 5.2: node N's copy of G lands first: node M's `HEAD` shows G, and M's copy replaces it, the
/// object keeping G + 1.
#[tokio::test]
async fn a_lower_generation_write_that_lands_first_is_replaced() {
    let memory = Arc::new(MemoryBackend::new());
    let (n, m) = (node(&memory, "from n"), node(&memory, "from m"));
    n.commit(1, "k", 3, put_of("from n"));
    n.idle().await;
    assert_eq!(n.copier.take_passed(), [(Seq(1), Passed::Created)]);
    assert_eq!(bytes_of(&memory, "k").await, bytes("from n"));
    assert_eq!(generation_of(&memory, "k").await, Some(3));

    m.commit(1, "k", 4, put_of("from m"));
    m.idle().await;
    assert_eq!(m.copier.take_passed(), [(Seq(1), Passed::Created)]);
    assert_eq!(m.ops("k"), [Op::Head, Op::PutIfMatch]);
    assert_eq!(bytes_of(&memory, "k").await, bytes("from m"));
    assert_eq!(generation_of(&memory, "k").await, Some(4));
}

/// 5.2: node N's delete of G, sent with `If-Match`, is held in the store while node M copies G + 1.
/// On release it is refused (412), N's next `HEAD` shows G + 1, N's record passes as fenced, and
/// M's object stays.
#[tokio::test]
async fn a_late_delete_of_a_lower_generation_deletes_nothing_newer() {
    let memory = Arc::new(MemoryBackend::new());
    memory.put("k", bytes("old")).await.unwrap();
    let (n, m) = (node(&memory, "from n"), node(&memory, "from m"));
    let held = n.gated.gate(Op::DeleteIfMatch, "k", Phase::Pre);
    n.commit(1, "k", 3, Action::Delete);
    held.parked().await;

    m.commit(1, "k", 4, put_of("from m"));
    m.idle().await;
    assert_eq!(bytes_of(&memory, "k").await, bytes("from m"));

    assert!(held.release());
    n.idle().await;
    assert_eq!(n.copier.take_passed(), [(Seq(1), Passed::Fenced(4))]);
    assert_eq!(n.copier.counts().fenced, 1);
    assert_eq!(n.copier.counts().deleted, 0);
    assert_eq!(n.ops("k"), [Op::Head, Op::DeleteIfMatch, Op::Head]);
    assert_eq!(bytes_of(&memory, "k").await, bytes("from m"));
    assert_eq!(generation_of(&memory, "k").await, Some(4));
}

/// 5.3: a fenced record is a pass for ordering: the records behind it on its key and in its
/// group go on and land, the group's watermark moves over it, and nothing is kept.
#[tokio::test]
async fn a_fenced_record_lets_the_records_behind_it_go_on() {
    let memory = Arc::new(MemoryBackend::new());
    seed(&memory, "k", OTHER, 5).await;
    let n = node(&memory, "from n");
    n.commit(1, "k", 3, put_of("from n"));
    n.commit(2, "k", 6, put_of("from n"));
    n.commit(3, "j", 3, put_of("from n"));
    n.idle().await;
    let passed = vec![
        (Seq(1), Passed::Fenced(5)),
        (Seq(2), Passed::Created),
        (Seq(3), Passed::Created),
    ];
    let mut taken = n.copier.take_passed();
    taken.sort_by_key(|(seq, _)| *seq);
    assert_eq!(taken, passed);
    assert_eq!(n.copier.watermark(&Group("g".to_owned())), Seq(3));
    assert!(n.copier.kept().is_empty());
    assert!(!n.copier.refusing());
    assert_eq!(generation_of(&memory, "k").await, Some(6));
}

/// 5.2: the `HEAD` of a record with a generation goes to the store `set_heads` gave, whatever the
/// upstream holds, and no other call of the record goes there; a record without a generation
/// sends no `HEAD`.
#[tokio::test]
async fn set_heads_routes_the_fences_heads_to_the_given_store() {
    let memory = Arc::new(MemoryBackend::new());
    let shown = Arc::new(MemoryBackend::new());
    seed(&shown, "k", OTHER, 9).await;
    let heads = Arc::new(FaultyBackend::new(shown.clone()));
    let n = node(&memory, "from n");
    n.copier.set_heads(heads.clone());

    n.commit(1, "k", 3, put_of("from n"));
    n.idle().await;
    assert_eq!(n.copier.take_passed(), [(Seq(1), Passed::Fenced(9))]);
    assert_eq!(heads.call_log(), [(Op::Head, "k".to_owned())]);
    assert!(n.store.call_log().is_empty());

    n.commit(2, "k", 0, Action::Delete);
    n.commit(3, "j", 0, put_of("from n"));
    n.idle().await;
    assert_eq!(heads.call_log(), [(Op::Head, "k".to_owned())]);
    assert_eq!(n.ops("k"), [Op::Delete]);
    assert_eq!(bytes_of(&memory, "j").await, bytes("from n"));
}

/// What a [`Claimed`] was told.
#[derive(Default)]
struct Told(Mutex<Vec<(String, u64)>>);

#[async_trait]
impl Claimed for Told {
    async fn before_copy(&self, key: &str, generation: u64) {
        lock(&self.0).push((key.to_owned(), generation));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 5.3: the loop gives each attempt the hook `set_claimed` gave: it is told the key and the
/// generation of each record whose generation is above 0, and nothing of the others.
#[tokio::test]
async fn set_claimed_is_told_of_each_record_with_a_generation() {
    let memory = Arc::new(MemoryBackend::new());
    let n = node(&memory, "from n");
    let told = Arc::new(Told::default());
    n.copier.set_claimed(told.clone());

    n.commit(1, "a", 0, put_of("from n"));
    n.idle().await;
    n.commit(2, "b", 2, put_of("from n"));
    n.idle().await;
    n.commit(3, "b", 3, Action::Delete);
    n.idle().await;
    let expected = vec![("b".to_owned(), 2), ("b".to_owned(), 3)];
    assert_eq!(lock(&told.0).clone(), expected);
}
