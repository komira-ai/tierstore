//! `tierstore outbox claim`, `renew` and `release` against a node served on a loopback port: what
//! they print and the status they exit with, and the generation words they take.

use std::num::NonZeroU32;
use std::sync::Arc;

use super::Generation;
use crate::server::local_cache::testing::Rig as CacheRig;
use crate::server::ops::outbox_calls::testing::Node;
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
