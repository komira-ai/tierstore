//! The earlier claimants through the node's front (slice C2 of
//! `docs/design/write-behind-ownership.md`, 4.4 and 7): a move by release then claim, with no
//! drain, after which the old node takes itself out of `earlier` once its records have passed; a
//! claim past `earlier_max`, refused `409 EarlierFull`; and the call of `outbox lost`.

use std::num::NonZeroU32;
use std::sync::Arc;

use bytes::Bytes;
use serde_json::{Value, json};

use super::super::LOST;
use super::super::testing::{CREATE, DISK, Node, READER};
use super::{CLAIM, RELEASE};
use crate::faulty::{FaultyBackend, Op};
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::outbox::claims::claim_key;
use crate::server::testing::{Never, Reply, texts};
use crate::{Backend, Clock, MemoryBackend, Mono};

const MINUTE: u64 = 60_000;
const STATE: &str = "state/";

/// A node of the scratch directory of `rig` whose keys under `wb/` are claimed a segment below it,
/// with its claim objects in `store` and its deadlines on `boot`, and `earlier_max` of `most`.
fn claiming(rig: Rig, store: &Arc<FaultyBackend>, boot: &Arc<Mono>, most: usize) -> Node {
    let (store, boot): (Arc<dyn Backend>, Arc<dyn Clock>) = (store.clone(), boot.clone());
    let change = |settings: &mut crate::server::outbox::node::OutboxSettings| {
        settings.open[0].claim_segments = NonZeroU32::new(1);
        settings.earlier_max = most;
    };
    Node::claiming(rig, Arc::new(Never), change, Some((store, boot)))
}

fn store() -> Arc<FaultyBackend> {
    Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())))
}

fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("JSON: {}", reply.body))
}

async fn post(node: &Node, path: &str, body: &Value) -> Reply {
    node.call("POST", path, body.to_string().as_bytes()).await
}

/// The claim object of `prefix` in `store`, as JSON.
async fn stored(store: &dyn Backend, prefix: &str) -> Value {
    let bytes = store.get(&claim_key(STATE, prefix), None).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// The earlier claimants of the claim object of `prefix`, each its node and generation.
async fn earlier(store: &dyn Backend, prefix: &str) -> Vec<(String, u64)> {
    let object = stored(store, prefix).await;
    let entries = object["earlier"].as_array().unwrap().iter();
    let entry = |e: &Value| {
        let node = e["node"].as_str().unwrap().to_owned();
        (node, e["generation"].as_u64().unwrap())
    };
    entries.map(entry).collect()
}

/// Asserts a move (design 12.1, `a_release_then_claim_moves_a_prefix_with_no_drain`): N answers a
/// create-only put at `disk` under the prefix, N releases with that record not passed, and M's
/// claim at the next generation is granted at once, M answering a put at `disk`; the claim object
/// lists N in `earlier` at its generation while N's record has not passed (a drain then leaves it),
/// and once N's copy has landed in its upstream, N's drain takes N out. The parts that need
/// generations in records, the fence and the reads of N's records through `earlier` are slices C3
/// and C4.
#[tokio::test]
async fn a_release_then_claim_moves_a_prefix_with_no_drain() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let n_rig = Rig::writing("earlier-move-n");
    let gate = n_rig.tamper.hold_puts();
    let n = claiming(n_rig, &store, &boot, 8);
    let m = claiming(Rig::writing("earlier-move-m"), &store, &boot, 8);
    let n_id = n.outbox.claims().node().to_owned();
    assert_ne!(n_id, m.outbox.claims().node());
    let claim = |generation: u64| json!({"prefix": "wb/t1/", "generation": generation, "valid_for_ms": MINUTE});
    assert_eq!(
        post(&n, CLAIM, &claim(1)).await.status,
        hyper::StatusCode::OK
    );
    let reply = n.put("wb/t1/seg-1", &[DISK, CREATE], b"n's segment").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk");
    wait_until("a copy waits upstream", || n.rig.tamper.at_puts() >= 1).await;
    let released = post(&n, RELEASE, &json!({"prefix": "wb/t1/", "generation": 1})).await;
    assert_eq!(json_of(&released)["unpassed"], 1);

    let granted = post(&m, CLAIM, &claim(2)).await;
    assert_eq!(
        json_of(&granted),
        json!({"prefix": "wb/t1/", "generation": 2})
    );
    let reply = m.put("wb/t1/seg-2", &[DISK, CREATE], b"m's segment").await;
    assert_eq!(
        reply.header("x-tierstore-ack"),
        "disk",
        "M answers at disk at once"
    );
    assert_eq!(earlier(store.as_ref(), "wb/t1/").await, [(n_id.clone(), 1)]);
    n.outbox.drain_earlier().await;
    assert_eq!(
        earlier(store.as_ref(), "wb/t1/").await,
        [(n_id.clone(), 1)],
        "N's record has not passed"
    );

    gate.add_permits(1 << 20);
    wait_until("N's record passed", || n.outbox.unpassed() == 0).await;
    assert_eq!(
        n.rig.tamper.memory.get("wb/t1/seg-1", None).await.unwrap(),
        "n's segment"
    );
    n.outbox.drain_earlier().await;
    assert_eq!(
        earlier(store.as_ref(), "wb/t1/").await,
        Vec::<(String, u64)>::new()
    );
    assert_eq!(
        stored(store.as_ref(), "wb/t1/").await["node"],
        m.outbox.claims().node()
    );
    n.stop().await;
    m.stop().await;
}

/// Asserts the front's `409 EarlierFull`: a claim that would list more earlier claimants than the
/// node's `earlier_max` names them, writes nothing and is counted refused.
#[tokio::test]
async fn a_claim_past_earlier_max_is_409_earlier_full() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = claiming(Rig::writing("earlier-full"), &store, &boot, 1);
    let object = json!({
        "format": 1, "prefix": "wb/t1/", "generation": 2, "node": "node-y", "peer": "",
        "earlier": [{"generation": 1, "node": "node-x", "peer": ""}],
    });
    let key = claim_key(STATE, "wb/t1/");
    store
        .put(&key, Bytes::from(object.to_string()))
        .await
        .unwrap();
    let reply = post(
        &node,
        CLAIM,
        &json!({"prefix": "wb/t1/", "generation": 3, "valid_for_ms": MINUTE}),
    )
    .await;
    assert_eq!(reply.status, hyper::StatusCode::CONFLICT, "{}", reply.body);
    assert_eq!(reply.code(), "EarlierFull");
    assert_eq!(
        texts(&reply.body, "Message").concat(),
        "the claim of wb/t1/ would list 2 earlier claimants, more than the 1 kept (earlier_max): retry once one of node-x, node-y has copied its records of the prefix, or name a node that is gone with tierstore outbox lost"
    );
    assert_eq!(stored(store.as_ref(), "wb/t1/").await, object);
    assert_eq!(node.outbox.claims().answers(), [0, 0, 1]);
    node.stop().await;
}

/// Asserts the call of `outbox lost` on the front: it takes the node out of `earlier` in each
/// claim object that lists it and answers the count; and what it refuses: a body that is not the
/// shape, an empty id and this node's own id (400), a store that fails (503 with `retry-after`),
/// a key that is not the full key (403), and a node with no outbox or no `state_prefix` (400).
#[tokio::test]
async fn the_lost_call_takes_the_node_out_and_refuses_what_it_cannot_do() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = claiming(Rig::writing("earlier-lost-call"), &store, &boot, 8);
    let object = json!({
        "format": 1, "prefix": "wb/t1/", "generation": 2, "node": "node-y", "peer": "",
        "earlier": [{"generation": 1, "node": "gone", "peer": ""}],
    });
    let key = claim_key(STATE, "wb/t1/");
    store
        .put(&key, Bytes::from(object.to_string()))
        .await
        .unwrap();
    let done = post(&node, LOST, &json!({"node": "gone"})).await;
    assert_eq!(done.status, hyper::StatusCode::OK, "{}", done.body);
    assert_eq!(
        json_of(&done),
        json!({"node": "gone", "claims": 1, "unreadable": 0})
    );
    assert_eq!(
        earlier(store.as_ref(), "wb/t1/").await,
        Vec::<(String, u64)>::new()
    );

    let own = node.outbox.claims().node().to_owned();
    let shape =
        "The body must be a JSON object with \"node\", a string: the id of the node that is lost.";
    for (body, wanted) in [
        (json!([1]), shape.to_owned()),
        (json!({"node": 7}), shape.to_owned()),
        (json!({"node": ""}), "name the node that is lost".to_owned()),
        (
            json!({"node": own}),
            format!("{own} is this node: a node that answers is not lost"),
        ),
    ] {
        let reply = post(&node, LOST, &body).await;
        assert_eq!(reply.status, hyper::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(reply.code(), "InvalidRequest");
        assert_eq!(texts(&reply.body, "Message").concat(), wanted);
    }
    store.fail_next(Op::List, 1);
    let failed = post(&node, LOST, &json!({"node": "gone"})).await;
    assert_eq!(
        (failed.status, failed.code()),
        (
            hyper::StatusCode::SERVICE_UNAVAILABLE,
            "SlowDown".to_owned()
        )
    );
    assert_eq!(failed.header("retry-after"), "1");
    let reader = node
        .call_as(READER, "POST", LOST, b"{\"node\": \"gone\"}")
        .await;
    assert_eq!(reader.status, hyper::StatusCode::FORBIDDEN);
    node.stop().await;

    let (store, boot) = (self::store(), Arc::new(Mono::new()));
    let (store, boot): (Arc<dyn Backend>, Arc<dyn Clock>) = (store.clone(), boot.clone());
    let no_prefix = Node::claiming(
        Rig::writing("earlier-lost-no-prefix"),
        Arc::new(Never),
        |settings| settings.state_prefix = None,
        Some((store, boot)),
    );
    let reply = post(&no_prefix, LOST, &json!({"node": "gone"})).await;
    assert_eq!(reply.status, hyper::StatusCode::BAD_REQUEST);
    assert_eq!(
        texts(&reply.body, "Message").concat(),
        "this node has no outbox.state_prefix, under which the claim objects are"
    );
    no_prefix.stop().await;

    let cache = Rig::with("earlier-lost-none", |config| config.write_through = true);
    let (server, config) = super::super::testing::front_of(&cache);
    let signed = crate::server::auth::sign(&config, "POST", LOST, &[], b"{\"node\": \"gone\"}");
    let response = server.handle(signed).await;
    assert_eq!(response.status(), hyper::StatusCode::BAD_REQUEST);
}

/// Asserts the node's drain loop, with no call of the test: a release with nothing unpassed wakes
/// it, and it takes the node out of `earlier` of a claim another node wrote over its own; a claim
/// refused over an object that lists the node (its claim lapsed) wakes it too; and an outbox that
/// no longer takes writes (stopped, as after a hand-over) changes no claim object.
#[tokio::test]
async fn the_drain_loop_drains_on_a_release_and_a_refusal_and_not_once_stopped() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let n = claiming(Rig::writing("earlier-loop-n"), &store, &boot, 8);
    let m = claiming(Rig::writing("earlier-loop-m"), &store, &boot, 8);
    let n_id = n.outbox.claims().node().to_owned();
    // N's claim of wb/t3/ lasts two minutes, so that it is still live when the refusal on wb/t2/
    // wakes the loop.
    let claim = |prefix: &str, generation: u64| {
        let valid_for = if prefix == "wb/t3/" {
            2 * MINUTE
        } else {
            MINUTE
        };
        json!({"prefix": prefix, "generation": generation, "valid_for_ms": valid_for})
    };
    let listed = |prefix: &'static str| {
        let store = Arc::clone(&store);
        async move { earlier(store.as_ref(), prefix).await }
    };
    for prefix in ["wb/t1/", "wb/t2/", "wb/t3/"] {
        assert_eq!(
            post(&n, CLAIM, &claim(prefix, 1)).await.status,
            hyper::StatusCode::OK
        );
        assert_eq!(
            post(&m, CLAIM, &claim(prefix, 2)).await.status,
            hyper::StatusCode::OK
        );
        assert_eq!(listed(prefix).await, [(n_id.clone(), 1)]);
    }

    let released = post(&n, RELEASE, &json!({"prefix": "wb/t1/", "generation": 1})).await;
    assert_eq!(json_of(&released)["unpassed"], 0);
    let mut turns = 0;
    while !listed("wb/t1/").await.is_empty() {
        turns += 1;
        assert!(turns < 100_000, "the loop never drained wb/t1/");
        tokio::task::yield_now().await;
    }

    boot.advance(std::time::Duration::from_millis(MINUTE));
    let refused = post(&n, CLAIM, &claim("wb/t2/", 1)).await;
    assert_eq!(
        refused.status,
        hyper::StatusCode::CONFLICT,
        "{}",
        refused.body
    );
    let mut turns = 0;
    while !listed("wb/t2/").await.is_empty() {
        turns += 1;
        assert!(turns < 100_000, "the loop never drained wb/t2/");
        tokio::task::yield_now().await;
    }

    assert_eq!(listed("wb/t3/").await, [(n_id.clone(), 1)], "still live");
    n.outbox.stop();
    boot.advance(std::time::Duration::from_millis(MINUTE));
    assert_eq!(n.outbox.claims().due(), ["wb/t3/"]);
    n.outbox.drain_earlier().await;
    assert_eq!(
        listed("wb/t3/").await,
        [(n_id.clone(), 1)],
        "a stopped outbox drains nothing"
    );
    n.stop().await;
    m.stop().await;
}
