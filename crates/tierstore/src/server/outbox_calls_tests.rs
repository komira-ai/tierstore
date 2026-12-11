//! The calls that list and drop the records of an outbox (`server::outbox_calls`): what a node
//! with no outbox, with one it does not hold and with one it holds answers, who may call, the
//! shape of the body of a drop, and the lists cut at the keys of the report.

use std::sync::Arc;

use hyper::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::testing::{CREATE, DISK, Node, READER};
use super::{DROP, LIST, why_kept};
use crate::outbox_copier::Kept;
use crate::server::auth::sign_claiming;
use crate::server::local_cache::testing::{Rig as CacheRig, wait_until};
use crate::server::outbox::node::{LostWhy, OutboxSettings};
use crate::server::testing::{Never, Reply, Rig, texts};
use crate::{Backend as _, Error};

const MEBIBYTE: u64 = 1 << 20;

fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("JSON: {}", reply.body))
}

fn message(reply: &Reply) -> String {
    texts(&reply.body, "Message").concat()
}

/// A server in front of the cache of `cache`, which takes writes.
async fn in_front_of(cache: &CacheRig) -> Rig {
    let held = cache.cache.clone();
    Rig::with(MEBIBYTE, move |config| {
        config.cache = Some(held);
        config.cache_writes = true;
    })
    .await
}

/// What a list of a node with no record says.
fn nothing() -> Value {
    json!({
        "unpassed": 0,
        "kept": [],
        "more_kept": 0,
        "lost": [],
        "more_lost": 0,
    })
}

/// A node that has no outbox (a storage node, and a cache node without `[local_cache.outbox]`)
/// lists nothing, answered 200 as JSON; a drop of any record there is 404 `NoSuchRecord`, saying
/// that the node has no outbox; a drop whose body is not `{"seq": n}` is 400.
#[tokio::test]
async fn a_node_without_an_outbox_lists_nothing_and_has_nothing_to_drop() {
    let cache = CacheRig::with("outbox-calls-none", |config| config.write_through = true);
    let shapes = [Rig::new(MEBIBYTE).await, in_front_of(&cache).await];
    for rig in shapes {
        let listed = rig.send("GET", LIST, &[], b"").await;
        assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
        assert_eq!(listed.header("content-type"), "application/json");
        assert_eq!(json_of(&listed), nothing());

        let drop = rig
            .send("POST", DROP, &[], br#"{"seq": 7, "later": true}"#)
            .await;
        assert_eq!(drop.status, StatusCode::NOT_FOUND, "{}", drop.body);
        assert_eq!(drop.code(), "NoSuchRecord");
        assert_eq!(
            message(&drop),
            "no record 7 that has not passed: this node has no outbox"
        );

        for body in ["{}", "nope", r#"{"seq": "7"}"#, r#"{"seq": -1}"#] {
            let bad = rig.send("POST", DROP, &[], body.as_bytes()).await;
            assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{body}: {}", bad.body);
            assert_eq!(bad.code(), "InvalidRequest");
            assert_eq!(
                message(&bad),
                "The body must be a JSON object with \"seq\", a number."
            );
        }
    }
}

/// With a record kept as a conflict, the list names it with why and in words, with
/// the one record not passed; a drop of it is 200 with the same entry. Then the list has no
/// kept record and names the record lost as dropped, the outbox counts it lost as dropped, and
/// the key of the record is the upstream's own, with the other bytes.
#[tokio::test]
async fn a_kept_conflict_is_listed_then_dropped_and_listed_lost() {
    let node = Node::start("outbox-calls-conflict");
    let seq = node.conflict("wb/k").await;
    let listed = node.call("GET", LIST, b"").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let entry = json!({
        "seq": seq,
        "key": "wb/k",
        "why": "conflict",
        "detail": "a create-only copy found other bytes under its key upstream",
    });
    let wanted = json!({
        "unpassed": 1,
        "kept": [entry],
        "more_kept": 0,
        "lost": [],
        "more_lost": 0,
    });
    assert_eq!(json_of(&listed), wanted);

    let body = format!(r#"{{"seq": {seq}}}"#);
    let dropped = node.call("POST", DROP, body.as_bytes()).await;
    assert_eq!(dropped.status, StatusCode::OK, "{}", dropped.body);
    assert_eq!(dropped.header("content-type"), "application/json");
    assert_eq!(json_of(&dropped), json!({"dropped": entry}));

    let after = node.call("GET", LIST, b"").await;
    let wanted = json!({
        "unpassed": 0,
        "kept": [],
        "more_kept": 0,
        "lost": [{"seq": seq, "key": "wb/k", "why": "dropped"}],
        "more_lost": 0,
    });
    assert_eq!(json_of(&after), wanted);
    let lost = node.outbox.metrics().lost;
    assert_eq!(lost[LostWhy::Dropped as usize], 1);
    assert_eq!(lost.iter().sum::<u64>(), 1);
    let held = node.rig.tamper.memory.get("wb/k", None).await.unwrap();
    assert_eq!(held, "other bytes");
    node.stop().await;
}

/// A drop of a record that has not passed and is not kept (its copy is held upstream) is 409
/// `NotKept` and leaves the record; a drop of a number that no record not passed has is 404
/// `NoSuchRecord`. Neither counts a loss.
#[tokio::test]
async fn a_drop_of_a_record_that_is_not_kept_or_not_there_is_refused() {
    let rig = CacheRig::writing("outbox-calls-refused");
    let gate = rig.tamper.hold_puts();
    // No state prefix: the node writes no report, whose put the gate would hold too.
    let node = Node::started(rig, Arc::new(Never), |settings| {
        settings.state_prefix = None
    });
    node.put("wb/a", &[DISK, CREATE], b"a").await;
    wait_until("the copy waits upstream", || node.rig.tamper.at_puts() == 1).await;
    let held = node.outbox.unpassed();
    assert_eq!(held, 1);

    let not_kept = node.call("POST", DROP, br#"{"seq": 1}"#).await;
    assert_eq!(not_kept.status, StatusCode::CONFLICT, "{}", not_kept.body);
    assert_eq!(not_kept.code(), "NotKept");
    assert_eq!(
        message(&not_kept),
        "record 1 is not kept: only a kept record is dropped"
    );
    let unknown = node.call("POST", DROP, br#"{"seq": 99}"#).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
    assert_eq!(unknown.code(), "NoSuchRecord");
    assert_eq!(message(&unknown), "no record 99 that has not passed");
    assert_eq!(node.outbox.unpassed(), 1);
    assert_eq!(node.outbox.metrics().lost, [0; 5]);
    gate.add_permits(1);
    wait_until("the record passed", || node.outbox.unpassed() == 0).await;
    node.stop().await;
}

/// Only the full key calls: a read-only key is 403 `AccessDenied`, naming why, to the list and to
/// the drop, and the drop is refused before its body is read and the record is not dropped.
#[tokio::test]
async fn only_the_full_key_calls_the_outbox() {
    let node = Node::start("outbox-calls-keys");
    let seq = node.conflict("wb/k").await;
    let said = "Access Denied: only the full key may call the outbox: the answer names keys of the bucket.";
    let body = format!(r#"{{"seq": {seq}}}"#);
    for (method, path, body) in [("GET", LIST, ""), ("POST", DROP, body.as_str())] {
        let reply = node.call_as(READER, method, path, body.as_bytes()).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
        assert_eq!(reply.code(), "AccessDenied");
        assert_eq!(message(&reply), said);
    }
    assert_eq!(node.outbox.kept().len(), 1);
    node.stop().await;
}

/// A cache with `[local_cache.outbox]` whose outbox is not open (the cache does not hold the lock
/// of its directory, so another process has the records) answers the list and the drop 503
/// `SlowDown` with `retry-after`, to be retried.
#[tokio::test]
async fn an_outbox_this_process_does_not_hold_is_503_to_both_calls() {
    let cache = CacheRig::with("outbox-calls-unopened", |config| {
        config.write_through = true;
        config.outbox = Some(OutboxSettings::at("/unopened-outbox".into(), 1 << 30));
    });
    let rig = in_front_of(&cache).await;
    for (method, path, body) in [("GET", LIST, ""), ("POST", DROP, r#"{"seq": 1}"#)] {
        let reply = rig.send(method, path, &[], body.as_bytes()).await;
        assert_eq!(
            reply.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            reply.body
        );
        assert_eq!(reply.code(), "SlowDown");
        assert_eq!(reply.header("retry-after"), "1");
        assert_eq!(
            message(&reply),
            "This tierstore does not hold the lock of its cache directory now, so its outbox is not open; retry after a moment."
        );
    }
}

/// The body of a drop is read whole, up to 1 KiB, and held to what the signature claims: a body a
/// byte over the bound is 413 `EntityTooLarge`, and a body whose SHA-256 is not the one signed is
/// 400 `XAmzContentSHA256Mismatch`; the record is not dropped.
#[tokio::test]
async fn a_drop_body_over_its_bound_or_not_the_one_signed_is_refused() {
    let node = Node::start("outbox-calls-body");
    let seq = node.conflict("wb/k").await;
    let over = vec![b' '; 1025];
    let reply = node.call("POST", DROP, &over).await;
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert_eq!(reply.code(), "EntityTooLarge");
    assert_eq!(
        message(&reply),
        "The request body is over the limit of 1024 bytes."
    );

    let key = (
        node.config.access_key_id.as_str(),
        node.config.secret_access_key.as_str(),
    );
    let claim = hex::encode(Sha256::digest(b"{}"));
    let body = format!(r#"{{"seq": {seq}}}"#);
    let other = sign_claiming(
        &node.config,
        key,
        "POST",
        DROP,
        &[],
        &claim,
        body.as_bytes(),
    );
    let reply = node.answer(other).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(reply.code(), "XAmzContentSHA256Mismatch");
    assert_eq!(node.outbox.kept().len(), 1);
    node.stop().await;
}

/// The lists are cut at the keys of the report: with three records kept and `report_keys` 2, the
/// list names two and counts one more kept; with the three dropped, it names two lost and counts
/// one more lost. The flush call and a request to another path under it are still served as
/// they were.
#[tokio::test]
async fn the_lists_are_cut_at_the_keys_of_the_report() {
    let rig = CacheRig::writing("outbox-calls-cut");
    let node = Node::started(rig, Arc::new(Never), |settings| settings.report_keys = 2);
    let mut seqs = Vec::new();
    for key in ["wb/a", "wb/b", "wb/c"] {
        seqs.push(node.conflict(key).await);
    }
    let listed = json_of(&node.call("GET", LIST, b"").await);
    let kept = listed["kept"].as_array().unwrap();
    let keys: Vec<&str> = kept
        .iter()
        .map(|entry| entry["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["wb/a", "wb/b"]);
    assert_eq!(
        (&listed["more_kept"], &listed["unpassed"]),
        (&json!(1), &json!(3))
    );

    for seq in &seqs {
        let body = format!(r#"{{"seq": {seq}}}"#);
        let dropped = node.call("POST", DROP, body.as_bytes()).await;
        assert_eq!(dropped.status, StatusCode::OK, "{}", dropped.body);
    }
    let listed = json_of(&node.call("GET", LIST, b"").await);
    let lost = listed["lost"].as_array().unwrap();
    let keys: Vec<&str> = lost
        .iter()
        .map(|entry| entry["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["wb/a", "wb/b"]);
    assert_eq!(
        (&listed["more_lost"], &listed["more_kept"]),
        (&json!(1), &json!(0))
    );

    let flush = node.call("POST", "/_tierstore/v1/flush", b"{}").await;
    assert_eq!(flush.status, StatusCode::OK, "{}", flush.body);
    assert_eq!(json_of(&flush), json!({"level": "hot", "through": seqs[2]}));
    let missing = node.call("GET", "/_tierstore/v1/outbox/other", b"").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    assert_eq!(missing.code(), "NoSuchBucket");
    node.stop().await;
}

/// A request to the host of a bucket (`<bucket>.<domain>`) for the path of a call is a request
/// for a key of that bucket, not the call: the list is not answered.
#[tokio::test]
async fn a_call_path_on_the_host_of_a_bucket_is_a_key() {
    let rig = Rig::with(MEBIBYTE, |config| {
        config.domains = vec!["s3.local".to_owned()];
    })
    .await;
    let reply = rig
        .send_on("tier-bucket.s3.local", "GET", LIST, &[], b"")
        .await;
    assert_ne!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(!reply.body.contains("more_kept"), "{}", reply.body);
}

/// Each reason a record is kept is named, with its words: a conflict, a refusal of the upstream
/// (with its answer) and a body that does not read back (with the failure of the read).
#[test]
fn each_reason_a_record_is_kept_is_named_with_its_words() {
    let full = Error::Full("the upstream".to_owned());
    let gone = Error::NotFound("the body".to_owned());
    assert_eq!(
        why_kept(&Kept::Conflict),
        (
            "conflict",
            "a create-only copy found other bytes under its key upstream".to_owned()
        )
    );
    assert_eq!(
        why_kept(&Kept::Refused(full)),
        (
            "refused",
            "the upstream refused the copy: backend is full: the upstream".to_owned()
        )
    );
    assert_eq!(
        why_kept(&Kept::ReadBack(gone)),
        (
            "read_back",
            "the body does not read back: object the body not found".to_owned()
        )
    );
}
