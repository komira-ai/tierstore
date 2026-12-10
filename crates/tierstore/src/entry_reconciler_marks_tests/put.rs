//! The copier over a marker that names its object (`put`, the write token of the object of a put
//! whose marker was written beside it): it copies and clears once hot holds that object, and
//! otherwise waits as for an orphan (`orphan_after`) and then copies what hot holds. The landing
//! of a put's object after its marker is written into the hot tier by hand, with the token the
//! marker names, at the point of the copier's pass the test chooses.

use super::*;
use crate::{BodyDigests, PutKind};

const ORPHAN_AFTER: Duration = Duration::from_secs(120);

/// The write token of the put the markers of these tests name, and its 32 hex digits.
const TOKEN: [u8; 16] = [7; 16];
const TOKEN_HEX: &str = "07070707070707070707070707070707";

/// A `DIRTY` marker that names the object of the put whose token is [`TOKEN`].
fn named(key: &str) -> Marker {
    let mut marker = dirty(key);
    marker.put = Some(TOKEN_HEX.to_owned());
    marker
}

/// The object of the put named by [`TOKEN`] lands in hot over whatever hot holds for `key`.
async fn land(rig: &Rig, key: &str, text: &'static str) {
    rig.hot.delete(key).await.ok();
    let len = u64::try_from(text.len()).unwrap();
    let chunk = futures::stream::once(async move { Ok::<_, Error>(bytes(text)) });
    let digests = BodyDigests {
        write_token: Some(TOKEN),
        ..BodyDigests::default()
    };
    let put =
        rig.hot
            .put_stream_digested(key, Some(len), Box::pin(chunk), PutKind::Creates, digests);
    put.await.unwrap();
}

/// Asserts that a marker naming a put whose object has not landed, over a key hot and cold already
/// hold alike (the put's marker landed before its object), is not cleared by the copier, which
/// writes nothing to cold; and that once the object lands with the token the marker names, the
/// next pass copies it and clears the marker, so cold ends with the put's object.
/// Catches: a copier that clears the marker of an overwrite whose object is still in flight, and
/// leaves cold behind hot with no marker left.
#[tokio::test]
async fn a_copier_does_not_clear_a_marker_whose_object_has_not_landed() {
    let rig = Rig::with_md5_tags();
    rig.activate().await;
    rig.hot.put("k", bytes("old")).await.unwrap();
    rig.cold.put("k", bytes("old")).await.unwrap();
    let a = rig.plant(named("k")).await;
    let mut leader = rig.leader("r1");

    assert_eq!(leader.step().await, report(0, 1));
    assert_eq!(rig.seen("k").await.map(|seen| seen.tag), Some(a.tag));
    assert_eq!(rig.cold_calls.calls(Op::Put), 0);
    assert_eq!(rig.cold_calls.calls(Op::PutIfMatch), 0);

    land(&rig, "k", "the put's object").await;
    assert_eq!(leader.step().await, report(1, 0));
    assert_eq!(rig.shape("k").await, None);
    assert_eq!(rig.cold_body("k").await, Some(bytes("the put's object")));
}

/// Asserts that when the object of the put a marker names lands after the copier's hot HEAD of a
/// pass (which saw the old object, equal to cold), that pass does not clear the marker, and a
/// later pass copies the put's object: hot and cold end alike with no marker.
/// Catches: the hole of an overwrite whose marker and object are sent together, where the copier
/// clears on the old object and the new one lands with no marker left to copy it.
#[tokio::test]
async fn an_overwrite_whose_object_lands_after_the_copier_read_hot_is_copied() {
    let rig = Rig::with_md5_tags();
    rig.activate().await;
    rig.hot.put("k", bytes("old")).await.unwrap();
    rig.cold.put("k", bytes("old")).await.unwrap();
    rig.plant(named("k")).await;
    let gated = Arc::new(GateBackend::new(rig.hot_calls.clone()));
    let gate = gated.gate(Op::Head, "k", Phase::Post);
    let mut leader = rig.leader_over(gated, rig.cold_calls.clone(), "r1");

    let mut step = Box::pin(leader.step());
    park(&mut step, &gate).await;
    land(&rig, "k", "the put's object").await;
    gate.release();
    assert_eq!(step.await, report(0, 1));
    assert!(rig.seen("k").await.is_some());

    assert_eq!(leader.step().await, report(1, 0));
    assert_eq!(rig.shape("k").await, None);
    assert_eq!(rig.cold_body("k").await, Some(bytes("the put's object")));
    assert_eq!(rig.hot_body("k").await, rig.cold_body("k").await);
}

/// Asserts that a marker naming a put whose object never lands, over a hot object of another write
/// that cold lacks, is left alone (cold not written) until `orphan_after` has passed with the
/// marker unchanged, and that the pass at `orphan_after` copies what hot holds and clears it.
/// Catches: a wait that never ends, and one that ends early.
#[tokio::test]
async fn a_marker_whose_put_never_lands_is_copied_and_cleared_after_orphan_after() {
    let rig = Rig::with_md5_tags();
    rig.activate().await;
    rig.hot.put("k", bytes("another write")).await.unwrap();
    rig.cold.put("k", bytes("old")).await.unwrap();
    rig.plant(named("k")).await;
    let mut leader = rig.leader("r1");

    assert_eq!(leader.step().await, report(0, 1));
    rig.pass(ORPHAN_AFTER - Duration::from_millis(1));
    assert_eq!(leader.step().await, report(0, 1));
    assert_eq!(rig.cold_calls.calls(Op::Put), 0);
    assert_eq!(rig.cold_calls.calls(Op::PutIfMatch), 0);
    assert_eq!(rig.cold_body("k").await, Some(bytes("old")));

    rig.pass(Duration::from_millis(1));
    assert_eq!(leader.step().await, report(1, 0));
    assert_eq!(rig.shape("k").await, None);
    assert_eq!(rig.cold_body("k").await, Some(bytes("another write")));
}

/// Asserts that a marker naming a put whose object hot already holds (the HEAD gives the token
/// the marker names) is copied and cleared in the first pass, as a marker that names nothing is.
#[tokio::test]
async fn a_marker_whose_object_landed_is_copied_and_cleared_at_once() {
    let rig = Rig::with_md5_tags();
    rig.activate().await;
    land(&rig, "k", "the put's object").await;
    rig.cold.put("k", bytes("old")).await.unwrap();
    rig.plant(named("k")).await;
    let mut leader = rig.leader("r1");

    assert_eq!(leader.step().await, report(1, 0));
    assert_eq!(rig.shape("k").await, None);
    assert_eq!(rig.cold_body("k").await, Some(bytes("the put's object")));
}

/// Asserts that a marker naming a put, with no hot object at all, is the orphan it was before the
/// marker named anything: left alone until `orphan_after`, then cleared with cold untouched.
#[tokio::test]
async fn a_marker_naming_a_put_with_no_hot_object_waits_as_an_orphan() {
    let rig = Rig::with_md5_tags();
    rig.activate().await;
    rig.cold.put("k", bytes("old")).await.unwrap();
    rig.plant(named("k")).await;
    let mut leader = rig.leader("r1");

    assert_eq!(leader.step().await, report(0, 1));
    rig.pass(ORPHAN_AFTER - Duration::from_millis(1));
    assert_eq!(leader.step().await, report(0, 1));
    rig.pass(Duration::from_millis(1));
    assert_eq!(leader.step().await, report(1, 0));
    assert_eq!(rig.shape("k").await, None);
    assert_eq!(rig.cold_body("k").await, Some(bytes("old")));
    assert_eq!(rig.cold_calls.calls(Op::Put), 0);
    assert_eq!(rig.cold_calls.calls(Op::PutIfMatch), 0);
}

/// The write token the cold object of `key` was written with, if any.
async fn cold_token(rig: &Rig, key: &str) -> Option<String> {
    rig.cold.head(key).await.unwrap().write_token
}

/// Asserts that the copier writes the hot object's write token with its cold copy, so that a HEAD
/// of cold gives the token a HEAD of hot gives: for a key cold lacks (a create-only write, one
/// `Put`) and for one cold holds with other bytes (a write on cold's tag, one `PutIfMatch`).
/// Catches: a cold copy without the token (an object whose identity changes when it is evicted),
/// and a copy that sends the token on one of the two writes only.
#[tokio::test]
async fn the_copier_writes_the_write_token_of_the_hot_object_with_its_cold_copy() {
    for cold_holds in [false, true] {
        let rig = Rig::new();
        rig.activate().await;
        land(&rig, "k", "the put's object").await;
        if cold_holds {
            rig.cold.put("k", bytes("old")).await.unwrap();
        }
        rig.plant(named("k")).await;
        let mut leader = rig.leader("r1");

        assert_eq!(leader.step().await, report(1, 0), "cold holds {cold_holds}");
        assert_eq!(rig.shape("k").await, None, "cold holds {cold_holds}");
        let cold = rig.cold_body("k").await;
        assert_eq!(
            cold,
            Some(bytes("the put's object")),
            "cold holds {cold_holds}"
        );
        let token = cold_token(&rig, "k").await;
        assert_eq!(token.as_deref(), Some(TOKEN_HEX), "cold holds {cold_holds}");
        let (creates, replaces) = if cold_holds { (0, 1) } else { (1, 0) };
        assert_eq!(
            rig.cold_calls.calls(Op::Put),
            creates,
            "cold holds {cold_holds}"
        );
        assert_eq!(
            rig.cold_calls.calls(Op::PutIfMatch),
            replaces,
            "cold holds {cold_holds}"
        );
    }
}

/// Asserts that where cold holds the same bytes as hot (one MD5 tag on both) but not hot's write
/// token, the copier does not take them for a copy already made: it writes the object again on
/// cold's tag, with the token, and clears the marker. A copy that holds the token as well is taken
/// for made, and nothing is written.
/// Catches: a cold copy that keeps an older write's token after a put of the same bytes, so the
/// key shows another `ETag` once it is evicted.
#[tokio::test]
async fn a_cold_copy_of_the_same_bytes_without_the_token_is_written_again() {
    let rig = Rig::with_md5_tags();
    rig.activate().await;
    land(&rig, "k", "same bytes").await;
    rig.cold.put("k", bytes("same bytes")).await.unwrap();
    rig.plant(named("k")).await;
    let mut leader = rig.leader("r1");

    assert_eq!(leader.step().await, report(1, 0));
    assert_eq!(rig.cold_calls.calls(Op::PutIfMatch), 1);
    assert_eq!(cold_token(&rig, "k").await.as_deref(), Some(TOKEN_HEX));

    rig.plant(named("k")).await;
    let again = leader.step().await;
    assert!(again.failed.is_empty(), "{:?}", again.failed);
    assert_eq!(rig.cold_calls.calls(Op::PutIfMatch), 1);
    assert_eq!(rig.cold_calls.calls(Op::Put), 0);
    assert_eq!(rig.shape("k").await, None);
}

/// Asserts that where cold keeps no write tokens (`keeps_write_tokens` is false), the same bytes
/// on both tiers (one MD5 tag) are a copy already made though cold's object has no token and
/// hot's has one: the copier writes nothing to cold and clears the marker, and cold's object is
/// left as it was, with no token.
/// Catches: a copier that asks a token of a cold tier that cannot keep one, and so writes the
/// object again at every pass, never taking it for copied.
#[tokio::test]
async fn a_cold_tier_without_write_tokens_takes_the_same_bytes_for_a_copy_already_made() {
    let rig = Rig::with_md5_tags();
    rig.activate().await;
    land(&rig, "k", "same bytes").await;
    rig.cold.put("k", bytes("same bytes")).await.unwrap();
    rig.plant(named("k")).await;
    let cold = Arc::new(FaultyBackend::new(rig.cold.clone()).without_write_tokens());
    let mut leader = rig.leader_over(rig.hot_calls.clone(), cold.clone(), "r1");

    assert_eq!(leader.step().await, report(1, 0));
    assert_eq!(rig.shape("k").await, None);
    assert_eq!(cold.calls(Op::Put), 0);
    assert_eq!(cold.calls(Op::PutIfMatch), 0);
    assert_eq!(cold_token(&rig, "k").await, None);
    assert_eq!(rig.cold_body("k").await, Some(bytes("same bytes")));
}
