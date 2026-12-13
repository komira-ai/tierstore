//! The write-through of a node that holds a claim (`server::ops::generation`;
//! `docs/design/write-behind-ownership.md` 5.2, slice C3): the generation each object a claimant
//! writes carries, and what a higher generation's object makes of a plain put, a put on a tag and a
//! delete. The nodes are in process, over one upstream where two share it, with their claim
//! objects in that upstream and their deadlines on a clock the test moves.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use http_body_util::StreamBody;
use hyper::body::Frame;
use hyper::{Request, StatusCode};
use objstore_s3::s3::fake::FakeS3;
use serde_json::json;

use super::super::outbox_calls::claim_calls::CLAIM;
use super::super::outbox_calls::testing::{CREATE, DISK, Node};
use crate::outbox_copier::Kept;
use crate::s3::Capabilities;
use crate::server::auth::sign;
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::outbox::node::OutboxSettings;
use crate::server::testing::{BUCKET, Never, Reply, checksum, texts};
use crate::{
    Backend, Clock, Error, GateBackend, Mono, Op, PartBody, Phase, PutCondition, S3Backend,
};

const MINUTE: u64 = 60_000;

/// The claimable prefix of the keys of the tests.
const PREFIX: &str = "wb/t1/";

/// What a refusal of a put or a delete that does not go on says to the client.
const SLOW_DOWN: &str = "The key is being changed by another request; retry.";

/// A node over the rig `rig`, named `name`, whose keys under `wb/` are claimed a segment below it,
/// with its claim objects in `store` and its deadlines on `boot`.
fn node_of(rig: Rig, name: &str, store: Arc<dyn Backend>, boot: &Arc<Mono>) -> Node {
    let name = name.to_owned();
    let change = move |settings: &mut OutboxSettings| {
        settings.open[0].claim_segments = NonZeroU32::new(1);
        settings.node = name;
    };
    let boot: Arc<dyn Clock> = boot.clone();
    Node::claiming(rig, Arc::new(Never), change, Some((store, boot)))
}

/// A node alone over its upstream, which holds its claim objects, and the clock of its claims.
fn lone(dir: &str) -> (Node, Arc<Mono>) {
    let rig = Rig::writing(dir);
    let store: Arc<dyn Backend> = rig.upstream.clone();
    let boot = Arc::new(Mono::new());
    (node_of(rig, "node-a", store, &boot), boot)
}

/// Claims `prefix` at `generation` on `node` for a minute: the answer must be 200.
async fn claim(node: &Node, prefix: &str, generation: u64) {
    let body = json!({"prefix": prefix, "generation": generation, "valid_for_ms": MINUTE});
    let reply = node.call("POST", CLAIM, body.to_string().as_bytes()).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

/// The answer to a call of `method` on `key`, with the headers `extra`.
async fn send(node: &Node, method: &str, key: &str, extra: &[(&str, &str)], body: &[u8]) -> Reply {
    let uri = format!("/{BUCKET}/{key}");
    node.answer(sign(&node.config, method, &uri, extra, body))
        .await
}

/// A body of one chunk.
fn body_of(bytes: &'static [u8]) -> PartBody<'static> {
    futures::stream::iter([Ok(Bytes::from_static(bytes))]).boxed()
}

/// Puts `bytes` under `key` in the upstream at `generation`, as another node's write did.
async fn seed(node: &Node, key: &str, generation: u64, bytes: &'static [u8]) {
    let memory = &node.rig.tamper.memory;
    let condition = PutCondition::Absent;
    let put = memory.put_stream_generation(key, None, body_of(bytes), condition, generation);
    put.await.unwrap();
}

/// The generation the upstream's object of `key` was written at.
async fn generation_of(node: &Node, key: &str) -> Option<u64> {
    node.rig.tamper.memory.head(key).await.unwrap().generation
}

/// The bytes of the upstream's object of `key`.
async fn bytes_of(node: &Node, key: &str) -> Bytes {
    node.rig.tamper.memory.get(key, None).await.unwrap()
}

/// Asserts that `reply` is the `503 SlowDown` of a write that was not made.
fn assert_slow_down(reply: &Reply) {
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    assert_eq!(reply.code(), "SlowDown");
    assert_eq!(reply.header("retry-after"), "1");
    assert_eq!(texts(&reply.body, "Message").concat(), SLOW_DOWN);
}

/// Asserts that the node's claim of `PREFIX` ended at once, naming `higher` as the generation that
/// superseded it.
fn assert_superseded(node: &Node, higher: u64) {
    let claims = node.outbox.claims();
    assert_eq!(claims.superseded(PREFIX), Some(higher));
    assert_eq!(claims.live(PREFIX), None);
}

/// Asserts that the generation of an object is in the upstream's metadata and nowhere in what the
/// front shows: the copy of a create-only record and of a plain put, and the write-through of each,
/// carry the generation of the claim, a `HEAD` and a `GET` of each through the front show no header
/// of it, and an object the upstream holds without a generation counts as 0, so that a copy at
/// generation 1 replaces it. The same metadata is kept and read back over S3.
#[tokio::test]
async fn the_generation_metadata_is_written_and_not_shown() {
    let (node, _boot) = lone("generation-metadata");
    claim(&node, PREFIX, 3).await;
    node.put("wb/t1/copied-new", &[DISK, CREATE], b"c1").await;
    node.put("wb/t1/copied", &[DISK], b"c2").await;
    wait_until("the copies passed", || node.outbox.unpassed() == 0).await;
    node.put("wb/t1/through-new", &[CREATE], b"w1").await;
    node.put("wb/t1/through", &[], b"w2").await;
    let keys = ["copied-new", "copied", "through-new", "through"];
    for key in keys.map(|key| format!("{PREFIX}{key}")) {
        assert_eq!(generation_of(&node, &key).await, Some(3), "{key}");
        for method in ["HEAD", "GET"] {
            let reply = send(&node, method, &key, &[], b"").await;
            assert_eq!(reply.status, StatusCode::OK, "{method} {key}");
            let names: Vec<&str> = reply.headers.keys().map(|name| name.as_str()).collect();
            let shown = names.iter().any(|name| name.contains("generation"));
            assert!(!shown, "{method} {key}: {names:?}");
            assert!(
                names
                    .iter()
                    .all(|name| !name.starts_with("x-amz-meta-tierstore")),
                "{method} {key}: {names:?}"
            );
        }
    }

    // An object without a generation counts as 0: a copy at generation 1 replaces it.
    claim(&node, "wb/t2/", 1).await;
    node.rig.put("wb/t2/old", b"old").await;
    assert_eq!(generation_of(&node, "wb/t2/old").await, None);
    node.put("wb/t2/old", &[DISK], b"new").await;
    wait_until("the copy passed", || node.outbox.unpassed() == 0).await;
    assert_eq!(bytes_of(&node, "wb/t2/old").await, "new");
    assert_eq!(generation_of(&node, "wb/t2/old").await, Some(1));
    node.stop().await;

    // Over S3: the generation is kept as the metadata of the object, and read back by a HEAD.
    let s3 = FakeS3::start().await;
    let capabilities = Capabilities {
        conditional_put: true,
        ..Capabilities::default()
    };
    let backend = S3Backend::new(s3.config(capabilities)).unwrap();
    let absent = PutCondition::Absent;
    let put = backend.put_stream_generation("wb/t1/s3", Some(8), body_of(b"s3 bytes"), absent, 4);
    put.await.unwrap();
    assert_eq!(backend.head("wb/t1/s3").await.unwrap().generation, Some(4));
    backend
        .put("wb/t1/plain", Bytes::from_static(b"x"))
        .await
        .unwrap();
    assert_eq!(backend.head("wb/t1/plain").await.unwrap().generation, None);
}

/// A node `N` that holds `PREFIX` at generation 1 and has an overwrite of `key` at `disk` whose
/// copy waits, before its `HEAD` of the key, at the gate it gives; and a node `M` that shares its
/// upstream and holds no claim yet. Gives `(N, M, the gate, the boot clock)`.
async fn two_nodes(dir: &str, key: &str) -> (Node, Node, crate::Gate, Arc<Mono>) {
    let n_rig = Rig::writing(&format!("{dir}-n"));
    let m_rig = n_rig.beside(&format!("{dir}-m"));
    let upstream = n_rig.upstream.clone();
    let boot = Arc::new(Mono::new());
    // N's `HEAD`s, which are its copier's, go through a wrapper that holds the first of `key`.
    let held = Arc::new(GateBackend::new(upstream.clone()));
    let gate = held.gate(Op::Head, key, Phase::Pre);
    let n = node_of(n_rig, "node-n", held, &boot);
    let m = node_of(m_rig, "node-m", upstream, &boot);
    claim(&n, PREFIX, 1).await;
    n.put(key, &[DISK], b"from n").await;
    gate.parked().await;
    (n, m, gate, boot)
}

/// Asserts that a plain put at `hot` by the node that holds `G + 1` is written with the generation
/// `G + 1`, and that the copy of an overwrite of `G` that the node `N` made before, whose `HEAD`
/// comes after it, sees the generation, sends nothing, and keeps its record as fenced: the upstream
/// keeps the bytes of the node that holds the higher generation.
#[tokio::test]
async fn a_claimants_write_through_carries_the_generation_and_is_fenced() {
    let key = "wb/t1/k";
    let (n, m, gate, _boot) = two_nodes("generation-fence", key).await;
    claim(&m, PREFIX, 2).await;
    let reply = send(&m, "PUT", key, &[], b"from m").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(generation_of(&n, key).await, Some(2));
    assert_eq!(bytes_of(&n, key).await, "from m");

    assert!(gate.release());
    let fenced = |record: &crate::outbox_copier::KeptRecord| {
        record.key == key
            && matches!(
                record.why,
                Kept::Fenced {
                    generation: 1,
                    higher: 2
                }
            )
    };
    wait_until("N's record is fenced", || {
        n.outbox.kept().iter().any(fenced)
    })
    .await;
    assert_eq!(n.outbox.unpassed(), 1);
    assert!(
        n.outbox.lookup(key).is_none(),
        "a fenced record is not served"
    );
    assert_eq!(generation_of(&n, key).await, Some(2));
    assert_eq!(bytes_of(&n, key).await, "from m");
    m.stop().await;
    n.stop().await;
}

/// Asserts the named residual: a write by a node that holds no claim on the prefix carries no
/// generation, so the copy of the node `N`, whose claim is at generation 1, replaces it.
#[tokio::test]
async fn a_write_by_a_node_without_a_claim_can_be_replaced_by_a_lower_generation() {
    let key = "wb/t1/k";
    let (n, m, gate, _boot) = two_nodes("generation-residual", key).await;
    let reply = send(&m, "PUT", key, &[], b"from m").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(generation_of(&n, key).await, None);
    assert_eq!(bytes_of(&n, key).await, "from m");

    assert!(gate.release());
    wait_until("N's copy landed", || n.outbox.unpassed() == 0).await;
    assert_eq!(bytes_of(&n, key).await, "from n");
    assert_eq!(generation_of(&n, key).await, Some(1));
    assert!(n.outbox.kept().is_empty());
    m.stop().await;
    n.stop().await;
}

/// Asserts that a plain put at `hot` by a claimant reads the key's object once and writes under what
/// it found: where the key has none the write is create-only (`Put`), over an object of a lower
/// generation or of none it is on that object's tag (`PutIfMatch`), and the object has the claim's
/// generation and the bytes of the put; the answer has the `ETag` of the new object.
#[tokio::test]
async fn a_claimants_plain_put_writes_its_generation_over_what_the_key_holds() {
    let (node, _boot) = lone("generation-plain");
    claim(&node, PREFIX, 2).await;
    let upstream = &node.rig.upstream;

    let key = "wb/t1/absent";
    let reply = send(&node, "PUT", key, &[], b"one").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let tag = node.rig.tamper.memory.head(key).await.unwrap().tag;
    assert_eq!(reply.header("etag"), format!("\"{tag}\""));
    assert_eq!(generation_of(&node, key).await, Some(2));
    assert_eq!(bytes_of(&node, key).await, "one");
    assert_eq!(upstream.calls_on(Op::Head, key), 1);
    assert_eq!(upstream.calls_on(Op::Put, key), 1);
    assert_eq!(upstream.calls_on(Op::PutIfMatch, key), 0);

    // Over its own object, whose generation is the claim's.
    let reply = send(&node, "PUT", key, &[], b"two").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(bytes_of(&node, key).await, "two");
    assert_eq!(generation_of(&node, key).await, Some(2));
    assert_eq!(upstream.calls_on(Op::PutIfMatch, key), 1);

    // Over an object of a lower generation, and over one with none.
    let lower = "wb/t1/lower";
    seed(&node, lower, 1, b"old").await;
    let plain = "wb/t1/plain";
    node.rig.put(plain, b"old").await;
    for key in [lower, plain] {
        let reply = send(&node, "PUT", key, &[], b"new").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        assert_eq!(bytes_of(&node, key).await, "new", "{key}");
        assert_eq!(generation_of(&node, key).await, Some(2), "{key}");
        assert_eq!(upstream.calls_on(Op::PutIfMatch, key), 1, "{key}");
    }
    assert_eq!(node.outbox.claims().superseded(PREFIX), None);
    node.stop().await;
}

/// Asserts that a plain put at `hot` over an object of a higher generation is `503 SlowDown` with
/// nothing written (no put reached the store, and the object keeps its bytes and its generation),
/// and that the node's claim ended at once, naming the higher generation: its next put at `disk` is
/// written through and answered at `hot`.
#[tokio::test]
async fn a_plain_put_over_a_higher_generation_is_slow_down_and_ends_the_claim() {
    let (node, _boot) = lone("generation-higher");
    claim(&node, PREFIX, 2).await;
    let key = "wb/t1/k";
    seed(&node, key, 5, b"newer").await;
    let reply = send(&node, "PUT", key, &[], b"older").await;
    assert_slow_down(&reply);
    assert_eq!(bytes_of(&node, key).await, "newer");
    assert_eq!(generation_of(&node, key).await, Some(5));
    let upstream = &node.rig.upstream;
    assert_eq!(
        upstream.calls_on(Op::Put, key) + upstream.calls_on(Op::PutIfMatch, key),
        0
    );
    assert_superseded(&node, 5);
    let reply = node.put("wb/t1/other", &[DISK], b"through").await;
    assert_eq!(reply.header("x-tierstore-ack"), "hot");
    node.stop().await;
}

/// Asserts that a plain put whose write finds the key changed since the `HEAD` (the store answers
/// `412` on the tag, `404` for an object that is gone, `409`, or `412` on `If-None-Match: *` for a
/// key that now has an object) is `503 SlowDown`, and nothing of it is stored; and that a failure
/// of the `HEAD`, or of the put, is the store's own answer.
#[tokio::test]
async fn a_plain_put_that_loses_its_race_is_slow_down() {
    let (node, _boot) = lone("generation-race");
    claim(&node, PREFIX, 2).await;
    let upstream = &node.rig.upstream;
    let cases = [
        (
            Op::PutIfMatch,
            Error::PreconditionFailed("k".to_owned()),
            true,
        ),
        (Op::PutIfMatch, Error::NotFound("k".to_owned()), true),
        (Op::PutIfMatch, Error::Conflict("k".to_owned()), true),
        (Op::Put, Error::AlreadyExists("k".to_owned()), false),
    ];
    for (index, (op, error, held)) in cases.into_iter().enumerate() {
        let key = format!("wb/t1/race-{index}");
        if held {
            seed(&node, &key, 1, b"kept").await;
        }
        upstream.fail_next_on(op, &key, error);
        let reply = send(&node, "PUT", &key, &[], b"lost").await;
        assert_slow_down(&reply);
        let kept = node.rig.tamper.memory.get(&key, None).await;
        assert_eq!(
            kept.ok(),
            held.then(|| Bytes::from_static(b"kept")),
            "{key}"
        );
    }
    assert_eq!(node.outbox.claims().superseded(PREFIX), None);

    let unavailable = Error::Unavailable("down".to_owned());
    for (op, key) in [(Op::Head, "wb/t1/head-fails"), (Op::Put, "wb/t1/put-fails")] {
        upstream.fail_next_on(op, key, unavailable.clone());
        let reply = send(&node, "PUT", key, &[], b"lost").await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{key}");
        assert_eq!(reply.code(), "ServiceUnavailable", "{key}");
        assert!(
            node.rig.tamper.memory.get(key, None).await.is_err(),
            "{key}"
        );
    }
    node.stop().await;
}

/// Asserts a put with `If-Match` by a claimant: it reads the key's object once and writes on the tag
/// the client named, with the claim's generation, answering as a put with `If-Match` does (`200`
/// with the new tag, `412` for another tag, `404` for a key with no object); over an object of a
/// higher generation it is `503 SlowDown`, written nowhere, and the claim ends.
#[tokio::test]
async fn a_swap_by_a_claimant_carries_the_generation() {
    let (node, _boot) = lone("generation-swap");
    claim(&node, PREFIX, 2).await;
    let key = "wb/t1/k";
    node.rig.put(key, b"old").await;
    let tag = node.rig.tamper.memory.head(key).await.unwrap().tag;
    let wrong = format!("\"{}\"", "0".repeat(tag.len()));
    let reply = send(&node, "PUT", key, &[("if-match", wrong.as_str())], b"lost").await;
    assert_eq!(
        reply.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        reply.body
    );
    assert_eq!(bytes_of(&node, key).await, "old");
    let named = format!("\"{tag}\"");
    let reply = send(&node, "PUT", key, &[("if-match", named.as_str())], b"new").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let after = node.rig.tamper.memory.head(key).await.unwrap();
    assert_eq!(reply.header("etag"), format!("\"{}\"", after.tag));
    assert_eq!(bytes_of(&node, key).await, "new");
    assert_eq!(after.generation, Some(2));

    let reply = send(
        &node,
        "PUT",
        "wb/t1/none",
        &[("if-match", named.as_str())],
        b"lost",
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    assert!(
        node.rig
            .tamper
            .memory
            .get("wb/t1/none", None)
            .await
            .is_err()
    );

    let higher = "wb/t1/higher";
    seed(&node, higher, 5, b"newer").await;
    let reply = send(
        &node,
        "PUT",
        higher,
        &[("if-match", named.as_str())],
        b"lost",
    )
    .await;
    assert_slow_down(&reply);
    assert_eq!(bytes_of(&node, higher).await, "newer");
    assert_superseded(&node, 5);
    node.stop().await;
}

/// Asserts that a create-only put at `hot` by a claimant is written with the claim's generation
/// and no `HEAD` before it, and that over a key that has an object it is `412` and leaves the
/// object, even one of a higher generation: it can only fill an absent key.
#[tokio::test]
async fn a_create_only_put_by_a_claimant_carries_the_generation_without_a_head() {
    let (node, _boot) = lone("generation-create");
    claim(&node, PREFIX, 2).await;
    let key = "wb/t1/k";
    let reply = send(&node, "PUT", key, &[CREATE], b"first").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(generation_of(&node, key).await, Some(2));
    assert_eq!(bytes_of(&node, key).await, "first");
    assert_eq!(node.rig.upstream.calls_on(Op::Head, key), 0);

    let reply = send(&node, "PUT", key, &[CREATE], b"second").await;
    assert_eq!(
        reply.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        reply.body
    );
    assert_eq!(bytes_of(&node, key).await, "first");
    let higher = "wb/t1/higher";
    seed(&node, higher, 5, b"newer").await;
    let reply = send(&node, "PUT", higher, &[CREATE], b"lost").await;
    assert_eq!(
        reply.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        reply.body
    );
    assert_eq!(bytes_of(&node, higher).await, "newer");
    assert_eq!(node.outbox.claims().superseded(PREFIX), None);
    node.stop().await;
}

/// Asserts a delete at `hot` by a claimant: of a key with no object it makes no delete; of one of a
/// lower generation or of none it deletes under the tag it read; of one of a higher generation it
/// is `503 SlowDown`, deletes nothing and ends the claim.
#[tokio::test]
async fn a_delete_by_a_claimant_is_made_under_the_tag_it_read() {
    let (node, _boot) = lone("generation-delete");
    claim(&node, PREFIX, 2).await;
    let upstream = &node.rig.upstream;

    let absent = "wb/t1/absent";
    let reply = send(&node, "DELETE", absent, &[], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(upstream.calls_on(Op::Head, absent), 1);
    assert_eq!(upstream.calls_on(Op::DeleteIfMatch, absent), 0);
    assert_eq!(upstream.calls_on(Op::Delete, absent), 0);

    let lower = "wb/t1/lower";
    seed(&node, lower, 1, b"old").await;
    let plain = "wb/t1/plain";
    node.rig.put(plain, b"old").await;
    for key in [lower, plain] {
        let reply = send(&node, "DELETE", key, &[], b"").await;
        assert_eq!(
            reply.status,
            StatusCode::NO_CONTENT,
            "{key}: {}",
            reply.body
        );
        assert!(
            node.rig.tamper.memory.get(key, None).await.is_err(),
            "{key}"
        );
        assert_eq!(upstream.calls_on(Op::DeleteIfMatch, key), 1, "{key}");
        assert_eq!(upstream.calls_on(Op::Delete, key), 0, "{key}");
    }

    let higher = "wb/t1/higher";
    seed(&node, higher, 5, b"newer").await;
    let reply = send(&node, "DELETE", higher, &[], b"").await;
    assert_slow_down(&reply);
    assert_eq!(bytes_of(&node, higher).await, "newer");
    assert_eq!(upstream.calls_on(Op::DeleteIfMatch, higher), 0);
    assert_superseded(&node, 5);
    node.stop().await;
}

/// Asserts that a delete whose key changed between its `HEAD` and its delete (the store answers
/// `412`, `404` or `409`) reads again and goes on, so that a later round deletes it; that after 8
/// rounds with no end it is `503 SlowDown`; and that another failure of the delete ends it with the
/// store's own answer.
#[tokio::test]
async fn a_delete_that_loses_its_race_reads_again_up_to_eight_times() {
    let (node, _boot) = lone("generation-delete-race");
    claim(&node, PREFIX, 2).await;
    let upstream = &node.rig.upstream;
    let races = [
        Error::PreconditionFailed("k".to_owned()),
        Error::NotFound("k".to_owned()),
        Error::Conflict("k".to_owned()),
    ];
    for (index, error) in races.into_iter().enumerate() {
        let key = format!("wb/t1/race-{index}");
        seed(&node, &key, 1, b"old").await;
        upstream.fail_next_on(Op::DeleteIfMatch, &key, error);
        let reply = send(&node, "DELETE", &key, &[], b"").await;
        assert_eq!(
            reply.status,
            StatusCode::NO_CONTENT,
            "{key}: {}",
            reply.body
        );
        assert!(
            node.rig.tamper.memory.get(&key, None).await.is_err(),
            "{key}"
        );
        assert_eq!(upstream.calls_on(Op::DeleteIfMatch, &key), 2, "{key}");
        assert_eq!(upstream.calls_on(Op::Head, &key), 2, "{key}");
    }

    let key = "wb/t1/always";
    seed(&node, key, 1, b"old").await;
    for _ in 0..8 {
        let error = Error::PreconditionFailed(key.to_owned());
        upstream.fail_next_on(Op::DeleteIfMatch, key, error);
    }
    let reply = send(&node, "DELETE", key, &[], b"").await;
    assert_slow_down(&reply);
    assert_eq!(bytes_of(&node, key).await, "old");
    assert_eq!(upstream.calls_on(Op::DeleteIfMatch, key), 8);
    assert_eq!(upstream.calls_on(Op::Head, key), 8);

    let key = "wb/t1/fails";
    seed(&node, key, 1, b"old").await;
    upstream.fail_next_on(
        Op::DeleteIfMatch,
        key,
        Error::Unavailable("down".to_owned()),
    );
    let reply = send(&node, "DELETE", key, &[], b"").await;
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    assert_eq!(reply.code(), "ServiceUnavailable");
    assert_eq!(upstream.calls_on(Op::DeleteIfMatch, key), 1);
    assert_eq!(bytes_of(&node, key).await, "old");
    node.stop().await;
}

/// Asserts that each key of a bulk delete by a claimant is deleted as a single delete is: a key of
/// a lower generation and a key with no object are `Deleted`, and a key of a higher generation is
/// an `Error` `SlowDown` that leaves its object and ends the claim, without failing the others.
#[tokio::test]
async fn a_bulk_delete_by_a_claimant_is_made_key_by_key_under_the_generation() {
    let (node, _boot) = lone("generation-bulk");
    claim(&node, PREFIX, 2).await;
    seed(&node, "wb/t1/a", 1, b"old").await;
    seed(&node, "wb/t1/b", 5, b"newer").await;
    let doc = "<Delete><Object><Key>wb/t1/a</Key></Object><Object><Key>wb/t1/b</Key></Object>\
               <Object><Key>wb/t1/c</Key></Object></Delete>";
    let sum = checksum("content-md5", doc.as_bytes());
    let uri = format!("/{BUCKET}?delete");
    let md5 = [("content-md5", sum.as_str())];
    let reply = node
        .answer(sign(&node.config, "POST", &uri, &md5, doc.as_bytes()))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    for key in ["wb/t1/a", "wb/t1/c"] {
        let reported = format!("<Deleted><Key>{key}</Key></Deleted>");
        assert!(reply.body.contains(&reported), "{key}: {}", reply.body);
    }
    let refused =
        format!("<Error><Key>wb/t1/b</Key><Code>SlowDown</Code><Message>{SLOW_DOWN}</Message>");
    assert!(reply.body.contains(&refused), "{}", reply.body);
    assert!(node.rig.tamper.memory.get("wb/t1/a", None).await.is_err());
    assert_eq!(bytes_of(&node, "wb/t1/b").await, "newer");
    assert_superseded(&node, 5);
    node.stop().await;
}

/// A PUT of `key` at `disk` whose body comes through `chunks`, signed for `body`.
fn streamed_put<S: futures::Stream<Item = Bytes> + Send + 'static>(
    node: &Node,
    key: &str,
    body: &[u8],
    chunks: S,
) -> Request<StreamBody<impl futures::Stream<Item = Result<Frame<Bytes>, std::io::Error>> + use<S>>>
{
    let uri = format!("/{BUCKET}/{key}");
    let (parts, _) = sign(&node.config, "PUT", &uri, &[DISK], body).into_parts();
    let frames = chunks.map(|chunk| Ok(Frame::data(chunk)));
    Request::from_parts(parts, StreamBody::new(frames))
}

/// Asserts that a put whose claim lapsed before its trailer (its record is void and its body is
/// written through from its lane), and a put by a node whose claim has lapsed, carry no generation:
/// the objects they leave count as generation 0.
#[tokio::test]
async fn a_void_record_and_an_unclaimed_write_carry_no_generation() {
    let (node, boot) = lone("generation-void");
    let node = Arc::new(node);
    claim(&node, PREFIX, 2).await;
    let (send_chunk, chunks) = futures::channel::mpsc::unbounded();
    let request = streamed_put(&node, "wb/t1/void", b"void body", chunks);
    let answering = tokio::spawn({
        let node = Arc::clone(&node);
        async move { node.answer(request).await }
    });
    send_chunk
        .unbounded_send(Bytes::from_static(b"void "))
        .unwrap();
    wait_until("the put holds its slot", || node.outbox.reserved() == 1).await;
    boot.advance(Duration::from_millis(MINUTE));
    send_chunk
        .unbounded_send(Bytes::from_static(b"body"))
        .unwrap();
    drop(send_chunk);
    let reply = answering.await.unwrap();
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.header("x-tierstore-ack"), "hot");
    assert_eq!(bytes_of(&node, "wb/t1/void").await, "void body");
    assert_eq!(generation_of(&node, "wb/t1/void").await, None);

    let reply = send(&node, "PUT", "wb/t1/lapsed", &[], b"unclaimed").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(bytes_of(&node, "wb/t1/lapsed").await, "unclaimed");
    assert_eq!(generation_of(&node, "wb/t1/lapsed").await, None);
    let reply = send(&node, "PUT", "wb/t1/lapsed-new", &[CREATE], b"unclaimed").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(generation_of(&node, "wb/t1/lapsed-new").await, None);
    // A key under no open prefix, and a key with no claimable prefix (too few segments), have no
    // claim to carry, whatever the node holds.
    claim(&node, PREFIX, 3).await;
    for key in ["plain/k", "wb/short"] {
        let reply = send(&node, "PUT", key, &[], b"unclaimed").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        assert_eq!(generation_of(&node, key).await, None, "{key}");
    }
    let node = Arc::into_inner(node).expect("the one node");
    node.stop().await;
}
