//! The generations in the lane records and the fence of the outbox (slice C3 of
//! `docs/design/write-behind-ownership.md`, 5.1 to 5.3): each record carries the generation of the
//! claim it was taken under; a create-only record is copied whatever the claim is by then; a plain
//! put or a delete that meets an object of a higher generation is fenced, kept, named and never
//! served; and a node reads its claim object once at its first copy after the claim lapsed.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use tierstore_journal::fake::MemFs;
use tierstore_limits::Manager;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::Fencing;
use crate::faulty::{FaultyBackend, Op};
use crate::outbox_copier::{DropError, Kept, KeptRecord, Passed, Seq};
use crate::server::local_cache::testing::wait_until;
use crate::server::outbox::claims::{Asked, ClaimError, Claims, claim_key};
use crate::server::outbox::files::{LaneFiles, LaneName};
use crate::server::outbox::format::Level;
use crate::server::outbox::node::{Behind, LostRecord, LostWhy, OpenPrefix, Outbox, Reserve};
use crate::server::outbox::node_tests::settings;
use crate::server::outbox::testing::reopen;
use crate::{Backend, Clock, MemoryBackend, Mono, PartBody, PutCondition, TestClock, TokioSleeper};

const MINUTE: u64 = 60_000;
const PREFIX: &str = "wb/t1/";

/// The store of the claim objects and of the copies, counting its calls, over memory.
fn store() -> Arc<FaultyBackend> {
    Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())))
}

fn one() -> NonZeroU32 {
    NonZeroU32::MIN
}

/// The open prefixes of the tests: `wb/`, whose keys are claimed a segment below it, and `plain/`,
/// with no claim segments.
fn open_prefixes() -> Vec<OpenPrefix> {
    vec![
        OpenPrefix {
            prefix: "wb/".to_owned(),
            order: None,
            claim_segments: Some(one()),
        },
        OpenPrefix {
            prefix: "plain/".to_owned(),
            order: None,
            claim_segments: None,
        },
    ]
}

/// An outbox over the lane files `files`, copying to `store`, which holds
/// its claim objects too, with its deadlines on `boot`.
fn open_over(files: Arc<dyn LaneFiles>, store: &Arc<FaultyBackend>, boot: &Arc<Mono>) -> Outbox {
    let mut settings = settings();
    settings.open = open_prefixes();
    settings.state_prefix = Some("state/".to_owned());
    let upstream: Arc<dyn Backend> = store.clone();
    let opened = Outbox::open(
        files,
        &settings,
        Arc::clone(&upstream),
        Arc::new(TestClock::new()),
        Arc::new(TokioSleeper),
        Manager::unlimited(),
    );
    let boot: Arc<dyn Clock> = boot.clone();
    opened.unwrap().with_claims(upstream, boot)
}

/// [`open_over`] new lane files.
fn opened(store: &Arc<FaultyBackend>, boot: &Arc<Mono>) -> Arc<Outbox> {
    let files = Arc::new(MemFs::<LaneName>::default());
    Arc::new(open_over(files, store, boot))
}

/// The claims of another node, `node`, over `store`.
fn claims_of(node: &str, store: &Arc<FaultyBackend>, boot: &Arc<Mono>) -> Claims {
    let (store, boot): (Arc<dyn Backend>, Arc<dyn Clock>) = (store.clone(), boot.clone());
    Claims::new(node.to_owned(), Some("state/".to_owned()), store, boot)
}

/// A `disk` write under `wb/`.
fn claimed_way() -> Behind {
    Behind {
        level: Level::Disk,
        open: open_prefixes().remove(0),
    }
}

/// A `disk` write under `plain/`.
fn plain_way() -> Behind {
    Behind {
        level: Level::Disk,
        open: open_prefixes().remove(1),
    }
}

fn body(bytes: &'static [u8]) -> PartBody<'static> {
    stream::iter([Ok(Bytes::from_static(bytes))]).boxed()
}

/// Writes a put of `key` behind, as `way` says: the sequence number of its record.
async fn put(
    outbox: &Outbox,
    way: &Behind,
    key: &str,
    create_only: bool,
    bytes: &'static [u8],
) -> u64 {
    let Reserve::Behind(slot) = outbox.reserve(way, key) else {
        panic!("{key} goes behind");
    };
    let written = outbox.put(slot, way, key, create_only, None, body(bytes));
    written.await.unwrap().seq
}

/// Writes a delete of `key` behind, as `way` says: the sequence number of its record.
async fn delete(outbox: &Outbox, way: &Behind, key: &str) -> u64 {
    let Reserve::Behind(slot) = outbox.reserve(way, key) else {
        panic!("{key} goes behind");
    };
    outbox.delete(slot, way, key).await.unwrap().seq
}

/// Writes `key` to `store` as another node does, at `generation`.
async fn written_at(store: &FaultyBackend, key: &str, bytes: &'static [u8], generation: u64) {
    let put = store.put_stream_generation(key, None, body(bytes), PutCondition::Absent, generation);
    put.await.unwrap();
}

/// Runs the outbox until [`stopped`].
fn run(outbox: &Arc<Outbox>) -> (Arc<Notify>, JoinHandle<()>) {
    let halt = Arc::new(Notify::new());
    let running = tokio::spawn({
        let (outbox, halt) = (Arc::clone(outbox), Arc::clone(&halt));
        async move { outbox.run(&halt).await }
    });
    (halt, running)
}

async fn stopped(running: (Arc<Notify>, JoinHandle<()>)) {
    let (halt, running) = running;
    halt.notify_one();
    running.await.unwrap();
}

/// The claim object reads the store has had.
fn reads(store: &FaultyBackend) -> u64 {
    store.calls_on(Op::Get, &claim_key("state/", PREFIX))
}

/// A node that claimed `PREFIX` at generation 2 and wrote a plain put of `wb/t1/k` that another
/// node's object of generation 3 is under: the outbox, its lane files, and the sequence number of
/// the record, once the copier fenced it.
async fn fenced_node(
    store: &Arc<FaultyBackend>,
    boot: &Arc<Mono>,
) -> (Arc<Outbox>, MemFs<LaneName>, u64) {
    let fs = MemFs::<LaneName>::default();
    let outbox = Arc::new(open_over(Arc::new(fs.clone()), store, boot));
    outbox
        .claims()
        .claim(PREFIX, Asked::At(2), MINUTE)
        .await
        .unwrap();
    written_at(store, "wb/t1/k", b"newer", 3).await;
    let seq = put(&outbox, &claimed_way(), "wb/t1/k", false, b"older").await;
    (outbox, fs, seq)
}

/// Asserts that each record holds the generation of the claim its write was taken under, a put,
/// a create-only put and a delete alike, in the lane file as a replay reads it back and in the
/// outbox's index of the records; and that a record under a prefix with no claim segments holds
/// 0.
#[tokio::test]
async fn each_record_carries_its_claims_generation() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let fs = MemFs::<LaneName>::default();
    let outbox = open_over(Arc::new(fs.clone()), &store, &boot);
    outbox
        .claims()
        .claim(PREFIX, Asked::At(7), MINUTE)
        .await
        .unwrap();
    put(&outbox, &claimed_way(), "wb/t1/a", false, b"plain").await;
    put(&outbox, &claimed_way(), "wb/t1/b", true, b"create").await;
    delete(&outbox, &claimed_way(), "wb/t1/c").await;
    put(&outbox, &plain_way(), "plain/x", false, b"no claim").await;
    let (_, replay) = reopen(&fs);
    let read: Vec<(&str, u64)> = replay
        .records
        .iter()
        .map(|found| (found.header.key.as_str(), found.header.generation))
        .collect();
    assert_eq!(
        read,
        [
            ("wb/t1/a", 7),
            ("wb/t1/b", 7),
            ("wb/t1/c", 7),
            ("plain/x", 0)
        ]
    );
    let held: Vec<u64> = outbox
        .shared
        .state()
        .held
        .values()
        .map(|held| held.generation)
        .collect();
    assert_eq!(held, [7, 7, 7, 0]);
}

/// A create-only record is copied whatever the node's claim is by then (5.1): N writes a
/// create-only segment at `disk`, another node claims the next generation, and N's copy lands
/// with its own generation as the object's, with nothing fenced and nothing kept.
#[tokio::test]
async fn a_create_only_record_is_copied_after_its_claim_moved() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let n = opened(&store, &boot);
    n.claims()
        .claim(PREFIX, Asked::At(2), MINUTE)
        .await
        .unwrap();
    put(&n, &claimed_way(), "wb/t1/seg", true, b"from n").await;
    let m = claims_of("node-b", &store, &boot);
    assert_eq!(m.claim(PREFIX, Asked::At(3), MINUTE).await.unwrap(), 3);
    let running = run(&n);
    wait_until("the record passed", || n.unpassed() == 0).await;
    assert_eq!(store.get("wb/t1/seg", None).await.unwrap(), "from n");
    assert_eq!(store.head("wb/t1/seg").await.unwrap().generation, Some(2));
    let counts = n.copier().counts();
    assert_eq!((counts.created, counts.fenced), (1, 0));
    assert!(n.kept().is_empty());
    stopped(running).await;
}

/// A node that stops with committed create-only records, whose partition another node then
/// claims at the next generation, copies every one when it starts again (5.1): the new process
/// holds no claim, reads the claim object once for all of its records, learns it was superseded,
/// and copies them all the same. Once they have all passed, the drain of `earlier` (4.4) reads
/// the claim object once more to take the node out of it: the node's own loop runs that pass when
/// it is next polled, before or after the records are counted passed, so the test runs it too,
/// and whichever runs second finds nothing due and reads nothing.
#[tokio::test]
async fn a_returning_node_copies_its_committed_create_only_records() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let fs = MemFs::<LaneName>::default();
    {
        let first = open_over(Arc::new(fs.clone()), &store, &boot);
        first
            .claims()
            .claim(PREFIX, Asked::At(2), MINUTE)
            .await
            .unwrap();
        put(&first, &claimed_way(), "wb/t1/a", true, b"first").await;
        put(&first, &claimed_way(), "wb/t1/b", true, b"second").await;
    }
    let m = claims_of("node-b", &store, &boot);
    assert_eq!(m.claim(PREFIX, Asked::At(3), MINUTE).await.unwrap(), 3);
    let before = reads(&store);
    let n = Arc::new(open_over(Arc::new(fs.clone()), &store, &boot));
    assert_eq!(n.unpassed(), 2);
    assert_eq!(
        n.gate_for("wb/t1/a"),
        None,
        "the new process holds no claim"
    );
    let running = run(&n);
    wait_until("both records passed", || n.unpassed() == 0).await;
    for (key, bytes) in [("wb/t1/a", "first"), ("wb/t1/b", "second")] {
        assert_eq!(store.get(key, None).await.unwrap(), bytes, "{key}");
        assert_eq!(store.head(key).await.unwrap().generation, Some(2), "{key}");
    }
    n.drain_earlier().await;
    assert_eq!(
        reads(&store),
        before + 2,
        "the claim object, once for the records and once for the drain"
    );
    assert_eq!(n.claims().superseded(PREFIX), Some(3));
    assert_eq!(n.copier().counts().created, 2);
    stopped(running).await;
}

/// The named residual of 5.1: a key another history deleted while a create-only record of it was
/// not copied comes back when the copy lands, as N's bytes, at N's generation.
#[tokio::test]
async fn a_late_create_only_copy_of_a_deleted_key_brings_it_back() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let n = opened(&store, &boot);
    n.claims()
        .claim(PREFIX, Asked::At(2), MINUTE)
        .await
        .unwrap();
    put(&n, &claimed_way(), "wb/t1/seg", true, b"from n").await;
    written_at(&store, "wb/t1/seg", b"newer", 3).await;
    store.delete("wb/t1/seg").await.unwrap();
    assert!(store.head("wb/t1/seg").await.is_err(), "deleted upstream");
    let running = run(&n);
    wait_until("the record passed", || n.unpassed() == 0).await;
    assert_eq!(store.get("wb/t1/seg", None).await.unwrap(), "from n");
    assert_eq!(store.head("wb/t1/seg").await.unwrap().generation, Some(2));
    stopped(running).await;
}

/// A plain put that meets an object of a higher generation is not sent: it is fenced, never
/// served (the key reads as absent from the outbox, and the listing leaves it out), kept for the
/// operator beside the copier's own with both generations, counted and named lost `fenced`, and
/// the claim it was written under ends. A record of a later claim behind it on its key goes on;
/// the drop of the fenced record counts nothing more, and the floor moves past it.
#[tokio::test]
async fn a_plain_put_that_meets_a_higher_generation_is_fenced_and_kept() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let (n, _, seq) = fenced_node(&store, &boot).await;
    let running = run(&n);
    wait_until("the record is fenced", || !n.kept().is_empty()).await;
    assert_eq!(store.get("wb/t1/k", None).await.unwrap(), "newer");
    assert_eq!(
        store.calls_on(Op::Put, "wb/t1/k"),
        1,
        "only the other node's"
    );
    assert_eq!(store.calls_on(Op::PutIfMatch, "wb/t1/k"), 0);
    assert!(n.lookup("wb/t1/k").is_none());
    assert!(n.listed(PREFIX, None, None, 10).is_empty());
    let fenced = KeptRecord {
        seq: Seq(seq),
        key: "wb/t1/k".to_owned(),
        why: Kept::Fenced {
            generation: 2,
            higher: 3,
        },
    };
    assert_eq!(n.kept(), std::slice::from_ref(&fenced));
    let lost = LostRecord {
        seq,
        key: "wb/t1/k".to_owned(),
        why: LostWhy::Fenced,
    };
    assert_eq!(n.view(10).lost, [lost]);
    let metrics = n.metrics();
    assert_eq!(metrics.lost[LostWhy::Fenced as usize], 1);
    assert_eq!(metrics.kept_records, 1);
    assert_eq!(n.copier().counts().fenced, 1);
    assert_eq!(n.unpassed(), 1, "the record stays, and holds the floor");
    assert!(n.floor() <= seq);

    assert_eq!(n.claims().superseded(PREFIX), Some(3));
    assert_eq!(n.gate_for("wb/t1/k"), None);
    let renewed = n.claims().renew(PREFIX, 2, MINUTE);
    assert!(
        matches!(renewed, Err(ClaimError::NotHeld { held: None, .. })),
        "{renewed:?}"
    );
    assert!(matches!(
        n.reserve(&claimed_way(), "wb/t1/k"),
        Reserve::Through
    ));

    n.claims()
        .claim(PREFIX, Asked::At(4), MINUTE)
        .await
        .unwrap();
    assert_eq!(
        n.claims().superseded(PREFIX),
        None,
        "a later claim replaces it"
    );
    put(&n, &claimed_way(), "wb/t1/k", false, b"newest").await;
    wait_until("the record behind it passed", || n.unpassed() == 1).await;
    assert_eq!(store.get("wb/t1/k", None).await.unwrap(), "newest");
    assert_eq!(store.head("wb/t1/k").await.unwrap().generation, Some(4));
    assert_eq!(n.kept(), std::slice::from_ref(&fenced));

    assert_eq!(n.drop_kept(seq).unwrap(), fenced);
    assert_eq!(n.unpassed(), 0);
    assert!(n.kept().is_empty());
    let counts = n.metrics().lost;
    assert_eq!(counts[LostWhy::Fenced as usize], 1);
    assert_eq!(counts[LostWhy::Dropped as usize], 0, "not counted again");
    assert_eq!(n.view(10).lost.len(), 1);
    assert!(matches!(n.drop_kept(seq), Err(DropError::NotHeld)));
    n.settle().await;
    wait_until("the floor moved past it", || n.floor() > seq).await;
    stopped(running).await;
}

/// A delete that meets an object of a higher generation is fenced as a put is: nothing is
/// deleted, and the key still reads as the other node's.
#[tokio::test]
async fn a_delete_that_meets_a_higher_generation_is_fenced() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let n = opened(&store, &boot);
    n.claims()
        .claim(PREFIX, Asked::At(2), MINUTE)
        .await
        .unwrap();
    written_at(&store, "wb/t1/k", b"newer", 3).await;
    let seq = delete(&n, &claimed_way(), "wb/t1/k").await;
    let running = run(&n);
    wait_until("the record is fenced", || !n.kept().is_empty()).await;
    assert_eq!(store.get("wb/t1/k", None).await.unwrap(), "newer");
    assert_eq!(store.calls_on(Op::DeleteIfMatch, "wb/t1/k"), 0);
    assert!(
        n.lookup("wb/t1/k").is_none(),
        "a fenced delete is no tombstone"
    );
    assert_eq!(n.kept()[0].seq, Seq(seq));
    stopped(running).await;
}

/// The kept records are the copier's and the fenced ones, in sequence order, and the gauge of the
/// kept records counts both. (A kept conflict holds its group, so the record behind it is not
/// tried: the fenced record comes first.)
#[tokio::test]
async fn the_kept_records_are_the_copiers_and_the_fenced_ones_in_sequence_order() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let n = opened(&store, &boot);
    n.claims()
        .claim(PREFIX, Asked::At(2), MINUTE)
        .await
        .unwrap();
    written_at(&store, "wb/t1/a", b"newer", 3).await;
    written_at(&store, "wb/t1/b", b"other", 1).await;
    let fenced = put(&n, &claimed_way(), "wb/t1/a", false, b"older").await;
    let conflict = put(&n, &claimed_way(), "wb/t1/b", true, b"mine").await;
    let running = run(&n);
    wait_until("both records kept", || n.kept().len() == 2).await;
    let kept: Vec<(u64, bool)> = n
        .kept()
        .iter()
        .map(|record| (record.seq.0, matches!(record.why, Kept::Fenced { .. })))
        .collect();
    assert_eq!(kept, [(fenced, true), (conflict, false)]);
    assert_eq!(n.metrics().kept_records, 2);
    stopped(running).await;
}

/// Nothing on the disk says a record is fenced: a restart replays it, and the copier fences it
/// again. The new process counts it again, and names it once: its loss was in the last report,
/// which the start carries into the ledger.
#[tokio::test]
async fn a_restart_fences_a_fenced_record_again_and_names_it_once() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let (first, fs, seq) = fenced_node(&store, &boot).await;
    let running = run(&first);
    wait_until("the record is fenced", || !first.kept().is_empty()).await;
    assert!(first.floor() <= seq, "the floor stays below it");
    stopped(running).await;
    drop(first);

    let n = Arc::new(open_over(Arc::new(fs), &store, &boot));
    let lost = LostRecord {
        seq,
        key: "wb/t1/k".to_owned(),
        why: LostWhy::Fenced,
    };
    n.carry_lost(vec![lost.clone()], 0);
    assert_eq!(n.unpassed(), 1);
    assert!(n.kept().is_empty(), "not fenced until the copier meets it");
    let running = run(&n);
    wait_until("the record is fenced again", || !n.kept().is_empty()).await;
    assert_eq!(n.kept()[0].seq, Seq(seq));
    assert_eq!(n.metrics().lost[LostWhy::Fenced as usize], 1);
    assert_eq!(n.view(10).lost, [lost]);
    assert_eq!(n.claims().superseded(PREFIX), Some(3));
    stopped(running).await;
}

/// The earlier claimants of the claim object of `PREFIX` in `store`.
async fn earlier(store: &FaultyBackend) -> Vec<String> {
    let bytes = store.get(&claim_key("state/", PREFIX), None).await.unwrap();
    let object: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let entries = object["earlier"].as_array().unwrap().iter();
    entries
        .map(|entry| entry["node"].as_str().unwrap().to_owned())
        .collect()
}

/// A node started again after another node claimed its prefix over it holds nothing of the claim
/// in memory: the record its copier fences tells it the claim has gone, and it owes the drain of
/// `earlier` (4.4). The fenced record holds it listed until it is dropped, and then the drain takes
/// it out of the claim object.
#[tokio::test]
async fn a_node_started_again_drains_once_its_fenced_record_is_dropped() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let (first, fs, seq) = fenced_node(&store, &boot).await;
    let node = first.claims().node().to_owned();
    boot.advance(Duration::from_millis(MINUTE));
    let other = claims_of("node-b", &store, &boot);
    assert_eq!(other.claim(PREFIX, Asked::At(3), MINUTE).await.unwrap(), 3);
    assert_eq!(earlier(&store).await, std::slice::from_ref(&node));
    drop(first);

    let n = Arc::new(open_over(Arc::new(fs), &store, &boot));
    let running = run(&n);
    wait_until("the record is fenced", || !n.kept().is_empty()).await;
    stopped(running).await;
    assert_eq!(n.claims().due(), [PREFIX.to_owned()]);
    n.drain_earlier().await;
    assert_eq!(
        earlier(&store).await,
        std::slice::from_ref(&node),
        "the fenced record is not dropped"
    );

    n.drop_kept(seq).unwrap();
    n.drain_earlier().await;
    assert_eq!(earlier(&store).await, Vec::<String>::new());
    assert_eq!(n.claims().due(), Vec::<String>::new());
}

/// The settling of the passed records takes the fenced ones out and gives the rest back; a record
/// the outbox does not hold is left; one that is fenced already is counted again, and named once;
/// and one with no claimable prefix is fenced with no claim to end.
#[tokio::test]
async fn the_fence_takes_the_fenced_records_out_of_the_passed_ones() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let n = opened(&store, &boot);
    let seq = put(&n, &plain_way(), "plain/x", false, b"bytes").await;
    let passed = vec![
        (Seq(500), Passed::Cancelled),
        (Seq(999), Passed::Fenced(5)),
        (Seq(seq), Passed::Fenced(5)),
        (Seq(seq), Passed::Fenced(6)),
    ];
    assert_eq!(n.fence(passed), [(Seq(500), Passed::Cancelled)]);
    assert_eq!(n.unpassed(), 1);
    assert_eq!(n.metrics().lost[LostWhy::Fenced as usize], 2);
    assert_eq!(n.view(10).lost.len(), 1);
    assert!(n.lookup("plain/x").is_none());
    assert_eq!(n.kept().len(), 1);
}

/// What the copier tells before it sends a record with a generation: nothing for a key outside the
/// open prefixes, under a prefix with no claim segments, or with no claimable prefix; nothing for a
/// live claim; and, for a lapsed one, one read of the claim object for the lapse, which learns of
/// the higher generation that took it.
#[tokio::test]
async fn the_hook_reads_the_claim_object_once_after_the_claim_lapsed() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let claims = Arc::new(claims_of("node-a", &store, &boot));
    let hook = Fencing::of(&claims, &open_prefixes());
    for key in ["elsewhere/a", "plain/a", "wb/a"] {
        hook.before_copy(key, 2).await;
    }
    assert_eq!(store.calls(Op::Get), 0);
    claims.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap();
    let claimed = reads(&store);
    hook.before_copy("wb/t1/a", 2).await;
    assert_eq!(reads(&store), claimed, "a live claim reads nothing");

    boot.advance(Duration::from_millis(MINUTE));
    let m = claims_of("node-b", &store, &boot);
    assert_eq!(m.claim(PREFIX, Asked::At(3), MINUTE).await.unwrap(), 3);
    let moved = reads(&store);
    for _ in 0..2 {
        hook.before_copy("wb/t1/a", 2).await;
        hook.before_copy("wb/t1/b", 2).await;
    }
    assert_eq!(reads(&store), moved + 1, "once for the lapse");
    assert_eq!(claims.superseded(PREFIX), Some(3));
}
