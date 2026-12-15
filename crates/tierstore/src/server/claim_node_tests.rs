//! The test node of the ownership contract: what it opens from a node file, what it refuses, and
//! how it answers a call that cannot be made.

use std::sync::Arc;

use tierstore_testkit::dir::TestDir;

use super::*;
use crate::server::testing::Never;
use crate::{MemoryBackend, Mono, TestClock};

/// A world for one node: a memory store, a wall clock, a boot clock and a sleeper that never ends.
fn wiring() -> Wiring {
    let clock = Arc::new(TestClock::new());
    clock.set(1_800_000_000_000);
    Wiring {
        upstream: Arc::new(MemoryBackend::new()),
        clock,
        boot: Arc::new(Mono::new()),
        sleeper: Arc::new(Never),
    }
}

/// Asserts that a node opens from the text of [`node_file`]: it has an id and the loopback
/// address its peer channel was bound at, says what it is when printed, answers `/metricz` with
/// the peer reads' series at zero, refuses a request it cannot make naming its target, and stops
/// twice as once.
#[tokio::test]
async fn a_node_opens_from_its_file_and_answers_until_it_stops() {
    let dir = TestDir::under(std::env::temp_dir(), "claim-node-opens");
    let given = wiring();
    assert!(format!("{given:?}").starts_with("Wiring"));
    let node = ClaimNode::open(dir.path(), &node_file(dir.path()), given)
        .await
        .unwrap();
    assert!(!node.id().is_empty());
    let peer = node.peer().unwrap().to_owned();
    assert!(peer.starts_with("127.0.0.1:"), "{peer}");
    assert!(format!("{node:?}").contains(&peer));
    let metrics = node.metricz().await;
    assert!(
        metrics.contains("tierstore_peer_reads_total{outcome=\"record\"} 0"),
        "{metrics}"
    );
    let refused = node.send("GET", "/no uri", &[], b"").await.unwrap_err();
    assert!(
        refused.to_string().starts_with("/no uri is no request: "),
        "{refused}"
    );
    node.stop().await;
    node.stop().await;
}

/// Asserts what a node refuses to open from: a key file it cannot write, a text the loader
/// refuses, a node over the cold tier alone, a cache node with no outbox, and a peer key file
/// that is not there, each named.
#[tokio::test]
async fn a_node_names_what_it_cannot_open_from() {
    let dir = TestDir::under(std::env::temp_dir(), "claim-node-refuses");
    let text = node_file(dir.path());

    let missing = dir.path().join("missing");
    let unwritable = ClaimNode::open(&missing, &text, wiring())
        .await
        .unwrap_err();
    assert!(
        matches!(unwritable, ClaimNodeError::KeyFile { .. }),
        "{unwritable}"
    );

    let garbled = ClaimNode::open(dir.path(), "not = [toml", wiring())
        .await
        .unwrap_err();
    assert!(matches!(garbled, ClaimNodeError::Config(_)), "{garbled}");

    let local = text.find("[local_cache]").unwrap();
    let cold = text.find("[cold_store]").unwrap();
    let first_policy = text.find("[[policy]]").unwrap();
    let cold_alone = format!("{}{}", &text[..local], &text[cold..first_policy]);
    let plain = ClaimNode::open(dir.path(), &cold_alone, wiring())
        .await
        .unwrap_err();
    assert_eq!(
        plain.to_string(),
        "the node file is not that of a cache node with [local_cache.outbox]"
    );

    // The cache node without its outbox, and without the prefix open to write-behind, which
    // needs one.
    let outbox = text.find("[local_cache.outbox]").unwrap();
    let behind = text.find("[[policy]]\nprefix         =").unwrap();
    let no_outbox = format!("{}{}", &text[..outbox], &text[cold..behind]);
    let cache = ClaimNode::open(dir.path(), &no_outbox, wiring())
        .await
        .unwrap_err();
    assert_eq!(
        cache.to_string(),
        "the node file is not that of a cache node with [local_cache.outbox]"
    );

    let elsewhere = text.replace(PEER_KEY_FILE, "absent-key");
    let keyless = ClaimNode::open(dir.path(), &elsewhere, wiring())
        .await
        .unwrap_err();
    assert!(matches!(keyless, ClaimNodeError::Outbox(_)), "{keyless}");
}
