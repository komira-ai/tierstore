//! The `If-Match` put over two tiers (`docs/design/hot-tier-at-store-speed.md`, section 6, and
//! `docs/design/put-without-lock.md`, 5.4 (b)), with `stable_etags` on: the client's tag is compared
//! with the write token of the object (or the token a stub keeps of the object it stands for),
//! which is one identity in both tiers, and the `ETag` a client is shown is that token.
//!
//! The rig's proxy writes its plain puts in one wave over a hot tier that keeps write tokens; the
//! copy to cold and the eviction are the leader's own over the rig's memory stores, so their
//! requests are not in the logs the tests read. No test waits on a clock.

use std::sync::Arc;
use std::time::Duration;

use super::one_wave_put_tests::leader;
use super::overwrite::PutClaim;
use super::plain_put_tests::{MARKS_FORMAT, Rig, chunks, settle};
use super::stub_tests::evict;
use crate::{
    Backend, BodyDigests, Error, Evicted, FaultyBackend, GateBackend, MarkerState, Op, Phase,
    PutKind,
};

/// A rig whose proxy shows write tokens as `ETag`s and compares them on `If-Match`.
async fn on() -> Rig {
    Rig::with(MARKS_FORMAT, |config| config.marks_put.stable_etags = true).await
}

/// The write token of the hot object of `key`.
async fn token(rig: &Rig, key: &str) -> String {
    let meta = rig.hot_mem.head(key).await.unwrap();
    meta.write_token.expect("the hot object has a write token")
}

/// A rig as [`on`]'s whose key `k` holds `old`, written by the proxy's plain put (with a token).
async fn holding_old() -> (Rig, String) {
    let rig = on().await;
    rig.put_kind("k", "old", true).await.unwrap();
    settle().await;
    let token = token(&rig, "k").await;
    (rig, token)
}

/// The proxy's `If-Match` put of `text` (three bytes) to `k` on `etag`.
async fn swap(rig: &Rig, text: &'static str, etag: &str) -> Result<String, Error> {
    let body = chunks(&[text]);
    rig.proxy
        .put_stream_if_match("k", Some(3), body, etag)
        .await
}

/// The leader copies every marked key to cold, as many passes as it takes.
async fn copy(rig: &Rig) {
    let mut leader = leader(rig);
    for _ in 0..4 {
        let step = leader.step().await;
        assert!(step.failed.is_empty(), "{:?}", step.failed);
        if rig.marker("k").await.is_none() {
            // Gives the lease up, so that the evictor of `evict` can take it.
            leader.stop().await;
            return;
        }
        rig.mono.advance(Duration::from_secs(121));
    }
    panic!("the copier never cleared the marker of k");
}

/// Lets the other tasks run until the hot tier has been asked `count` HEADs of `k`.
async fn heads(rig: &Rig, count: u64) {
    for _ in 0..100_000 {
        if rig.hot_faults.calls_on(Op::Head, "k") >= count {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the hot tier was never asked {count} HEADs of k");
}

/// Lets the other tasks run until the hot object of `k` holds `text`.
async fn holds(rig: &Rig, text: &str) {
    for _ in 0..100_000 {
        if rig.hot_text("k").await.as_deref() == Some(text) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the hot object of k never held {text:?}");
}

/// Asserts that of three `If-Match` puts on the token the key holds, sent together, exactly one is
/// answered 200, with the new object's token as its `ETag`, and the other two 409
/// `ConditionalRequestConflict`: each found the token at wave 1, waited for the winner's lock,
/// and under its own lock found another token, so it wrote nothing (the hot store saw the one
/// replace). A retry on the old token is 412 at wave 1, and the key holds the winner's object.
/// Catches: a compare made only at wave 1 (two or three 200s, the last writer winning), a loser
/// answered 412 (S3's answer to a put that meets a concurrent write is 409), and a replace sent
/// for a put whose token no longer matches.
#[tokio::test]
async fn racing_if_match_puts_over_two_tiers_give_one_200() {
    let (rig, old) = holding_old().await;
    let replace = rig.hot.gate(Op::PutIfMatch, "k", Phase::Pre);
    let sent = |text: &'static str| {
        let (proxy, etag) = (rig.proxy.clone(), old.clone());
        tokio::spawn(async move {
            let body = chunks(&[text]);
            proxy.put_stream_if_match("k", Some(3), body, &etag).await
        })
    };
    let mut first = sent("one");
    tokio::select! {
        () = replace.parked() => {}
        done = &mut first => panic!("the first put ended before its replace: {done:?}"),
    }
    let others = [sent("two"), sent("six")];
    // The first's wave 1 and its HEAD under the lock, then the wave 1 of each of the others.
    heads(&rig, 4).await;
    assert!(replace.release());

    let won = first.await.unwrap().unwrap();
    for other in others {
        assert_eq!(other.await.unwrap(), Err(Error::Conflict("k".to_owned())));
    }
    settle().await;
    let new = token(&rig, "k").await;
    assert_eq!(won, new);
    assert_ne!(new, old);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("one"));
    assert_eq!(rig.hot_faults.calls(Op::PutIfMatch), 1);
    assert_eq!(
        swap(&rig, "two", &old).await,
        Err(Error::PreconditionFailed("k".to_owned()))
    );
    assert_eq!(rig.hot_faults.calls(Op::PutIfMatch), 1);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("one"));
    assert_eq!(rig.marker("k").await.unwrap().st, MarkerState::Dirty);
    assert!(rig.cold_faults.call_log().is_empty());
}

/// Asserts that an `If-Match` put of a key the eviction left only in cold compares the token the
/// stub keeps of the evicted object, with no request to the cold tier: another token is 412 and
/// leaves the stub, the evicted object's token replaces the stub (on the stub's own tag) with the
/// new object, whose token is the answer's `ETag`, and the key is left `DIRTY` for the copier.
/// Catches: a compare with the stub's own tag or the cold tier's tag (a spurious 412 for the
/// token the client was shown), a cold HEAD on the put's path, and a replace that is not over the
/// stub.
#[tokio::test]
async fn an_if_match_put_of_an_evicted_key_compares_the_token_of_its_stub() {
    let (rig, old) = holding_old().await;
    copy(&rig).await;
    let removed = Evicted::Removed {
        freed: 3,
        unreleased: None,
    };
    assert_eq!(evict(&rig, "k").await, removed);
    let stub = rig.hot_mem.head("k").await.unwrap().stub.unwrap();
    assert_eq!(stub.write_token.as_deref(), Some(old.as_str()));

    let other = "0".repeat(32);
    assert_eq!(
        swap(&rig, "new", &other).await,
        Err(Error::PreconditionFailed("k".to_owned()))
    );
    assert!(rig.hot_mem.head("k").await.unwrap().stub.is_some());

    let made = swap(&rig, "new", &old).await.unwrap();
    settle().await;
    let hot = rig.hot_mem.head("k").await.unwrap();
    assert_eq!(hot.stub, None);
    assert_eq!(hot.write_token.as_deref(), Some(made.as_str()));
    assert_ne!(made, old);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("new"));
    assert_eq!(rig.marker("k").await.unwrap().st, MarkerState::Dirty);
    assert!(rig.cold_faults.call_log().is_empty());
    assert_eq!(rig.cold_text("k").await.as_deref(), Some("old"));
}

/// Asserts that the `ETag` the proxy shows (the answer to a put, a HEAD, and the meta of an open
/// read) is the object's write token while it is in hot and, once the leader copied it (writing
/// the token with the cold copy) and evicted it, while it is read from cold, when `stable_etags` is
/// on; and the tag of the tier that answers when it is off.
/// Catches: a token shown on one tier only (the cold copy without the token, or a read that
/// shows the tier's tag), and a client-facing change made without the setting.
#[tokio::test]
async fn the_etag_shown_is_the_write_token_on_both_tiers_only_when_the_setting_is_on() {
    for on in [false, true] {
        let rig = Rig::with(MARKS_FORMAT, |config| config.marks_put.stable_etags = on).await;
        let claim = PutClaim::default();
        let put = rig
            .proxy
            .put_stream_replacing("k", Some(3), chunks(&["old"]), &claim);
        let answer = put.await.unwrap().unwrap();
        settle().await;
        let hot = rig.hot_mem.head("k").await.unwrap();
        let token = hot.write_token.clone().unwrap();
        let shown = if on { token.clone() } else { hot.tag.clone() };
        assert_eq!(answer.tag, shown, "on {on}");
        assert_eq!(rig.proxy.head("k").await.unwrap().tag, shown, "on {on}");
        let opened = rig.proxy.open_read("k", None).await.unwrap();
        assert_eq!(opened.meta.tag, shown, "on {on}");

        copy(&rig).await;
        let cold = rig.cold_mem.head("k").await.unwrap();
        assert_eq!(cold.write_token.as_deref(), Some(token.as_str()), "on {on}");
        assert!(matches!(evict(&rig, "k").await, Evicted::Removed { .. }));
        let shown = if on { token } else { cold.tag };
        assert_eq!(rig.proxy.head("k").await.unwrap().tag, shown, "on {on}");
        let opened = rig.proxy.open_read("k", None).await.unwrap();
        assert_eq!(opened.meta.tag, shown, "on {on}");
    }
}

/// Asserts that a plain put that lands (with no lock, in one wave) between an `If-Match` put's
/// HEAD under its lock and its replace makes the hot store refuse that replace, and the `If-Match`
/// put is answered 409 with nothing written; the plain put, which waited only on the marker, is
/// answered 200 once the lock ends and its object stands.
/// Catches: a replace sent without `If-Match` on the tag read under the lock (it would overwrite
/// an acknowledged plain put), and a refusal answered as 412 or 503.
#[tokio::test]
async fn an_if_match_put_that_a_plain_put_overtakes_under_its_lock_is_409_and_the_plain_put_stands()
{
    let (rig, old) = holding_old().await;
    let replace = rig.hot.gate(Op::PutIfMatch, "k", Phase::Pre);
    let mut swapped = Box::pin(swap(&rig, "one", &old));
    tokio::select! {
        () = replace.parked() => {}
        done = &mut swapped => panic!("the put ended before its replace: {done:?}"),
    }
    let plain = tokio::spawn({
        let proxy = rig.proxy.clone();
        async move {
            let claim = PutClaim::default();
            let put = proxy.put_stream_replacing("k", Some(3), chunks(&["two"]), &claim);
            put.await
        }
    });
    holds(&rig, "two").await;
    assert!(replace.release());

    assert_eq!(swapped.await, Err(Error::Conflict("k".to_owned())));
    assert!(plain.await.unwrap().is_ok());
    settle().await;
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("two"));
    assert_eq!(rig.marker("k").await.unwrap().st, MarkerState::Dirty);
}

/// Asserts that an `If-Match` put whose lock grew too old to destroy under before its replace (its
/// last write of the lock is past `lock_lease - queued_call_margin`, 60 s, by the proxy's clock
/// when the HEAD under the lock answers) is answered `Unavailable`, sends no replace, and leaves
/// the key's object and a `DIRTY` marker. Catches a replace sent under a lock the leader may
/// already reap.
#[tokio::test]
async fn an_if_match_put_whose_lock_grew_too_old_replaces_nothing() {
    let (rig, old) = holding_old().await;
    let first = rig.hot.gate(Op::Head, "k", Phase::Pre);
    let mut swapped = Box::pin(swap(&rig, "one", &old));
    tokio::select! {
        () = first.parked() => {}
        done = &mut swapped => panic!("the put ended before its first HEAD: {done:?}"),
    }
    let locked = rig.hot.gate(Op::Head, "k", Phase::Pre);
    assert!(first.release());
    tokio::select! {
        () = locked.parked() => {}
        done = &mut swapped => panic!("the put ended before its HEAD under the lock: {done:?}"),
    }
    rig.mono.advance(Duration::from_secs(61));
    assert!(locked.release());

    assert!(matches!(swapped.await, Err(Error::Unavailable(_))));
    settle().await;
    assert_eq!(rig.hot_faults.calls(Op::PutIfMatch), 0);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("old"));
    assert_eq!(rig.marker("k").await.unwrap().st, MarkerState::Dirty);
}

/// Asserts that an `If-Match` put whose replace under the lock the hot tier refuses with `Full` is
/// `SlowDown` ("the hot tier has no room", a 503 at the S3 front), not a full store's 507, and
/// that the key keeps its object. Catches: the hot tier's fullness passed to the client as `Full`.
#[tokio::test]
async fn an_if_match_put_the_hot_tier_has_no_room_for_is_slow_down_and_keeps_the_object() {
    let (rig, old) = holding_old().await;
    let full = Error::Full("k".to_owned());
    rig.hot_faults.fail_next_on(Op::PutIfMatch, "k", full);
    let busy = Error::SlowDown("the hot tier has no room: k".to_owned());
    assert_eq!(swap(&rig, "new", &old).await, Err(busy));
    settle().await;
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("old"));
}

/// Asserts that an `If-Match` put of a key no tier holds is 404, one on a token the key does not
/// hold is 412, and that neither takes a lock or writes: hot was asked one HEAD each and nothing
/// else, the marks bucket only read, and the key keeps its object.
/// Catches: a lock or a write before the compare of wave 1.
#[tokio::test]
async fn an_if_match_put_of_an_absent_key_is_404_and_on_another_token_412_and_neither_writes() {
    let rig = on().await;
    let other = "0".repeat(32);
    assert_eq!(
        swap(&rig, "one", &other).await,
        Err(Error::NotFound("k".to_owned()))
    );
    assert!(rig.marker("k").await.is_none());

    rig.put_kind("k", "old", true).await.unwrap();
    settle().await;
    let (hot_before, marks_before) = (rig.hot_log().len(), rig.marks_log().len());
    assert_eq!(
        swap(&rig, "one", &other).await,
        Err(Error::PreconditionFailed("k".to_owned()))
    );
    let hot = rig.hot_log().split_off(hot_before);
    assert_eq!(hot, vec![(Op::Head, "k".to_owned())]);
    let marks = rig.marks_log().split_off(marks_before);
    assert!(marks.iter().all(|(op, _)| *op == Op::Get), "{marks:?}");
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("old"));
}

/// Asserts that an `If-Match` put of a key held only in cold with no stub at its key (evicted
/// before stubs, and not yet given one) compares the token of the cold object, which a HEAD of
/// cold gives, and lands the new object in hot create-only with a token of its own: another
/// token is 412 and writes nothing, the cold object's token is 200, the answer is the new token,
/// and cold keeps its object for the copier to replace.
/// Catches: a key held only in cold answered 404, and a hot write that is not create-only.
#[tokio::test]
async fn an_if_match_put_of_a_key_only_cold_holds_compares_the_cold_token_and_lands_in_hot() {
    let rig = on().await;
    let cold_token = [9; 16];
    let digests = BodyDigests {
        write_token: Some(cold_token),
        ..BodyDigests::default()
    };
    let seeded =
        rig.cold_mem
            .put_stream_digested("k", Some(3), chunks(&["old"]), PutKind::Creates, digests);
    seeded.await.unwrap();
    let old = hex::encode(cold_token);

    let other = "0".repeat(32);
    assert_eq!(
        swap(&rig, "new", &other).await,
        Err(Error::PreconditionFailed("k".to_owned()))
    );
    assert_eq!(rig.hot_text("k").await, None);

    let made = swap(&rig, "new", &old).await.unwrap();
    settle().await;
    assert_eq!(token(&rig, "k").await, made);
    assert_ne!(made, old);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("new"));
    assert_eq!(rig.hot_faults.calls(Op::PutIfMatch), 0);
    assert_eq!(rig.cold_text("k").await.as_deref(), Some("old"));
    assert_eq!(rig.marker("k").await.unwrap().st, MarkerState::Dirty);
}

/// Asserts that `If-Match` stays 501 (`Unsupported`, nothing written) where the token is not one
/// identity in both tiers: with `stable_etags` off, over a hot tier that keeps no write tokens, and
/// over a hot tier that does not judge `If-Match` on a DELETE (no stubs, the locked put); and that
/// a tag the key does not hold is still 412 there, as before.
/// Catches: the compare of tokens turned on without the setting, or over tiers where an object
/// can move without its token.
#[tokio::test]
async fn if_match_stays_501_without_the_setting_or_over_tiers_that_do_not_keep_one_token() {
    let tokenless = |gate: Arc<GateBackend>| -> Arc<dyn Backend> {
        Arc::new(FaultyBackend::new(gate).without_write_tokens())
    };
    let set = |config: &mut crate::ProxyConfig| config.marks_put.stable_etags = true;
    let rigs = [
        Rig::new().await,
        Rig::over(MARKS_FORMAT, false, set, tokenless).await,
        Rig::locked_with(MARKS_FORMAT, set).await,
    ];
    for (n, rig) in rigs.iter().enumerate() {
        rig.put_kind("k", "old", true).await.unwrap();
        settle().await;
        let tag = rig.proxy.head("k").await.unwrap().tag;
        let refused = swap(rig, "new", &tag).await;
        assert!(
            matches!(refused, Err(Error::Unsupported(_))),
            "rig {n}: {refused:?}"
        );
        let other = "0".repeat(32);
        let differs = swap(rig, "new", &other).await;
        assert_eq!(
            differs,
            Err(Error::PreconditionFailed("k".to_owned())),
            "rig {n}"
        );
        assert_eq!(rig.hot_text("k").await.as_deref(), Some("old"), "rig {n}");
    }
}

/// Asserts that an `If-Match` put of a key a client deleted, whose cold copy (with the token the
/// client holds) still stands until the leader removes it, is 404 and writes nothing: the marker
/// says `gone`, so the cold copy is not the key's object.
/// Catches: a cold HEAD taken for the truth of a deleted key, which would bring the key back with a
/// 200.
#[tokio::test]
async fn an_if_match_put_of_a_deleted_key_whose_cold_copy_stands_is_404() {
    let (rig, old) = holding_old().await;
    copy(&rig).await;
    rig.proxy.delete("k").await.unwrap();
    settle().await;
    assert!(rig.marker("k").await.unwrap().gone);
    assert_eq!(rig.cold_text("k").await.as_deref(), Some("old"));
    let writes = || {
        let calls = |op| rig.hot_faults.calls(op);
        (calls(Op::Put), calls(Op::PutIfMatch))
    };
    let before = writes();

    assert_eq!(
        swap(&rig, "new", &old).await,
        Err(Error::NotFound("k".to_owned()))
    );
    assert_eq!(rig.hot_text("k").await, None);
    assert_eq!(writes(), before);
}

/// Asserts that an object written without a write token (as a completed multipart upload is)
/// shows the tag of its tier with `stable_etags` on, and that an `If-Match` put on that tag
/// replaces it, on that tag, with an object that has a token, which the answer gives.
/// Catches: an object without a token that no `If-Match` can name, and a token shown for an
/// object that has none.
#[tokio::test]
async fn an_object_without_a_token_shows_its_tag_and_an_if_match_put_on_it_replaces_it() {
    let rig = on().await;
    rig.hot_mem
        .put("k", super::plain_put_tests::body("old"))
        .await
        .unwrap();
    let tag = rig.hot_mem.head("k").await.unwrap().tag;
    assert_eq!(rig.proxy.head("k").await.unwrap().tag, tag);

    let made = swap(&rig, "new", &tag).await.unwrap();
    settle().await;
    assert_eq!(token(&rig, "k").await, made);
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("new"));
    assert_eq!(rig.hot_faults.calls(Op::PutIfMatch), 1);
}

/// Asserts that with `stable_etags` on, under the entry format (the markers are not in use) the
/// proxy shows no token and `If-Match` stays 501, and 412 on a tag the key does not hold.
/// Catches: the `If-Match` put of the markers run where no marker orders it against the writes
/// of the entry protocol.
#[tokio::test]
async fn under_the_entry_format_if_match_stays_501_with_the_setting_on() {
    let format = super::entry_put_tests::ACTIVE_FORMAT;
    let rig = Rig::with(format, |config| config.marks_put.stable_etags = true).await;
    let claim = PutClaim::default();
    let put = rig
        .proxy
        .put_stream_replacing("k", Some(3), chunks(&["old"]), &claim);
    put.await.unwrap();
    let tag = rig.proxy.head("k").await.unwrap().tag;
    let refused = swap(&rig, "new", &tag).await;
    assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
    let other = "0".repeat(32);
    assert_eq!(
        swap(&rig, "new", &other).await,
        Err(Error::PreconditionFailed("k".to_owned()))
    );
    assert_eq!(rig.hot_text("k").await.as_deref(), Some("old"));
}
