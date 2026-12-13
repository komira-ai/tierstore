//! `tierstore outbox claim`, `renew`, `release` and `lost` against a node served on a loopback port: what
//! they print and the status they exit with, and the generation words they take.

use std::num::NonZeroU32;
use std::sync::Arc;

use bytes::Bytes;
use serde_json::{Value, json};

use super::Generation;
use crate::server::local_cache::testing::Rig as CacheRig;
use crate::server::ops::outbox_calls::testing::Node;
use crate::server::outbox::claims::claim_key;
use crate::server::testing::Never;
use crate::server::verbs::outbox_testing::{Files, Ran, verb};
use crate::server::verbs::testing::status;
use crate::{Backend, Clock, MemoryBackend, Mono};

/// Asserts that the verbs claim, renew and release a prefix on the node, each saying what the node
/// did on standard output with status 0 (`next` claims one more than the stored generation, and
/// the release names the records of the node under the prefix that have not passed); and that a
/// refusal of the node is printed in its words with status 1.
#[tokio::test]
async fn the_verbs_claim_renew_and_release_a_prefix() {
    let store: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let boot: Arc<dyn Clock> = Arc::new(Mono::new());
    let node = Node::claiming(
        CacheRig::writing("outbox-verb-claims"),
        Arc::new(Never),
        |settings| settings.open[0].claim_segments = NonZeroU32::new(1),
        Some((store, boot)),
    );
    let files = Files::new("outbox-verb-claims");
    let (at, serving) = node.serve().await;
    let file = files.write(at, Some("state/"));
    let config = file.to_str().unwrap();
    let ok = |out: &str| Ran {
        code: status(0),
        out: out.to_owned(),
        err: String::new(),
    };
    let claim = [
        "claim",
        "--config",
        config,
        "wb/t1/",
        "next",
        "--valid-for-ms",
        "60000",
    ];
    assert_eq!(verb(&claim).await, ok("claimed wb/t1/ at generation 1\n"));
    let renew = [
        "renew",
        "--config",
        config,
        "wb/t1/",
        "1",
        "--valid-for-ms",
        "60000",
    ];
    assert_eq!(verb(&renew).await, ok("renewed wb/t1/ at generation 1\n"));
    let release = ["release", "--config", config, "wb/t1/", "1"];
    assert_eq!(
        verb(&release).await,
        ok("released wb/t1/ at generation 1; 0 records of this node under it have not passed\n")
    );
    let ran = verb(&renew).await;
    let said = "tierstore outbox renew: the node answered 409 Conflict: NotClaimed: this node does not hold a live claim of wb/t1/ at generation 1\n";
    let wanted = Ran {
        code: status(1),
        out: String::new(),
        err: said.to_owned(),
    };
    assert_eq!(ran, wanted);
    let claim = [
        "claim",
        "--config",
        config,
        "wb/t1/",
        "4",
        "--valid-for-ms",
        "60000",
    ];
    assert_eq!(verb(&claim).await, ok("claimed wb/t1/ at generation 4\n"));
    serving.abort();
    node.stop().await;
}

/// Asserts `tierstore outbox lost` (design 12.1, `outbox_lost_removes_the_node_from_earlier`):
/// after the verb, no claim object lists the node, every other entry and field is as it was, and
/// the verb says on standard output how many objects listed it and how many it left because they
/// do not read, with status 0; the node's refusal of its own id is printed in its words with
/// status 1.
#[tokio::test]
async fn outbox_lost_removes_the_node_from_earlier() {
    let memory = Arc::new(MemoryBackend::new());
    let (store, boot): (Arc<dyn Backend>, Arc<dyn Clock>) = (memory.clone(), Arc::new(Mono::new()));
    let node = Node::claiming(
        CacheRig::writing("outbox-verb-lost"),
        Arc::new(Never),
        |settings| settings.open[0].claim_segments = NonZeroU32::new(1),
        Some((store, boot)),
    );
    let entry =
        |node: &str, generation: u64| json!({"generation": generation, "node": node, "peer": ""});
    let objects = [
        ("wb/t1/", json!([entry("gone", 1), entry("node-y", 2)])),
        ("wb/t2/", json!([entry("gone", 4)])),
        ("wb/t3/", json!([entry("node-y", 1)])),
    ];
    for (prefix, earlier) in &objects {
        let object = json!({"format": 1, "prefix": prefix, "generation": 9, "node": "node-m", "peer": "", "earlier": earlier, "zz_later": [1]});
        let key = claim_key("state/", prefix);
        memory
            .put(&key, Bytes::from(object.to_string()))
            .await
            .unwrap();
    }
    let unread =
        json!({"format": 2, "prefix": "wb/t4/", "earlier": [entry("gone", 1)]}).to_string();
    memory
        .put(&claim_key("state/", "wb/t4/"), Bytes::from(unread.clone()))
        .await
        .unwrap();
    let files = Files::new("outbox-verb-lost");
    let (at, serving) = node.serve().await;
    let file = files.write(at, Some("state/"));
    let config = file.to_str().unwrap();
    assert_eq!(
        verb(&["lost", "--config", config, "gone"]).await,
        Ran {
            code: status(0),
            out: "gone is no longer an earlier claimant in 2 claim objects; 1 claim objects do not read and were left as they are\n".to_owned(),
            err: String::new(),
        }
    );
    for (prefix, _) in &objects {
        let bytes = memory
            .get(&claim_key("state/", prefix), None)
            .await
            .unwrap();
        let object: Value = serde_json::from_slice(&bytes).unwrap();
        let named: Vec<&str> = object["earlier"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["node"].as_str().unwrap())
            .collect();
        assert!(!named.contains(&"gone"), "{prefix}: {object}");
        assert_eq!(object["zz_later"], json!([1]), "{prefix}");
    }
    let t1 = memory
        .get(&claim_key("state/", "wb/t1/"), None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&t1).unwrap()["earlier"],
        json!([entry("node-y", 2)])
    );
    let t4 = memory
        .get(&claim_key("state/", "wb/t4/"), None)
        .await
        .unwrap();
    assert_eq!(t4, unread);

    let own = node.outbox.claims().node().to_owned();
    let ran = verb(&["lost", "--config", config, &own]).await;
    let said = format!(
        "tierstore outbox lost: the node answered 400 Bad Request: InvalidRequest: {own} is this node: a node that answers is not lost\n"
    );
    assert_eq!(
        ran,
        Ran {
            code: status(1),
            out: String::new(),
            err: said
        }
    );
    serving.abort();
    node.stop().await;
}

/// Asserts the words a claim takes for its generation: a number, or `next`; any other word is
/// refused naming it.
#[test]
fn a_generation_is_a_number_or_next() {
    assert_eq!("7".parse::<Generation>(), Ok(Generation::At(7)));
    assert_eq!("next".parse::<Generation>(), Ok(Generation::Next));
    assert_eq!(
        "last".parse::<Generation>(),
        Err("\"last\" is neither a generation (a number) nor next".to_owned())
    );
}
