//! The flush call on nodes with no open outbox, and who may call it (`server::flush`); the calls
//! that wait on an outbox are in `ops/barrier_tests.rs`.

use hyper::StatusCode;
use serde_json::{Value, json};

use super::AccessKey;
use super::local_cache::AckLevel;
use super::local_cache::testing::Rig as CacheRig;
use super::outbox::node::OutboxSettings;
use super::testing::{Reply, Rig, texts};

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
        config.outbox = Some(OutboxSettings::at("/unopened-outbox".into()));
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
