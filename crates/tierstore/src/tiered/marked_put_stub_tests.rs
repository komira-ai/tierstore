//! The create-only put on markers over a hot tier of stubs (one that judges `If-Match` on a DELETE
//! and keeps write tokens, which the memory backend of the rig does): it has no wave 1, so its two
//! writes are the first requests, and the hot store's own refusal of the key, an object or a stub,
//! is answered by the re-check of the marker. A body longer than `create_head_min_bytes` is
//! preceded by one hot HEAD. The put over a tier that holds no stubs, which sends wave 1, is in
//! `marked_put_wave_tests.rs`.

use crate::tiered::marked_put_rig::{Effect, MARKS_FORMAT, MarkRig, body, chunks, dirty, locked};
use crate::{Backend, Error, MarkerState, MarkerWhy, Op, Phase, Stub};

fn exists(key: &str) -> Error {
    Error::AlreadyExists(key.to_owned())
}

fn conflict(key: &str) -> Error {
    Error::Conflict(key.to_owned())
}

/// Leaves the stub of an evicted object at `key` of the hot tier of the rig.
async fn stub_at(rig: &MarkRig, key: &str) {
    let stub = Stub::of("tag-of-the-evicted-object", None);
    rig.hot_mem.put_stub(key, &stub, None).await.unwrap();
}

/// Asserts that a put of a new key with a small body, held or streamed, sends nothing before its
/// two writes: the hot tier is asked once (the object's create-only write), the marks bucket once
/// (the marker's create) and the cold tier never; the object lands and the marker is `DIRTY`,
/// `gone` false.
/// Catches: a hot HEAD, a cold HEAD or a marker read before the writes, which cost the latency of
/// a wave for a key that no stub can hold.
#[tokio::test]
async fn a_put_of_a_new_key_over_a_tier_of_stubs_sends_its_two_writes_and_nothing_before() {
    for stream in [false, true] {
        let rig = MarkRig::new().await;
        let put = if stream {
            rig.proxy.put_stream("k", Some(1), chunks(&["v"])).await
        } else {
            rig.proxy.put("k", body("v")).await
        };
        put.unwrap();

        assert_eq!(rig.hot_ops("k"), [Op::Put], "stream {stream}");
        assert_eq!(rig.marks_ops("k"), [Op::Put], "stream {stream}");
        assert!(rig.cold_ops("k").is_empty(), "stream {stream}");
        assert_eq!(rig.hot_mem.get("k", None).await.unwrap(), body("v"));
        let marker = rig.marker("k").await.unwrap();
        assert_eq!(marker.st, MarkerState::Dirty, "stream {stream}");
        assert!(!marker.gone, "stream {stream}");
    }
}

/// Asserts that a put whose body is longer than `create_head_min_bytes`, held or streamed, sends
/// one hot HEAD before its writes (the HEAD finds no object, so the put goes on), and nothing to
/// the cold tier and no marker read: the hot tier sees the HEAD and then the object's write, the
/// marks bucket only the marker's create.
/// Catches: a large body sent without the HEAD that would spare it, and a HEAD that reads the
/// marker or the cold tier too.
#[tokio::test]
async fn a_put_longer_than_create_head_min_bytes_sends_one_hot_head_before_its_writes() {
    for stream in [false, true] {
        let rig = MarkRig::tuned(MARKS_FORMAT, |config| {
            config.marks_put.create_head_min_bytes = 2;
        })
        .await;
        let put = if stream {
            rig.proxy.put_stream("k", Some(3), chunks(&["abc"])).await
        } else {
            rig.proxy.put("k", body("abc")).await
        };
        put.unwrap();

        assert_eq!(rig.hot_ops("k"), [Op::Head, Op::Put], "stream {stream}");
        assert_eq!(rig.marks_ops("k"), [Op::Put], "stream {stream}");
        assert!(rig.cold_ops("k").is_empty(), "stream {stream}");
        assert_eq!(rig.hot_mem.get("k", None).await.unwrap(), body("abc"));
    }
}

/// Asserts that a body exactly `create_head_min_bytes` long sends no HEAD, and nor does one whose
/// length is not known (a streamed put with no length, however low the limit is).
/// Catches: a HEAD for a body that is not longer than the limit, or one sent for a length that is
/// not known.
#[tokio::test]
async fn a_put_of_the_limit_or_of_no_known_length_sends_no_hot_head() {
    let rig = MarkRig::tuned(MARKS_FORMAT, |config| {
        config.marks_put.create_head_min_bytes = 2;
    })
    .await;
    rig.proxy.put("held", body("ab")).await.unwrap();
    let streamed = rig.proxy.put_stream("streamed", Some(2), chunks(&["ab"]));
    streamed.await.unwrap();
    assert_eq!(rig.hot_ops("held"), [Op::Put]);
    assert_eq!(rig.hot_ops("streamed"), [Op::Put]);

    let rig = MarkRig::tuned(MARKS_FORMAT, |config| {
        config.marks_put.create_head_min_bytes = 0;
    })
    .await;
    let unknown = rig.proxy.put_stream("u", None, chunks(&["abcdef"]));
    unknown.await.unwrap();
    assert_eq!(rig.hot_ops("u"), [Op::Put]);
    assert_eq!(rig.hot_mem.get("u", None).await.unwrap(), body("abcdef"));
}

/// Asserts that a large put whose HEAD finds an object is answered by the re-check and writes
/// nothing: 412 with no marker, 409 while a delete holds the key, and 412 for an object under a
/// `gone` marker (the key was recreated). The hot tier sees the HEAD (and, under `gone`, the
/// re-check's HEAD) and no write; the object is as it was.
/// Catches: a large body sent to a key the HEAD showed, and a re-check that answers 412 for a key a
/// delete holds.
#[tokio::test]
async fn a_large_put_whose_head_finds_an_object_is_answered_by_the_recheck() {
    let rig = MarkRig::tuned(MARKS_FORMAT, |config| {
        config.marks_put.create_head_min_bytes = 2;
    })
    .await;
    for key in ["k", "d", "g"] {
        rig.hot_mem.put(key, body("old")).await.unwrap();
    }
    rig.seed(&locked("d", MarkerWhy::Delete, false)).await;
    rig.seed(&dirty("g", true)).await;

    let put = rig.proxy.put_stream("k", Some(3), chunks(&["new"]));
    assert_eq!(put.await, Err(exists("k")));
    assert_eq!(rig.proxy.put("d", body("new")).await, Err(conflict("d")));
    assert_eq!(rig.proxy.put("g", body("new")).await, Err(exists("g")));

    assert_eq!(rig.hot_ops("k"), [Op::Head]);
    assert_eq!(rig.hot_ops("d"), [Op::Head]);
    assert_eq!(rig.hot_ops("g"), [Op::Head, Op::Head]);
    assert_eq!(rig.marks_ops("k"), [Op::Get]);
    assert_eq!(rig.marks_ops("d"), [Op::Get]);
    assert_eq!(rig.marks_ops("g"), [Op::Get]);
    for key in ["k", "d", "g"] {
        assert_eq!(rig.hot_mem.get(key, None).await.unwrap(), body("old"));
        assert!(rig.cold_ops(key).is_empty(), "{key}");
    }
    assert!(rig.marker("k").await.is_none());
}

/// Asserts that a large put whose HEAD finds a stub is answered by the re-check: 412 where no
/// marker says the key was deleted, and 409 under a `gone` marker (a delete removed the key and
/// has not removed its stub yet). Nothing is written; the stub stays.
/// Catches: a stub that a large put's HEAD takes for no object, and a `gone` marker over a stub
/// that is answered 412.
#[tokio::test]
async fn a_large_put_whose_head_finds_a_stub_is_412_or_409_under_a_gone_marker() {
    let rig = MarkRig::tuned(MARKS_FORMAT, |config| {
        config.marks_put.create_head_min_bytes = 2;
    })
    .await;
    stub_at(&rig, "k").await;
    stub_at(&rig, "g").await;
    rig.seed(&dirty("g", true)).await;

    let put = rig.proxy.put_stream("k", Some(3), chunks(&["new"]));
    assert_eq!(put.await, Err(exists("k")));
    assert_eq!(rig.proxy.put("g", body("new")).await, Err(conflict("g")));

    assert_eq!(rig.hot_ops("k"), [Op::Head]);
    assert_eq!(rig.hot_ops("g"), [Op::Head, Op::Head]);
    for key in ["k", "g"] {
        let kept = rig.hot_mem.head(key).await.unwrap();
        assert_eq!((kept.size, kept.stub.is_some()), (0, true), "{key}");
    }
    assert!(rig.marker("k").await.is_none());
}

/// Asserts that a large put whose HEAD fails is answered with that error, and writes nothing: no
/// object and no marker, and no other request to the hot tier or to the marks bucket.
/// Catches: a HEAD that fails open and lets the put go on.
#[tokio::test]
async fn a_large_put_whose_head_fails_is_that_error_and_writes_nothing() {
    let rig = MarkRig::tuned(MARKS_FORMAT, |config| {
        config.marks_put.create_head_min_bytes = 2;
    })
    .await;
    let failure = Error::Other("x".to_owned());
    rig.hot_faults.fail_next_with(Op::Head, failure.clone());
    assert_eq!(rig.proxy.put("k", body("abc")).await, Err(failure));
    assert_eq!(rig.hot_ops("k"), [Op::Head]);
    assert!(rig.marks_ops("k").is_empty());
    assert!(!rig.hot_has("k").await);
    assert!(rig.marker("k").await.is_none());
}

/// Asserts that a small create-only put of a key the hot tier holds as an object is 412 by the
/// hot store's own refusal of the write, and 409 where a lock for a delete holds the key: the hot
/// tier sees the one write, the object is as it was, and the marker the put made is removed (by a
/// change to `CLEARING` and a delete) after the re-check read it; the lock of the delete is not
/// touched.
/// Catches: a refusal that is not answered by the re-check, and a marker left by a put that lost.
#[tokio::test]
async fn a_small_create_only_put_of_a_hot_object_is_refused_by_the_hot_store_and_removes_its_marker()
 {
    let rig = MarkRig::new().await;
    rig.hot_mem.put("k", body("old")).await.unwrap();
    rig.hot_mem.put("d", body("old")).await.unwrap();
    let lock = locked("d", MarkerWhy::Delete, false);
    rig.seed(&lock).await;

    assert_eq!(rig.proxy.put("k", body("new")).await, Err(exists("k")));
    assert_eq!(rig.hot_ops("k"), [Op::Put]);
    assert_eq!(
        rig.marks_ops("k"),
        [Op::Put, Op::Get, Op::PutIfMatch, Op::Delete]
    );
    assert!(rig.marker("k").await.is_none());

    assert_eq!(rig.proxy.put("d", body("new")).await, Err(conflict("d")));
    assert_eq!(rig.hot_ops("d"), [Op::Put]);
    assert_eq!(rig.marks_ops("d"), [Op::Put, Op::Get]);
    assert_eq!(rig.marker("d").await, Some(lock));
    for key in ["k", "d"] {
        assert_eq!(rig.hot_mem.get(key, None).await.unwrap(), body("old"));
        assert!(rig.cold_ops(key).is_empty(), "{key}");
    }
}

/// Asserts that a small create-only put whose key has a `gone` marker is refused by the hot store
/// and then answered by the re-check's HEAD of the key: 409 where hot holds a stub (a delete
/// removed the key and not its stub yet), and 412 where it holds an object (the key was recreated).
/// The marker is as it was seeded.
/// Catches: a stub under a `gone` marker answered 412.
#[tokio::test]
async fn a_small_put_over_a_gone_marker_is_409_for_a_stub_and_412_for_an_object() {
    let rig = MarkRig::new().await;
    stub_at(&rig, "s").await;
    rig.hot_mem.put("o", body("old")).await.unwrap();
    let (gone_s, gone_o) = (dirty("s", true), dirty("o", true));
    rig.seed(&gone_s).await;
    rig.seed(&gone_o).await;

    assert_eq!(rig.proxy.put("s", body("new")).await, Err(conflict("s")));
    assert_eq!(rig.proxy.put("o", body("new")).await, Err(exists("o")));

    assert_eq!(rig.hot_ops("s"), [Op::Put, Op::Head]);
    assert_eq!(rig.hot_ops("o"), [Op::Put, Op::Head]);
    assert_eq!(rig.marker("s").await, Some(gone_s));
    assert_eq!(rig.marker("o").await, Some(gone_o));
}

/// Asserts that a create-only put that loses a creation race (hot has no object when the put is
/// sent and one when the write is made) is 412, leaves the winner's object, and removes the marker
/// it made; the hot tier saw the one write, the marks bucket the create, the re-check's read and
/// the two writes that remove the marker.
/// Catches: a marker left by the put that lost.
#[tokio::test]
async fn a_one_wave_put_that_loses_a_creation_race_is_412_and_removes_its_marker() {
    let rig = MarkRig::new().await;
    let held = rig.hot.gate(Op::Put, "k", Phase::Pre);
    let proxy = rig.proxy.clone();
    let put = tokio::spawn(async move { proxy.put("k", body("loser")).await });
    held.parked().await;
    rig.hot_mem.put("k", body("winner")).await.unwrap();
    assert!(held.release());

    assert_eq!(put.await.unwrap(), Err(exists("k")));
    assert_eq!(rig.hot_mem.get("k", None).await.unwrap(), body("winner"));
    assert!(rig.marker("k").await.is_none());
    assert_eq!(rig.hot_ops("k"), [Op::Put]);
    assert_eq!(
        rig.marks_ops("k"),
        [Op::Put, Op::Get, Op::PutIfMatch, Op::Delete]
    );
}

/// Asserts that a create-only put of a key only the cold tier could hold is made while the cold
/// tier is down, held, streamed or presigned: the cold tier is not asked at all.
/// Catches: a 503 for a cold tier that is down, where the hot tier's stub answers for the key.
#[tokio::test]
async fn a_create_only_put_is_made_while_the_cold_tier_is_down() {
    let rig = MarkRig::new().await;
    rig.cold_faults.set_down(true);
    rig.proxy.put("held", body("v")).await.unwrap();
    let streamed = rig.proxy.put_stream("streamed", Some(1), chunks(&["v"]));
    streamed.await.unwrap();
    let presigned = rig
        .proxy
        .put_stream_hot_only("presigned", Some(1), chunks(&["v"]));
    presigned.await.unwrap();

    for key in ["held", "streamed", "presigned"] {
        assert!(rig.hot_has(key).await, "{key}");
        assert!(rig.marker(key).await.is_some(), "{key}");
        assert!(rig.cold_ops(key).is_empty(), "{key}");
    }
}

/// Asserts that a put over a hot tier that keeps no write tokens sends wave 1 as the put over a
/// tier that does not judge a conditional delete does: the hot tier is asked (HEAD), the cold tier
/// is asked (HEAD) and the marker is read before the writes, as the tier cannot hold a stub (a
/// stub is written only where both are true).
/// Catches: a one-wave put over a tier whose eviction leaves no stub, which would make a key only
/// cold holds a key that can be created.
#[tokio::test]
async fn a_put_over_a_tier_that_keeps_no_write_tokens_sends_wave_one() {
    let rig = MarkRig::tokenless().await;
    rig.proxy.put("k", body("v")).await.unwrap();
    assert_eq!(rig.hot_ops("k"), [Op::Head, Op::Put]);
    assert_eq!(rig.cold_ops("k"), [Op::Head]);
    assert_eq!(rig.marks_ops("k"), [Op::Get, Op::Put]);

    rig.cold_mem.put("c", body("old")).await.unwrap();
    assert_eq!(rig.proxy.put("c", body("new")).await, Err(exists("c")));
    assert!(!rig.hot_has("c").await);
}

/// Asserts that a put whose object landed and whose marker met a lock that then ended with the
/// hot object replaced by the stub of an eviction is acknowledged and makes no marker: the order
/// is put, then eviction. The hot tier holds the stub.
/// Catches: a stub taken for the object the put wrote, which would be marked `DIRTY` and copied.
#[tokio::test]
async fn a_put_whose_lock_ended_with_a_stub_in_hot_is_acknowledged_and_makes_no_marker() {
    let rig = MarkRig::new().await;
    rig.seed(&locked("k", MarkerWhy::Evict, false)).await;
    rig.sleeper.then(1, Effect::Marker("k".to_owned(), None));
    rig.sleeper.then(1, Effect::StubHot("k".to_owned()));
    rig.proxy.put("k", body("v")).await.unwrap();

    assert!(rig.marker("k").await.is_none());
    let kept = rig.hot_mem.head("k").await.unwrap();
    assert_eq!((kept.size, kept.stub.is_some()), (0, true));
}
