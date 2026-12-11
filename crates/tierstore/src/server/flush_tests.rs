//! The flush call on nodes with no open outbox, and who may call it (`server::flush`); the calls
//! that wait on an outbox are in `ops/barrier_tests.rs`.

use hyper::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::server::AccessKey;
use crate::server::auth::sign_claiming;
use crate::server::local_cache::AckLevel;
use crate::server::local_cache::testing::Rig as CacheRig;
use crate::server::outbox::node::OutboxSettings;
use crate::server::testing::{Reply, Rig, texts};

const MEBIBYTE: u64 = 1 << 20;

/// The path of the call.
const FLUSH: &str = "/_tierstore/v1/flush";

/// The id and the secret of a read-only key.
const READER: (&str, &str) = ("AKIDREADER", "reader-secret-0123456789");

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

/// A storage node, which has no outbox, has no record to wait for: a flush of `{}`, of a group
/// or with a level up to `hot` is answered at once with `through` 0 at its level, `hot`; a flush
/// to `cold` is 501 and a body that is not JSON 400. A GET of the path is not the call.
#[tokio::test]
async fn a_flush_on_a_node_without_an_outbox_answers_through_0() {
    let rig = Rig::new(MEBIBYTE).await;
    for body in ["{}", r#"{"group":"any","level":"disk"}"#] {
        let reply = rig.send("POST", FLUSH, &[], body.as_bytes()).await;
        assert_eq!(reply.status, StatusCode::OK, "{body}: {}", reply.body);
        assert_eq!(reply.header("content-type"), "application/json");
        assert_eq!(json_of(&reply), json!({"level": "hot", "through": 0}));
    }
    let cold = rig.send("POST", FLUSH, &[], br#"{"level":"cold"}"#).await;
    assert_eq!(cold.status, StatusCode::NOT_IMPLEMENTED, "{}", cold.body);
    assert_eq!(
        message(&cold),
        "a flush to cold is more than this node confirms; its writes are answered at hot"
    );
    let shape = rig.send("POST", FLUSH, &[], b"nope").await;
    assert_eq!(shape.status, StatusCode::BAD_REQUEST, "{}", shape.body);
    assert_eq!(shape.code(), "InvalidRequest");
    let read = rig.send("GET", FLUSH, &[], b"").await;
    assert_eq!(
        (read.status, read.code()),
        (StatusCode::NOT_FOUND, "NoSuchBucket".to_owned())
    );
}

/// A cache node whose upstream is the final store confirms `cold`: a flush to `cold` is answered
/// at it.
#[tokio::test]
async fn a_flush_to_cold_where_the_upstream_is_the_final_store_is_answered_cold() {
    let cache = CacheRig::with("flush-cold", |config| {
        config.write_through = true;
        config.upstream_level = AckLevel::Cold;
    });
    let rig = in_front_of(&cache).await;
    let reply = rig.send("POST", FLUSH, &[], br#"{"level":"cold"}"#).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(json_of(&reply), json!({"level": "cold", "through": 0}));
}

/// A cache with `[local_cache.outbox]` whose outbox is not open (it does not hold the lock of its
/// directory, so another process has the records) answers a flush 503 `SlowDown`, to be retried.
#[tokio::test]
async fn a_flush_where_the_outbox_is_not_open_is_503() {
    let cache = CacheRig::with("flush-unopened", |config| {
        config.write_through = true;
        config.outbox = Some(OutboxSettings::at("/unopened-outbox".into(), 1 << 30));
    });
    let rig = in_front_of(&cache).await;
    let reply = rig.send("POST", FLUSH, &[], b"{}").await;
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

/// Only the full key may flush: a read-only key is refused 403, naming why, before the body is
/// read.
#[tokio::test]
async fn only_the_full_key_may_flush() {
    let keys = vec![AccessKey::new(READER.0, READER.1)];
    let rig = Rig::with(MEBIBYTE, |config| config.read_only_keys = keys).await;
    let reply = rig.send_as(READER, "POST", FLUSH, &[], b"{}").await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(reply.code(), "AccessDenied");
    assert_eq!(
        message(&reply),
        "Access Denied: only the full key may flush: the answer names keys of the bucket."
    );
}

/// The body of a call is read whole, up to 16 KiB, and held to what the signature claims: a body
/// a byte over the bound is 413 `EntityTooLarge`, a body whose SHA-256 is not the one signed is
/// 400 `XAmzContentSHA256Mismatch`, and a signature that claims an aws-chunked body is 501.
#[tokio::test]
async fn a_flush_body_over_its_bound_or_not_the_one_signed_is_refused() {
    let rig = Rig::new(MEBIBYTE).await;
    let over = vec![b' '; 16 * 1024 + 1];
    let reply = rig.send("POST", FLUSH, &[], &over).await;
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert_eq!(reply.code(), "EntityTooLarge");
    assert_eq!(
        message(&reply),
        "The request body is over the limit of 16384 bytes."
    );

    let key = (
        rig.config.access_key_id.as_str(),
        rig.config.secret_access_key.as_str(),
    );
    let claim = hex::encode(Sha256::digest(b"{}"));
    let body = br#"{"group":"x"}"#;
    let other = sign_claiming(&rig.config, key, "POST", FLUSH, &[], &claim, body);
    let reply = rig.send_raw(other).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(reply.code(), "XAmzContentSHA256Mismatch");

    let chunked = "STREAMING-AWS4-HMAC-SHA256-PAYLOAD";
    let streamed = sign_claiming(&rig.config, key, "POST", FLUSH, &[], chunked, b"{}");
    let reply = rig.send_raw(streamed).await;
    assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED, "{}", reply.body);
    assert_eq!(
        message(&reply),
        "an aws-chunked body is accepted only as the data of an object or a part"
    );
}
