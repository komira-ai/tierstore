//! The claim calls on a node's front (`server::ops::outbox_calls::claim_calls`; slice C1 of
//! `docs/design/write-behind-ownership.md`), and the writes of a node under a prefix with claim
//! segments: answered at `disk` only while the node holds the claim, at `hot` without it, and
//! written through from the lane when the trailer finds the claim gone.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use http_body_util::StreamBody;
use hyper::body::Frame;
use hyper::{Request, StatusCode};
use serde_json::{Value, json};

use super::super::testing::{CREATE, DISK, Node, READER};
use super::{CLAIM, RELEASE, RENEW};
use crate::faulty::{FaultyBackend, Op};
use crate::server::auth::sign;
use crate::server::local_cache::AckLevel;
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::outbox::claims::{Asked, Claims, claim_key};
use crate::server::outbox::node::Through;
use crate::server::testing::{BUCKET, Never, Reply, checksum, texts};
use crate::{Backend, Clock, MemoryBackend, Mono};

const MINUTE: u64 = 60_000;

/// A node of the scratch directory `name` whose keys under `wb/` are claimed a segment below it,
/// by the node `node-a`, with its claim objects in `store` and its deadlines on `boot`.
fn claiming(name: &str, store: &Arc<FaultyBackend>, boot: &Arc<Mono>) -> Node {
    claiming_rig(Rig::writing(name), store, boot)
}

fn claiming_rig(rig: Rig, store: &Arc<FaultyBackend>, boot: &Arc<Mono>) -> Node {
    let (store, boot): (Arc<dyn Backend>, Arc<dyn Clock>) = (store.clone(), boot.clone());
    let change = |settings: &mut crate::server::outbox::node::OutboxSettings| {
        settings.open[0].claim_segments = NonZeroU32::new(1);
        settings.node = "node-a".to_owned();
    };
    Node::claiming(rig, Arc::new(Never), change, Some((store, boot)))
}

fn store() -> Arc<FaultyBackend> {
    Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())))
}

fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("JSON: {}", reply.body))
}

fn message(reply: &Reply) -> String {
    texts(&reply.body, "Message").concat()
}

/// A call of `path` with the JSON `body`.
async fn post(node: &Node, path: &str, body: &Value) -> Reply {
    node.call("POST", path, body.to_string().as_bytes()).await
}

/// Claims `prefix` at `generation` for a minute: the answer must be 200.
async fn claim(node: &Node, prefix: &str, generation: Value) -> Value {
    let body = json!({"prefix": prefix, "generation": generation, "valid_for_ms": MINUTE});
    let reply = post(node, CLAIM, &body).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    json_of(&reply)
}

/// What the node says of `prefix`.
async fn claimed(node: &Node, prefix: &str) -> Value {
    let reply = node
        .call("GET", &format!("/_tierstore/v1/claims/{prefix}"), b"")
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    json_of(&reply)
}

/// Asserts the claims call: the state of the node's claim of a prefix, its generation and the
/// records of the node under it that have not passed, while held, after the release and once they
/// passed; and `none` for a prefix the node never claimed. The release answers the same count.
#[tokio::test]
async fn the_claims_call_reports_the_count_on_the_node() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let rig = Rig::writing("claim-calls-count");
    let gate = rig.tamper.hold_puts();
    let node = claiming_rig(rig, &store, &boot);
    assert_eq!(
        claim(&node, "wb/t1/", json!("next")).await,
        json!({"prefix": "wb/t1/", "generation": 1})
    );
    for key in ["wb/t1/a", "wb/t1/b"] {
        let reply = node.put(key, &[DISK, CREATE], b"bytes").await;
        assert_eq!(reply.header("x-tierstore-ack"), "disk");
    }
    // The gate holds the node's report too (it has a state prefix, for its claims): a copy and the
    // report may wait at once.
    wait_until("a copy waits upstream", || node.rig.tamper.at_puts() >= 1).await;
    assert_eq!(
        claimed(&node, "wb/t1/").await,
        json!({"prefix": "wb/t1/", "state": "held", "generation": 1, "unpassed": 2})
    );
    let released = post(
        &node,
        RELEASE,
        &json!({"prefix": "wb/t1/", "generation": 1}),
    )
    .await;
    assert_eq!(released.status, StatusCode::OK, "{}", released.body);
    assert_eq!(
        json_of(&released),
        json!({"prefix": "wb/t1/", "generation": 1, "unpassed": 2})
    );
    assert_eq!(
        claimed(&node, "wb/t1/").await,
        json!({"prefix": "wb/t1/", "state": "released", "generation": 1, "unpassed": 2})
    );
    assert_eq!(node.outbox.metrics().claims, [0, 0, 1]);
    // Every put from now on, the report's among them, goes on.
    gate.add_permits(1 << 20);
    wait_until("the records passed", || node.outbox.unpassed() == 0).await;
    assert_eq!(claimed(&node, "wb/t1/").await["unpassed"], 0);
    assert_eq!(
        node.outbox.metrics().claims,
        [0, 0, 0],
        "a released claim whose records passed is in no state"
    );
    assert_eq!(
        claimed(&node, "wb/t9/").await,
        json!({"prefix": "wb/t9/", "state": "none", "generation": null, "unpassed": 0})
    );
    node.stop().await;
}

/// Asserts that a put or a delete at `disk` under a claimable prefix the node holds no claim on,
/// or of a key with no claimable prefix, goes through: answered at `hot`, in the upstream, with
/// nothing in the outbox, and counted `unclaimed`.
#[tokio::test]
async fn a_put_on_a_node_without_the_claim_is_answered_hot() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = claiming("claim-calls-hot", &store, &boot);
    for key in ["wb/t1/a", "wb/a"] {
        let reply = node.put(key, &[DISK], b"through").await;
        assert_eq!(reply.header("x-tierstore-ack"), "hot", "{key}");
        assert_eq!(
            node.rig.tamper.memory.get(key, None).await.unwrap(),
            "through"
        );
    }
    let uri = format!("/{BUCKET}/wb/t1/a");
    let deleted = node
        .answer(sign(&node.config, "DELETE", &uri, &[DISK], b""))
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(deleted.header("x-tierstore-ack"), "hot");
    assert!(node.rig.tamper.memory.get("wb/t1/a", None).await.is_err());
    assert_eq!(node.outbox.unpassed(), 0);
    assert_eq!(node.outbox.written_through(Through::Unclaimed), 3);
    claim(&node, "wb/t1/", json!(1)).await;
    let reply = node.put("wb/t1/a", &[DISK], b"behind").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk");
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

/// Asserts that a put whose claim lapses while its body streams (its trailer comes after the
/// deadline) is not answered at `disk`: its record is void, its body is read back from its lane
/// and written through, answered at `hot`, and the outbox holds nothing of it.
#[tokio::test]
async fn a_void_body_is_written_through_from_its_lane() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = Arc::new(claiming("claim-calls-void", &store, &boot));
    claim(&node, "wb/t1/", json!(1)).await;
    let (send, chunks) = futures::channel::mpsc::unbounded();
    let request = streamed_put(&node, "wb/t1/a", b"void body", chunks);
    let answering = tokio::spawn({
        let node = Arc::clone(&node);
        async move { node.answer(request).await }
    });
    send.unbounded_send(Bytes::from_static(b"void ")).unwrap();
    wait_until("the put holds its slot", || node.outbox.reserved() == 1).await;
    boot.advance(Duration::from_millis(MINUTE));
    send.unbounded_send(Bytes::from_static(b"body")).unwrap();
    drop(send);
    let reply = answering.await.unwrap();
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.header("x-tierstore-ack"), "hot");
    assert_eq!(
        node.rig.tamper.memory.get("wb/t1/a", None).await.unwrap(),
        "void body"
    );
    assert_eq!(node.outbox.unpassed(), 0);
    assert!(node.outbox.lookup("wb/t1/a").is_none());
    assert_eq!(node.outbox.reserved(), 0);
    let node = Arc::into_inner(node).expect("the one node");
    node.stop().await;
}

/// Asserts what the claim calls refuse: a body that is not the shape, a prefix that is not
/// claimable, a generation of 0, `next` for a renewal or a release, a time of 0 or none, a claim
/// over a higher generation or of another node (409 `ClaimConflict`), a renewal of a claim the node
/// does not hold (409 `NotClaimed`), a claim object that does not read (409 `ClaimUnreadable`), a
/// store that fails (503), and a key that is not the full key (403).
#[tokio::test]
async fn the_claim_calls_refuse_what_they_cannot_do() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = claiming("claim-calls-refused", &store, &boot);
    let shape = "The body must be a JSON object with \"prefix\", a string, \"generation\", a \
                 number (or \"next\" for a claim), and \"valid_for_ms\", a number (not for a release).";
    let cases = [
        (
            CLAIM,
            json!([1]),
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            shape.to_owned(),
        ),
        (
            CLAIM,
            json!({"prefix": "wb/t1/a/", "generation": 1, "valid_for_ms": 1}),
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            "\"wb/t1/a/\" is not a claimable prefix on this node: a policy's prefix open to \
             write-behind and exactly its claim_segments more segments, each ended by /"
                .to_owned(),
        ),
        (
            CLAIM,
            json!({"prefix": "wb/t1/", "generation": 0, "valid_for_ms": 1}),
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            "the generation must be at least 1".to_owned(),
        ),
        (
            CLAIM,
            json!({"prefix": "wb/t1/", "generation": "last", "valid_for_ms": 1}),
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            shape.to_owned(),
        ),
        (
            CLAIM,
            json!({"prefix": "wb/t1/", "generation": 1}),
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            shape.to_owned(),
        ),
        (
            CLAIM,
            json!({"prefix": "wb/t1/", "generation": 1, "valid_for_ms": 0}),
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            "valid_for_ms must be at least 1".to_owned(),
        ),
        (
            RENEW,
            json!({"prefix": "wb/t1/", "generation": "next", "valid_for_ms": 1}),
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            "\"next\" is only for a claim: a renewal or a release names its generation".to_owned(),
        ),
        (
            RENEW,
            json!({"prefix": "wb/t1/", "generation": 1, "valid_for_ms": 1}),
            StatusCode::CONFLICT,
            "NotClaimed",
            "this node does not hold a live claim of wb/t1/ at generation 1".to_owned(),
        ),
    ];
    for (path, body, status, code, words) in cases {
        let reply = post(&node, path, &body).await;
        assert_eq!(
            (reply.status, reply.code()),
            (status, code.to_owned()),
            "{body}"
        );
        assert_eq!(message(&reply), words, "{body}");
    }
    let asked = node
        .call("GET", "/_tierstore/v1/claims/wb%2Ft1%2Fa%2F", b"")
        .await;
    assert_eq!(
        (asked.status, asked.code()),
        (StatusCode::BAD_REQUEST, "InvalidRequest".to_owned())
    );
    assert_eq!(
        message(&asked),
        "\"wb/t1/a/\" is not a claimable prefix on this node: a policy's prefix open to \
         write-behind and exactly its claim_segments more segments, each ended by /"
    );

    claim(&node, "wb/t1/", json!(2)).await;
    let renewed = post(
        &node,
        RENEW,
        &json!({"prefix": "wb/t1/", "generation": 2, "valid_for_ms": 1}),
    )
    .await;
    assert_eq!(
        json_of(&renewed),
        json!({"prefix": "wb/t1/", "generation": 2})
    );
    let other = json!({"format": 1, "prefix": "wb/t2/", "generation": 5, "node": "node-b"});
    let key = claim_key("state/", "wb/t2/");
    store
        .put(&key, Bytes::from(other.to_string()))
        .await
        .unwrap();
    let conflict = post(
        &node,
        CLAIM,
        &json!({"prefix": "wb/t2/", "generation": 5, "valid_for_ms": 1}),
    )
    .await;
    assert_eq!(
        (conflict.status, conflict.code()),
        (StatusCode::CONFLICT, "ClaimConflict".to_owned())
    );
    assert_eq!(
        message(&conflict),
        "the claim of wb/t2/ is at generation 5 on node node-b"
    );
    let released = post(
        &node,
        RELEASE,
        &json!({"prefix": "wb/t1/", "generation": 1}),
    )
    .await;
    assert_eq!(
        (released.status, released.code()),
        (StatusCode::CONFLICT, "NotClaimed".to_owned())
    );
    store.delete(&key).await.unwrap();
    store.put(&key, Bytes::from_static(b"[]")).await.unwrap();
    let unreadable = post(
        &node,
        CLAIM,
        &json!({"prefix": "wb/t2/", "generation": 6, "valid_for_ms": 1}),
    )
    .await;
    assert_eq!(unreadable.code(), "ClaimUnreadable");
    store.fail_next(Op::Get, 1);
    let failed = post(
        &node,
        CLAIM,
        &json!({"prefix": "wb/t3/", "generation": 1, "valid_for_ms": 1}),
    )
    .await;
    assert_eq!(
        (failed.status, failed.code()),
        (StatusCode::SERVICE_UNAVAILABLE, "SlowDown".to_owned())
    );
    assert_eq!(failed.header("retry-after"), "1");
    let reader = node.call_as(READER, "POST", CLAIM, b"{}").await;
    assert_eq!(reader.status, StatusCode::FORBIDDEN);
    let reader = node
        .call_as(READER, "GET", "/_tierstore/v1/claims/wb/t1/", b"")
        .await;
    assert_eq!(reader.status, StatusCode::FORBIDDEN);
    assert_eq!(node.outbox.claims().answers(), [1, 1, 3]);
    assert_eq!(node.outbox.metrics().claim_answers, [1, 1, 3]);
    node.stop().await;
}

/// Asserts that a node with no outbox takes no claim (400) and knows of none, and that a node
/// whose outbox has no `state_prefix` refuses a claim (400).
#[tokio::test]
async fn a_node_without_an_outbox_or_a_state_prefix_takes_no_claim() {
    let cache = Rig::with("claim-calls-none", |config| config.write_through = true);
    let (server, config) = super::super::testing::front_of(&cache);
    let body = json!({"prefix": "wb/t1/", "generation": 1, "valid_for_ms": 1}).to_string();
    let response = server
        .handle(sign(&config, "POST", CLAIM, &[], body.as_bytes()))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = server
        .handle(sign(
            &config,
            "GET",
            "/_tierstore/v1/claims/wb/t1/",
            &[],
            b"",
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let (store, boot) = (store(), Arc::new(Mono::new()));
    let (store, boot): (Arc<dyn Backend>, Arc<dyn Clock>) = (store.clone(), boot.clone());
    let node = Node::claiming(
        Rig::writing("claim-calls-no-prefix"),
        Arc::new(Never),
        |settings| {
            settings.open[0].claim_segments = NonZeroU32::new(1);
            settings.state_prefix = None;
        },
        Some((store, boot)),
    );
    let reply = post(
        &node,
        CLAIM,
        &json!({"prefix": "wb/t1/", "generation": 1, "valid_for_ms": 1}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        message(&reply),
        "this node has no outbox.state_prefix to keep its claims under"
    );
    node.stop().await;
}

/// A claiming node (as [`claiming`]) whose policy sets `disk` for the keys under `wb/`, so that a
/// delete that names no level, as each of a bulk delete's does, goes behind under the claim.
fn claiming_at_disk(name: &str, store: &Arc<FaultyBackend>, boot: &Arc<Mono>) -> Arc<Node> {
    let rig = Rig::with(name, |config| {
        config.write_through = true;
        config.acks = vec![("wb/".to_owned(), Some(AckLevel::Disk))];
    });
    Arc::new(claiming_rig(rig, store, boot))
}

/// Two puts under `wb/t1/` whose bodies stay open, each past the start of its record: they hold
/// both lanes of the node (it has two), so a delete behind that comes next holds its slot and
/// waits for a lane, and its trailer is written only once [`Held::end`] has let the puts end.
struct Held {
    sends: Vec<futures::channel::mpsc::UnboundedSender<Bytes>>,
    answering: Vec<tokio::task::JoinHandle<Reply>>,
}

impl Held {
    async fn lanes(node: &Arc<Node>) -> Self {
        let taken = Arc::new(AtomicUsize::new(0));
        let (mut sends, mut answering) = (Vec::new(), Vec::new());
        for key in ["wb/t1/p0", "wb/t1/p1"] {
            let (send, chunks) = futures::channel::mpsc::unbounded();
            let counted = Arc::clone(&taken);
            let chunks = chunks.inspect(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
            });
            let request = streamed_put(node, key, b"held body", chunks);
            let node = Arc::clone(node);
            answering.push(tokio::spawn(async move { node.answer(request).await }));
            send.unbounded_send(Bytes::from_static(b"held ")).unwrap();
            sends.push(send);
        }
        // A put reads its body only once it has begun its record on a lane.
        wait_until("both puts hold a lane", || {
            taken.load(Ordering::SeqCst) == 2
        })
        .await;
        Self { sends, answering }
    }

    /// Ends the puts' bodies, and asserts that each, whose claim is gone by then, is written
    /// through and answered at `hot`.
    async fn end(self, node: &Node) {
        for send in self.sends {
            send.unbounded_send(Bytes::from_static(b"body")).unwrap();
        }
        for answering in self.answering {
            let reply = answering.await.unwrap();
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            assert_eq!(reply.header("x-tierstore-ack"), "hot");
        }
        for key in ["wb/t1/p0", "wb/t1/p1"] {
            let held = node.rig.tamper.memory.get(key, None).await.unwrap();
            assert_eq!(held, "held body", "{key}");
        }
    }
}

/// Releases the node's claim of `wb/t1/` at generation 1.
async fn release(node: &Node) {
    let body = json!({"prefix": "wb/t1/", "generation": 1});
    let released = post(node, RELEASE, &body).await;
    assert_eq!(released.status, StatusCode::OK, "{}", released.body);
}

/// Asserts that a `DELETE` that took its slot behind while the claim was live, and whose trailer
/// is written after the claim was released, is written through: the key is gone from the
/// upstream, the outbox holds no record of it, and the answer is `204` at `hot`, counted at `hot`
/// and never at `disk`.
#[tokio::test]
async fn a_void_delete_is_written_through() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = claiming_at_disk("claim-calls-void-delete", &store, &boot);
    let old = Bytes::from_static(b"old");
    node.rig.tamper.memory.put("wb/t1/d", old).await.unwrap();
    claim(&node, "wb/t1/", json!(1)).await;
    let held = Held::lanes(&node).await;
    let uri = format!("/{BUCKET}/wb/t1/d");
    let request = sign(&node.config, "DELETE", &uri, &[DISK], b"");
    let deleting = tokio::spawn({
        let node = Arc::clone(&node);
        async move { node.answer(request).await }
    });
    wait_until("the delete holds its slot", || node.outbox.reserved() == 3).await;
    release(&node).await;
    held.end(&node).await;
    let deleted = deleting.await.unwrap();
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(deleted.header("x-tierstore-ack"), "hot");
    assert!(node.rig.tamper.memory.get("wb/t1/d", None).await.is_err());
    assert!(node.outbox.lookup("wb/t1/d").is_none());
    assert_eq!((node.outbox.unpassed(), node.outbox.reserved()), (0, 0));
    let acks = node.outbox.metrics().acks;
    assert_eq!(
        (acks[AckLevel::Disk as usize], acks[AckLevel::Hot as usize]),
        (0, 3),
        "the two puts and the delete, at hot"
    );
    let node = Arc::into_inner(node).expect("the one node");
    node.stop().await;
}

/// Asserts the same of a bulk delete (`POST ?delete`): each of its keys took its slot behind
/// while the claim was live, and each, whose trailer is written after the release, is deleted in
/// the upstream, reported deleted, left out of the outbox, and counted at `hot`.
#[tokio::test]
async fn a_void_delete_of_a_bulk_delete_is_written_through() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = claiming_at_disk("claim-calls-void-deletes", &store, &boot);
    for key in ["wb/t1/d", "wb/t1/e"] {
        let old = Bytes::from_static(b"old");
        node.rig.tamper.memory.put(key, old).await.unwrap();
    }
    claim(&node, "wb/t1/", json!(1)).await;
    let held = Held::lanes(&node).await;
    let doc =
        "<Delete><Object><Key>wb/t1/d</Key></Object><Object><Key>wb/t1/e</Key></Object></Delete>";
    let sum = checksum("content-md5", doc.as_bytes());
    let uri = format!("/{BUCKET}?delete");
    let md5 = [("content-md5", sum.as_str())];
    let request = sign(&node.config, "POST", &uri, &md5, doc.as_bytes());
    let deleting = tokio::spawn({
        let node = Arc::clone(&node);
        async move { node.answer(request).await }
    });
    wait_until("both deletes hold their slots", || {
        node.outbox.reserved() == 4
    })
    .await;
    release(&node).await;
    held.end(&node).await;
    let deleted = deleting.await.unwrap();
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    for key in ["wb/t1/d", "wb/t1/e"] {
        let reported = format!("<Deleted><Key>{key}</Key></Deleted>");
        assert!(deleted.body.contains(&reported), "{key}: {}", deleted.body);
        assert!(
            node.rig.tamper.memory.get(key, None).await.is_err(),
            "{key}"
        );
        assert!(node.outbox.lookup(key).is_none(), "{key}");
    }
    assert!(!deleted.body.contains("<Error>"), "{}", deleted.body);
    assert_eq!((node.outbox.unpassed(), node.outbox.reserved()), (0, 0));
    let acks = node.outbox.metrics().acks;
    assert_eq!(
        (acks[AckLevel::Disk as usize], acks[AckLevel::Hot as usize]),
        (0, 4),
        "the two puts and the two deletes, at hot"
    );
    let node = Arc::into_inner(node).expect("the one node");
    node.stop().await;
}

/// A claim refused because the stored claim is of a higher generation than the node's own is the
/// first way the node learns that its claim was superseded (5.3 of
/// `docs/design/write-behind-ownership.md`): a renewal is answered from memory and cannot tell.
/// From the refusal the claim is ended: the claims call shows the generation that superseded it,
/// a renewal is `409 NotClaimed`, and a put asking `disk` is answered `hot`; a claim at a higher
/// generation replaces it, and the claims call no longer shows it.
#[tokio::test]
async fn a_claim_refused_at_a_higher_generation_ends_the_nodes_claim() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = claiming("claim-calls-superseded", &store, &boot);
    claim(&node, "wb/t1/", json!(2)).await;
    let (shared, clock): (Arc<dyn Backend>, Arc<dyn Clock>) = (store.clone(), boot.clone());
    let other = Claims::new(
        "node-b".to_owned(),
        Some("state/".to_owned()),
        shared,
        clock,
    );
    assert_eq!(
        other.claim("wb/t1/", Asked::At(3), MINUTE).await.unwrap(),
        3
    );
    claim(&node, "wb/t1/", json!(2)).await;
    assert_eq!(
        claimed(&node, "wb/t1/").await["state"],
        "held",
        "a renewal cannot tell"
    );

    boot.advance(Duration::from_millis(MINUTE));
    let body = json!({"prefix": "wb/t1/", "generation": 2, "valid_for_ms": MINUTE});
    let refused = post(&node, CLAIM, &body).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(
        message(&refused),
        "the claim of wb/t1/ is at generation 3 on node node-b"
    );
    let shown = json!({
        "prefix": "wb/t1/", "state": "released", "generation": 2, "unpassed": 0, "superseded": 3,
    });
    assert_eq!(claimed(&node, "wb/t1/").await, shown);
    let renewed = post(&node, RENEW, &body).await;
    assert_eq!(renewed.status, StatusCode::CONFLICT, "{}", renewed.body);
    let reply = node.put("wb/t1/a", &[DISK], b"through").await;
    assert_eq!(reply.header("x-tierstore-ack"), "hot");

    claim(&node, "wb/t1/", json!(4)).await;
    let held = json!({"prefix": "wb/t1/", "state": "held", "generation": 4, "unpassed": 0});
    assert_eq!(claimed(&node, "wb/t1/").await, held);
    node.stop().await;
}
