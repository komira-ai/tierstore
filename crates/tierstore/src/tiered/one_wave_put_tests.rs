//! The plain put over a hot tier that judges `If-Match` on a DELETE and keeps write tokens
//! (`docs/design/hot-tier-at-store-speed.md`, 4.1): the object, a plain PUT carrying a fresh write
//! token, and the create of its `DIRTY` marker naming that token go out together, and nothing is
//! sent before them.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream;

use super::overwrite::{PutBody, PutClaim};
use super::plain_put_tests::{MARKS_FORMAT, Rig, body, chunks, held, marker, settle, until_parked};
use crate::{
    Backend, EntryReconciler, EntryReconcilerConfig, Error, FaultyBackend, GateBackend, Marker,
    MarkerState, MarkerWhy, Op, Phase, ReconcilerConfig, RecordingSleeper, Sleeper,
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
pub(super) fn leader(rig: &Rig) -> EntryReconciler {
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

/// Asserts that a plain put of a key neither the hot tier nor the marks bucket holds sends its
/// object write to hot and the create of its marker to the marks bucket and nothing else: no hot
/// HEAD, no marker read, no request to the cold tier. The answer is the tag of the hot object, and
/// the marker is `DIRTY`, not `gone`, and names the write token the hot object carries. For a held
/// and a streamed body.
/// Catches: a HEAD, a read or a lock before the two writes, a request to the cold tier, and a
/// marker that names no object.
#[tokio::test]
async fn a_plain_put_of_a_new_key_sends_its_object_and_its_marker_and_never_asks_cold() {
    for stream in [false, true] {
        let rig = Rig::new().await;
        let done = rig.put_kind("k", "new", stream).await.unwrap();
        assert!(done.wrote, "stream {stream}");
        assert_eq!(done.tag, Some(rig.hot_tag("k").await), "stream {stream}");
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert_eq!(rig.marks_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert!(rig.cold_faults.call_log().is_empty(), "stream {stream}");
        assert_eq!(
            rig.hot_text("k").await.as_deref(),
            Some("new"),
            "stream {stream}"
        );

        let token = rig.hot_mem.head("k").await.unwrap().write_token;
        let token = token.expect("the object carries a write token");
        let made = rig.marker("k").await.unwrap();
        let shape = (made.st, made.gone, made.dirty);
        assert_eq!(shape, (MarkerState::Dirty, false, true), "stream {stream}");
        assert_eq!(made.put.as_deref(), Some(token.as_str()), "stream {stream}");
    }
}

/// Asserts that a plain put whose hot tier answers no tag to the write (a store whose answer has
/// none) is acknowledged with no tag, so that the front asks with one HEAD after it, and that the
/// object and its marker are written as for any other put.
/// Catches: a put that invents a tag, or one that treats the missing tag as a failure.
#[tokio::test]
async fn a_plain_put_over_a_hot_tier_that_answers_no_tag_is_acknowledged_with_none() {
    let wrap = |hot: Arc<GateBackend>| -> Arc<dyn Backend> {
        Arc::new(FaultyBackend::new(hot).without_answers())
    };
    let rig = Rig::over(MARKS_FORMAT, false, |_| {}, wrap).await;
    let done = rig.put("k", "new").await.unwrap();
    assert_eq!(done.tag, None);
    assert!(done.wrote);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("new"));
    assert_eq!(rig.marks_log(), calls(&[(Op::Put, "k")]));
    assert!(rig.marker("k").await.is_some());
}

/// Asserts that a plain put whose object write the hot tier refuses for good (an error that is not
/// an unanswered request) is answered with that error, leaves the object the key held, and removes
/// the marker it made: its marker is made, moved to `CLEARING` and deleted, and none stands. The
/// cold tier is not asked. For a held and a streamed body.
/// Catches: a refused put that leaves a `DIRTY` marker for a copier to find nothing behind, and
/// one that answers with another error.
#[tokio::test]
async fn a_plain_put_whose_object_write_fails_removes_the_marker_it_made() {
    for stream in [false, true] {
        let rig = Rig::new().await;
        rig.seed_hot("k", "old").await;
        let refused = Error::Denied("the store said no".to_owned());
        rig.hot_faults.fail_next_on(Op::Put, "k", refused.clone());

        let put = rig.put_kind("k", "new", stream).await;
        assert_eq!(put, Err(refused), "stream {stream}");
        assert_eq!(
            rig.hot_text("k").await.as_deref(),
            Some("old"),
            "stream {stream}"
        );
        assert_eq!(rig.marker("k").await, None, "stream {stream}");
        let marks = calls(&[(Op::Put, "k"), (Op::PutIfMatch, "k"), (Op::Delete, "k")]);
        assert_eq!(rig.marks_log(), marks, "stream {stream}");
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert!(rig.cold_faults.call_log().is_empty(), "stream {stream}");
    }
}

/// Asserts that a plain put whose body ends with an error is answered with that error, that the
/// store keeps the object it held, and that the marker the put made is removed: the bytes taken
/// from a body that failed cannot have landed.
/// Catches: a body error that is taken for a write that may have landed, which leaves the marker.
#[tokio::test]
async fn a_plain_put_whose_body_fails_removes_the_marker_it_made_and_keeps_the_object() {
    let rig = Rig::new().await;
    rig.seed_hot("k", "old").await;
    let items: [Result<Bytes, Error>; 2] = [Ok(body("ab")), Err(Error::Other("cut".to_owned()))];
    let broken = PutBody::Stream {
        len: Some(4),
        body: stream::iter(items).boxed(),
    };

    let put = rig.proxy.put_plain("k", broken, &PutClaim::default()).await;
    assert_eq!(put, Err(Error::Other("cut".to_owned())));
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("old"));
    assert_eq!(rig.marker("k").await, None);
    let marks = calls(&[(Op::Put, "k"), (Op::PutIfMatch, "k"), (Op::Delete, "k")]);
    assert_eq!(rig.marks_log(), marks);
}

/// Asserts that a plain put whose object write is not answered (the store may have taken it) is
/// answered `Unavailable` with the text that says so, and keeps the marker it made, which names
/// the write token of the object that may have landed (32 hex digits): the copier decides what it
/// stands for. Nothing else is written, and the cold tier is not asked. For a held and a streamed
/// body, and for the two errors that mean "not answered".
/// Catches: a put that removes its marker while its object may have landed, and one that is
/// acknowledged.
#[tokio::test]
async fn a_plain_put_whose_object_write_may_have_landed_keeps_its_marker_and_is_unavailable() {
    let lost = [
        (
            Error::Unavailable("lost".to_owned()),
            "the object may not have landed: backend unavailable: lost for k; retry later",
        ),
        (
            Error::Other("lost".to_owned()),
            "the object may not have landed: backend error: lost for k; retry later",
        ),
    ];
    for stream in [false, true] {
        for (error, text) in &lost {
            let rig = Rig::new().await;
            rig.seed_hot("k", "old").await;
            rig.hot_faults.fail_next_on(Op::Put, "k", error.clone());

            let put = rig.put_kind("k", "new", stream).await;
            let said = Error::Unavailable((*text).to_owned());
            assert_eq!(put, Err(said), "stream {stream} {error:?}");
            let kept = rig.marker("k").await.expect("the marker stays");
            let shape = (kept.st, kept.gone, kept.dirty);
            assert_eq!(shape, (MarkerState::Dirty, false, true), "{error:?}");
            let named = kept.put.expect("the marker names the put's object");
            assert_eq!(named.len(), 32, "{error:?}");
            assert!(named.bytes().all(|b| b.is_ascii_hexdigit()), "{error:?}");
            assert_eq!(rig.marks_log(), calls(&[(Op::Put, "k")]), "{error:?}");
            assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "{error:?}");
            assert!(rig.cold_faults.call_log().is_empty(), "{error:?}");
        }
    }
}

/// Asserts that a plain put made while the marks bucket is down writes its object (the one-wave put
/// writes it before it reads any marker), tries to write the marker again, pausing 100 ms, 200 ms,
/// 400 ms and 800 ms between the tries (the pauses of `step_retry`, doubled), until
/// `marker_deadline` (1 s here) has passed on the monotonic clock the pauses move, and is then
/// answered `Unavailable` with the text that says the marker could not be written. The marks
/// bucket holds no marker, the hot tier holds the object, and the cold tier is not asked.
/// Catches: a put that is acknowledged without a marker, one that gives up at the first failure,
/// and one that tries for ever.
#[tokio::test]
async fn a_plain_put_while_the_marks_bucket_is_down_writes_the_object_and_is_unavailable_after_marker_deadline()
 {
    let rig = Rig::with(MARKS_FORMAT, |config| {
        config.marks_put.marker_deadline = Duration::from_secs(1);
    })
    .await;
    rig.seed_hot("k", "old").await;
    rig.pacer.tick();
    rig.marks_faults.set_down(true);

    let put = rig.put("k", "new").await;
    let why = "the marker could not be written: backend unavailable: Get failed on purpose \
               for k; retry later";
    assert_eq!(put, Err(Error::Unavailable(why.to_owned())));
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("new"));
    assert_eq!(rig.marker("k").await, None);
    assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]));
    assert!(rig.cold_faults.call_log().is_empty());

    let pauses = [100, 200, 400, 800].map(Duration::from_millis);
    assert_eq!(rig.pacer.asked(), pauses);
    // The create, the read that settles it, and one read for each of the five tries.
    let mut marks = calls(&[(Op::Put, "k")]);
    marks.extend(calls(&[(Op::Get, "k"); 6]));
    assert_eq!(rig.marks_log(), marks);
}

/// Asserts that a plain put whose marker create fails once while the object lands marks again and is
/// acknowledged: the marker is read (none), created `DIRTY` and the answer is the tag of the object,
/// with no pause. That marker names no object (what it marks has landed).
/// Catches: a put that is answered `Unavailable` for one failed write of a marker it can write again.
#[tokio::test]
async fn a_plain_put_whose_marker_create_fails_once_writes_the_marker_again_and_is_acknowledged() {
    let rig = Rig::new().await;
    rig.marks_faults.fail_next(Op::Put, 1);

    let done = rig.put("k", "new").await.unwrap();
    assert!(done.wrote);
    assert_eq!(done.tag, Some(rig.hot_tag("k").await));
    let marks = calls(&[
        (Op::Put, "k"),
        (Op::Get, "k"),
        (Op::Get, "k"),
        (Op::Put, "k"),
    ]);
    assert_eq!(rig.marks_log(), marks);
    assert!(rig.pacer.asked().is_empty());
    let made = rig.marker("k").await.unwrap();
    let shape = (made.st, made.gone, made.dirty, made.put);
    assert_eq!(shape, (MarkerState::Dirty, false, true, None));
}

/// Checks that a plain put of `stream` or held `new` over a key hot holds, on `rig`, is the locked
/// overwrite: the hot tier is asked for its HEAD first (twice for a stream, whose tag is read
/// again under the lock) and then replaced by its tag, and the marks bucket is read and the lock
/// on the marker created (`Put`), then released `DIRTY` after the answer. Nothing is asked of the
/// cold tier.
async fn takes_the_lock(rig: &Rig, stream: bool) {
    rig.seed_hot("k", "old").await;
    let done = rig.put_kind("k", "new", stream).await.unwrap();
    settle().await;
    assert!(done.wrote, "stream {stream}");
    let hot = if stream {
        calls(&[(Op::Head, "k"), (Op::Head, "k"), (Op::PutIfMatch, "k")])
    } else {
        calls(&[(Op::Head, "k"), (Op::PutIfMatch, "k")])
    };
    assert_eq!(rig.hot_log(), hot, "stream {stream}");
    let marks = calls(&[(Op::Get, "k"), (Op::Put, "k"), (Op::PutIfMatch, "k")]);
    assert_eq!(rig.marks_log(), marks, "stream {stream}");
    assert_eq!(
        rig.hot_text("k").await.as_deref(),
        Some("new"),
        "stream {stream}"
    );
    let dirty = Some((MarkerState::Dirty, false, true, None, None));
    assert_eq!(rig.shape("k").await, dirty, "stream {stream}");
    assert!(rig.cold_faults.call_log().is_empty(), "stream {stream}");
}

/// Asserts that over a hot tier that does not judge `If-Match` on a DELETE
/// ([`Rig::locked`]) a plain put of a key hot holds is the locked overwrite, not the one-wave put:
/// hot is asked for its HEAD before any write, the marks bucket is read and the lock created, the
/// object is replaced by its tag, and the lock is released `DIRTY`. For a held and a streamed body.
/// Catches: a one-wave put sent over a store that could delete an object put after the look of
/// an eviction or a delete.
#[tokio::test]
async fn a_plain_put_over_a_hot_tier_without_conditional_delete_takes_the_lock() {
    for stream in [false, true] {
        let rig = Rig::locked().await;
        takes_the_lock(&rig, stream).await;
    }
}

/// Asserts that over a hot tier that keeps no write tokens a plain put is the locked overwrite as
/// well, though that tier judges `If-Match` on a DELETE: a marker could not name the object, so the
/// one-wave put is not sent. For a held and a streamed body.
/// Catches: a one-wave put whose marker names no object, which the copier could not tell from an
/// overwrite in flight.
#[tokio::test]
async fn a_plain_put_over_a_hot_tier_that_keeps_no_write_tokens_takes_the_lock() {
    for stream in [false, true] {
        let wrap = |hot: Arc<GateBackend>| -> Arc<dyn Backend> {
            Arc::new(FaultyBackend::new(hot).without_write_tokens())
        };
        let rig = Rig::over(MARKS_FORMAT, false, |_| {}, wrap).await;
        takes_the_lock(&rig, stream).await;
    }
}

/// Asserts that, with the landing off, a plain put the hot tier refuses with `Full`, over a key the
/// hot tier lacks and over one it holds, is answered as the hot tier's fullness (`Full` from the
/// library's `put_plain`, `SlowDown`, the S3 front's 503, from the front's `put_stream_replacing`),
/// that the object a key held is kept, and that no marker is left by a put that made its own: the
/// marker is made, moved to `CLEARING` and deleted. A marker that stood already is not touched.
/// The cold tier is not asked.
/// Catches: a refused put that leaves the marker it made, and one that removes a marker another
/// writer made.
#[tokio::test]
async fn a_plain_put_whose_hot_tier_is_full_is_503_and_leaves_no_marker() {
    let full = Error::Full("k".to_owned());
    let rig = Rig::new().await;
    rig.hot_faults.fail_next_on(Op::Put, "k", full.clone());
    assert_eq!(rig.put("k", "new").await, Err(full.clone()));
    assert_eq!(rig.hot_text("k").await, None);
    assert_eq!(rig.marker("k").await, None);
    let marks = calls(&[(Op::Put, "k"), (Op::PutIfMatch, "k"), (Op::Delete, "k")]);
    assert_eq!(rig.marks_log(), marks);
    assert!(rig.cold_faults.call_log().is_empty());

    let rig = Rig::new().await;
    rig.seed_hot("k", "old").await;
    let stood = marker("k", MarkerState::Dirty, false, None);
    rig.seed_marker(&stood).await;
    rig.hot_faults.fail_next_on(Op::Put, "k", full);
    let refused = rig
        .proxy
        .put_stream_replacing("k", Some(3), chunks(&["new"]), &PutClaim::default())
        .await;
    let busy = Error::SlowDown("the hot tier has no room: k".to_owned());
    assert_eq!(refused, Err(busy));
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("old"));
    assert_eq!(rig.marker("k").await, Some(stood));
    assert_eq!(rig.marks_log(), calls(&[(Op::Put, "k")]));
    assert!(rig.cold_faults.call_log().is_empty());
}

/// Asserts that with `emergency_cold_landing` on, the front's plain put (`put_stream_replacing`) that
/// the hot tier refuses with `Full` before a byte of the body is taken lands in the cold tier,
/// for a key hot lacks and for one it holds under a `DIRTY` marker: the answer has no tag, cold holds
/// the bytes, hot none, and no marker stands once the landing is settled. The marker the refused
/// object write left is removed before the landing (a key hot lacks), and a marker that stood is
/// locked by a swap and not created over. The requests are the one-wave put's refused write and
/// those of the landing.
/// Catches: a refused one-wave put that is not followed by the landing, and one that leaves
/// its marker for the landing to find.
#[tokio::test]
async fn a_plain_put_whose_hot_tier_is_full_lands_in_cold_and_leaves_the_marker_as_the_landing_does()
 {
    let landing = |config: &mut crate::ProxyConfig| config.emergency_cold_landing = true;
    let full = Error::Full("k".to_owned());
    let claim = PutClaim::default();

    let rig = Rig::with(MARKS_FORMAT, landing).await;
    rig.hot_faults.fail_next_on(Op::Put, "k", full.clone());
    let put = rig
        .proxy
        .put_stream_replacing("k", Some(3), chunks(&["new"]), &claim)
        .await;
    settle().await;
    assert_eq!(put, Ok(None));
    assert_eq!(rig.cold_text("k").await.as_deref(), Some("new"));
    assert_eq!(rig.hot_text("k").await, None);
    assert_eq!(rig.marker("k").await, None);
    assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k"), (Op::Head, "k")]));
    let marks = calls(&[
        (Op::Put, "k"),
        (Op::PutIfMatch, "k"),
        (Op::Delete, "k"),
        (Op::Get, "k"),
        (Op::Put, "k"),
        (Op::PutIfMatch, "k"),
        (Op::Delete, "k"),
    ]);
    assert_eq!(rig.marks_log(), marks);
    let cold = calls(&[(Op::Head, "k"), (Op::Put, "k")]);
    assert_eq!(rig.cold_faults.call_log(), cold);

    let rig = Rig::with(MARKS_FORMAT, landing).await;
    rig.seed_hot("k", "old").await;
    rig.seed_marker(&marker("k", MarkerState::Dirty, false, None))
        .await;
    rig.hot_faults.fail_next_on(Op::Put, "k", full);
    let put = rig
        .proxy
        .put_stream_replacing("k", Some(3), chunks(&["new"]), &claim)
        .await;
    settle().await;
    assert_eq!(put, Ok(None));
    assert_eq!(rig.cold_text("k").await.as_deref(), Some("new"));
    assert_eq!(rig.hot_text("k").await, None);
    assert_eq!(rig.marker("k").await, None);
    let hot = calls(&[(Op::Put, "k"), (Op::Head, "k"), (Op::Delete, "k")]);
    assert_eq!(rig.hot_log(), hot);
    let marks = calls(&[
        (Op::Put, "k"),
        (Op::Get, "k"),
        (Op::PutIfMatch, "k"),
        (Op::PutIfMatch, "k"),
        (Op::Delete, "k"),
    ]);
    assert_eq!(rig.marks_log(), marks);
}

/// Asserts that eight plain puts of one key, four from each of two proxies, whose object writes are
/// all held before they reach the hot tier and then let through one at a time, are all
/// acknowledged with no pause asked (none waits on another), that each write replaces the one
/// before it so that the object is the bytes of the write let through last, that one marker is
/// made and the other seven puts find it (`Put` eight times) and move it to `DIRTY` (seven reads
/// and seven swaps), and that it ends `DIRTY`.
/// Catches: a put that waits for another's lock, and a marker that is lost or left locked by
/// overlapping puts.
#[tokio::test]
async fn eight_overlapping_one_wave_puts_from_two_proxies_are_all_acknowledged_and_the_last_one_wins()
 {
    const BODIES: [&str; 8] = ["w0", "w1", "w2", "w3", "w4", "w5", "w6", "w7"];
    let rig = Rig::new().await;
    let other = rig.another_proxy("p2").await;
    let gates: Vec<_> = (0..BODIES.len())
        .map(|_| rig.hot.gate(Op::Put, "k", Phase::Pre))
        .collect();
    let mut puts = Vec::new();
    for (n, text) in BODIES.into_iter().enumerate() {
        let proxy = if n % 2 == 0 {
            rig.proxy.clone()
        } else {
            other.clone()
        };
        puts.push(tokio::spawn(async move {
            proxy.put_plain("k", held(text), &PutClaim::default()).await
        }));
    }
    for gate in &gates {
        gate.parked().await;
    }

    let mut order = Vec::new();
    for gate in &gates {
        assert!(gate.release());
        settle().await;
        order.push(rig.hot_text("k").await.unwrap());
    }
    for put in puts {
        assert!(put.await.unwrap().unwrap().wrote);
    }

    let mut written = order.clone();
    written.sort();
    assert_eq!(written, BODIES);
    assert_eq!(rig.hot_text("k").await.as_ref(), order.last());
    assert!(rig.pacer.asked().is_empty());
    assert_eq!(rig.marks_faults.calls(Op::Put), 8);
    assert_eq!(rig.marks_faults.calls(Op::Get), 7);
    assert_eq!(rig.marks_faults.calls(Op::PutIfMatch), 7);
    let dirty = Some((MarkerState::Dirty, false, true, None, None));
    assert_eq!(rig.shape("k").await, dirty);
}
