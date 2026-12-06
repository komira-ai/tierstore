//! The plain put over a hot tier that judges `If-Match` on a DELETE and keeps write tokens
//! (`docs/design/hot-tier-at-store-speed.md`, 4.1): the object, a plain PUT carrying a fresh write
//! token, and the create of its `DIRTY` marker naming that token go out together, and nothing is
//! sent before them.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::overwrite::PutClaim;
use super::plain_put_tests::{Rig, body, held, marker, until_parked};
use crate::{
    Backend, EntryReconciler, EntryReconcilerConfig, Marker, MarkerState, MarkerWhy, Op, Phase,
    ReconcilerConfig, RecordingSleeper, Sleeper,
};

/// A wait that never ends, for the renewal timer of the leader's lease.
struct Pending;

#[async_trait]
impl Sleeper for Pending {
    async fn sleep(&self, _duration: Duration) {
        std::future::pending::<()>().await;
    }
}

/// A leader `r1` over the rig's three memory stores, working the markers of `hot-marks`.
fn leader(rig: &Rig) -> EntryReconciler {
    let mut base = ReconcilerConfig::new("r1", 1 << 20, rig.hot_mem.clock());
    base.mono = rig.mono.clone();
    base.sleeper = Arc::new(Pending);
    let mut config = EntryReconcilerConfig::new(base);
    config.waiter = Arc::new(RecordingSleeper::new());
    EntryReconciler::new(rig.hot_mem.clone(), rig.cold_mem.clone(), config)
        .with_marks(rig.marks_mem.clone(), "hot-marks")
        .expect("the default settings hold together")
}

fn calls(list: &[(Op, &str)]) -> Vec<(Op, String)> {
    list.iter()
        .map(|(op, key)| (*op, (*key).to_owned()))
        .collect()
}

/// Asserts that a plain put of a key hot and cold hold sends nothing before its two writes and
/// sends them together: when the marker create is held before it reaches the marks bucket, the
/// object write has already reached hot and is the one request hot has seen (no HEAD, no marker
/// read, no lock before it); while that write is held after the store took it, the marks bucket
/// has seen nothing. The object write replaces "old" (it is neither create-only nor `If-Match`)
/// and carries a write token of 32 hex digits, the marker is created `DIRTY` naming that token,
/// cold is never asked, and the answer's tag is the hot object's. For a held and a streamed body.
/// Catches: a HEAD, a marker read or a lock before the writes; a create-only or `If-Match` object
/// write; a marker that names no token or another one.
#[tokio::test]
async fn a_plain_put_sends_its_object_and_its_marker_in_one_wave_and_nothing_before() {
    for stream in [false, true] {
        let rig = Rig::new().await;
        rig.seed_hot("k", "old").await;
        rig.seed_cold("k", "old").await;
        let marker_create = rig.marks.gate(Op::Put, "k", Phase::Pre);
        let object_write = rig.hot.gate(Op::Put, "k", Phase::Post);
        let mut put = Box::pin(rig.put_kind("k", "new", stream));

        until_parked(&marker_create, &mut put).await;
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        object_write.parked().await;
        assert!(rig.marks_log().is_empty(), "stream {stream}");
        assert!(rig.marker("k").await.is_none(), "stream {stream}");
        assert_eq!(
            rig.hot_text("k").await.as_deref(),
            Some("new"),
            "stream {stream}"
        );
        let token = rig.hot_mem.head("k").await.unwrap().write_token;
        let token = token.expect("the object carries a write token");
        assert_eq!(token.len(), 32, "stream {stream}");
        assert!(
            token.bytes().all(|b| b.is_ascii_hexdigit()),
            "stream {stream}"
        );

        assert!(object_write.release());
        assert!(marker_create.release());
        let done = put.await.unwrap();
        assert!(done.wrote, "stream {stream}");
        assert_eq!(done.tag, Some(rig.hot_tag("k").await), "stream {stream}");

        let made = rig.marker("k").await.unwrap();
        let shape = (made.st, made.gone, made.dirty);
        assert_eq!(shape, (MarkerState::Dirty, false, true), "stream {stream}");
        assert_eq!(made.put.as_deref(), Some(token.as_str()), "stream {stream}");
        assert_eq!(rig.marks_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert!(rig.cold_faults.call_log().is_empty(), "stream {stream}");
    }
}

/// Asserts that two proxies putting one key do not wait on each other: with p1's object write held
/// before it reaches hot, p2's put is answered with no pause asked (a wait on a lock of p1 would
/// ask one) and hot holds p2's object; then p1's write is released, p1 is answered too and hot
/// holds p1's object, the one it took last. The leader's copier then clears the marker, waiting
/// `orphan_after` if the marker names the object that lost, and cold ends with the bytes hot kept.
/// Catches: a plain put that takes `LOCK(OVERWRITE)` and replaces by `If-Match`, so that the
/// second writer waits for the first; a copier that clears before the last object landed.
#[tokio::test]
async fn two_plain_puts_of_one_key_from_two_proxies_both_succeed_and_cold_ends_with_the_one_hot_kept()
 {
    let rig = Rig::new().await;
    rig.hot_mem.clock().set(6_000_000);
    let other = rig.another_proxy("p2").await;
    rig.seed_hot("k", "old").await;
    rig.seed_cold("k", "old").await;
    rig.pacer.stop_after(0);
    let object = rig.hot.gate(Op::Put, "k", Phase::Pre);
    let replaced = rig.hot.gate(Op::PutIfMatch, "k", Phase::Pre);

    let first = rig.proxy.clone();
    let mut one = tokio::spawn(async move {
        first
            .put_plain("k", held("one"), &PutClaim::default())
            .await
    });
    tokio::select! {
        () = object.parked() => {}
        () = replaced.parked() => panic!("p1 replaced under a lock instead of a plain PUT"),
        done = &mut one => panic!("p1 ended before its object write was held: {done:?}"),
    }
    assert!(
        rig.hot_log().is_empty(),
        "p1 sent nothing to hot before its object write"
    );

    let claim = PutClaim::default();
    let mut two = Box::pin(other.put_plain("k", held("two"), &claim));
    tokio::select! {
        done = &mut two => assert!(done.unwrap().wrote),
        () = rig.pacer.reached() => panic!("p2 waited on p1: {:?}", rig.pacer.asked()),
    }
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("two"));

    assert!(object.release());
    assert!(one.await.unwrap().unwrap().wrote);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("one"));

    let mut leader = leader(&rig);
    for _ in 0..4 {
        let step = leader.step().await;
        assert!(step.failed.is_empty(), "{:?}", step.failed);
        if rig.marker("k").await.is_none() {
            break;
        }
        rig.mono.advance(Duration::from_secs(121));
    }
    assert!(
        rig.marker("k").await.is_none(),
        "the copier cleared the marker"
    );
    assert_eq!(rig.cold_text("k").await.as_deref(), Some("one"));
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("one"));
}

/// Asserts that a plain put that meets another actor's `LOCK(DELETE)` writes its object at once
/// (hot holds it while the lock stands, and it is the one request hot has seen), waits only on the
/// marker, and once the lock has ended reads hot once, finds its object and is answered 200 with
/// the marker `DIRTY`. For a held and a streamed body.
/// Catches: a put that waits for the lock before it writes its object, and one that answers
/// before the lock has ended.
#[tokio::test]
async fn a_plain_put_that_meets_a_delete_lock_waits_and_answers_200() {
    for stream in [false, true] {
        let rig = Rig::new().await;
        rig.seed_hot("k", "old").await;
        rig.seed_cold("k", "old").await;
        let lock = Marker {
            why: Some(MarkerWhy::Delete),
            ..marker("k", MarkerState::Lock, false, Some("them"))
        };
        rig.seed_marker(&lock).await;
        rig.pacer.hold(Duration::from_millis(20));
        let mut put = Box::pin(rig.put_kind("k", "new", stream));
        tokio::select! {
            () = rig.pacer.slept(1) => {}
            done = &mut put => panic!("the put ended while the delete lock stood: {done:?}"),
        }
        assert_eq!(
            rig.hot_text("k").await.as_deref(),
            Some("new"),
            "stream {stream}"
        );
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert_eq!(rig.marker("k").await, Some(lock), "stream {stream}");

        rig.marks_mem.delete("k").await.unwrap();
        let released = marker("k", MarkerState::Dirty, false, None);
        rig.seed_marker(&released).await;
        rig.pacer.open();
        let done = put.await.unwrap();
        assert!(done.wrote, "stream {stream}");
        let shape = rig.shape("k").await;
        let dirty = Some((MarkerState::Dirty, false, true, None, None));
        assert_eq!(shape, dirty, "stream {stream}");
        assert_eq!(
            rig.hot_text("k").await.as_deref(),
            Some("new"),
            "stream {stream}"
        );
        let expected = calls(&[(Op::Put, "k"), (Op::Head, "k")]);
        assert_eq!(rig.hot_log(), expected, "stream {stream}");
    }
}

/// Asserts that a plain put over a deleted key whose cold copy is not removed yet (`DIRTY`,
/// `gone`) sends its object write first and alone to hot, finds the marker by its create, moves
/// it to `DIRTY` by a swap that keeps `gone`, and that a read then returns the new object. For a
/// held and a streamed body.
/// Catches: a put that clears `gone` (a reader that misses hot would serve the stale cold copy),
/// and a HEAD before the write.
#[tokio::test]
async fn a_plain_put_keeps_gone_when_it_meets_a_tombstone() {
    for stream in [false, true] {
        let rig = Rig::new().await;
        rig.seed_cold("k", "old").await;
        let tombstone = marker("k", MarkerState::Dirty, true, None);
        rig.seed_marker(&tombstone).await;
        let done = rig.put_kind("k", "new", stream).await.unwrap();
        assert!(done.wrote, "stream {stream}");
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        let marks = calls(&[(Op::Put, "k"), (Op::Get, "k"), (Op::PutIfMatch, "k")]);
        assert_eq!(rig.marks_log(), marks, "stream {stream}");
        let shape = rig.shape("k").await;
        let kept = Some((MarkerState::Dirty, true, true, None, None));
        assert_eq!(shape, kept, "stream {stream}");
        let read = rig.proxy.get("k", None).await.unwrap();
        assert_eq!(read, body("new"), "stream {stream}");
    }
}
