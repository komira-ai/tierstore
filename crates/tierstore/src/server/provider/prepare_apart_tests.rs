//! The preparation of a tree apart from the reads of other trees. A tree list over the node's
//! `whole_fill_limit` (a build node's is 1 MiB, and its tree lists are about 1.5 MB) is read whole
//! by the provider, not through the path of the large objects, whose read buffers, `LOCATE`s and
//! engine every large read of the node shares: so a slow read of another tree's list, which holds
//! the path's read buffers for as long as its client takes to read it, does not hold the
//! preparation of an unrelated tree.

use bytes::Bytes;

use super::names::SourceId;
use super::sources::Stage;
use super::testing::{READ_ONLY, Rig, sidecar_key_of, source};
use crate::server::local_cache::large::testing::Attached;
use crate::{Backend as _, ListEntry, ListKind, Mode, TreeList};

/// A tree of one empty file, `f<i>`: another tree for each `i`.
fn tree(i: u32) -> TreeList {
    TreeList {
        entries: vec![ListEntry {
            path: format!("f{i}"),
            kind: ListKind::File {
                mode: Mode::new(0o644).expect("a mode"),
                size: 0,
                source: None,
                sha256: None,
            },
        }],
    }
}

/// The bytes the cache's own upstream holds of `key`.
async fn stored(rig: &Rig, key: &str) -> Bytes {
    let memory = &rig.bench.rig.tamper.memory;
    memory.get(key, None).await.expect("an object put")
}

// Catches: the provider reading a tree's sidecar through the S3 front's path of large objects,
// so that its preparation waits for the read buffers that a read of another tree's list holds
// (on a build node, a list of 1.5 MB is over its `whole_fill_limit` of 1 MiB).
/// Asserts, over a cache whose every object is over `whole_fill_limit` and whose path of large
/// objects has one lane of read buffers, that while a read of tree 1's sidecar through the S3
/// front holds that lane (its first piece read, the rest not yet taken by its client), the
/// preparation of tree 2 places its tree: it waited for no read buffer, the lane is still the
/// other read's, and no `LOCATE` asked for tree 2's sidecar. Before the fix the preparation's read
/// of its sidecar waited for the lane, and the test fails with the panic, not a hang.
#[tokio::test]
async fn a_tree_is_prepared_while_a_slow_read_of_another_trees_list_holds_the_read_buffers() {
    let rig = Rig::over_cache("prov-apart", |cache| cache.whole_limit = 1).await;
    let path = Attached::to(&rig.bench.rig, 2);
    let (one, two) = (
        rig.put_list_v2(&tree(1)).await,
        rig.put_list_v2(&tree(2)).await,
    );
    let (slow, other) = (sidecar_key_of(&one), sidecar_key_of(&two));
    for key in [&slow, &other, &one, &two] {
        path.stored(key, &stored(&rig, key).await);
    }
    let held = rig.bench.rig.cache.open_read(&slow, None).await;
    let held = held.expect("a read of tree 1's sidecar");
    assert!(path.located().contains(&slow));
    assert_eq!(path.buffers_in_use(), 2);
    rig.provider
        .prepare(source("js.2", 0), &two, READ_ONLY)
        .expect("prepared");
    let id = SourceId::of(source("js.2", 0)).expect("a source");
    let mut seen = rig.provider.seen(&id).expect("a prepared source");
    let waits = async {
        while path.buffer_waits() == 0 {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        biased;
        now = seen.wait_for(|stage| *stage != Stage::Preparing) => {
            assert_eq!(now.map(|now| (*now).clone()).ok(), Some(Stage::Placed));
        }
        () = waits => panic!(
            "the preparation of tree 2 waits for the read buffers a read of tree 1 holds"
        ),
    }
    assert_eq!(path.buffer_waits(), 0);
    assert_eq!(path.buffers_in_use(), 2);
    assert!(!path.located().contains(&other));
    drop(held);
}
