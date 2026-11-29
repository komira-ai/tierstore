//! The bound of the control socket's conversations: past it the accept loop takes no more
//! connections, and takes the next when one ends.

use futures::FutureExt as _;

use crate::server::handoff::testing::{connect, listening, scratch, send, settle, socket, within};
use crate::server::handoff::{Front, wire};
use crate::server::local_cache::testing::Rig;

use super::Offer;

/// Asserts that with as many silent takers connected as the bound allows, the gauge reads the
/// bound, another taker's request is not read (no answer, the connection waits in the socket's
/// queue) however many times the loop is let run, and that once a silent taker goes, the waiting
/// taker is answered with the offer and the gauge never reads above the bound.
#[tokio::test]
async fn a_connection_past_the_bound_waits_until_a_conversation_ends() {
    let (_dir, path) = scratch();
    let (s3, _) = listening();
    let rig = Rig::new("handoff-sessions-bound");
    let cache = rig.locked();
    let gauges = cache.ingest_gauges();
    let offer = Offer::bind(&path, vec![socket(Front::S3, &s3)])
        .unwrap()
        .with_lock(cache)
        .with_most_sessions(2);
    let serving = tokio::spawn(offer.serve());

    let first = connect(&path).await;
    let second = connect(&path).await;
    within("two conversations held", async {
        while gauges.handoff_sessions() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;

    let waiting = connect(&path).await;
    send(&waiting, &["take 1"]).await;
    settle().await;
    assert_eq!(gauges.handoff_sessions(), 2);
    assert!(
        wire::recv(&waiting).now_or_never().is_none(),
        "the request past the bound is not read"
    );

    drop(first);
    let offer = within("the waiting taker is answered", wire::recv(&waiting))
        .await
        .unwrap();
    assert_eq!(offer.lines[0], "offer");
    assert!(gauges.handoff_sessions() <= 2);
    drop(second);
    serving.abort();
}
