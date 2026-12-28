//! A read by [`LocalCache::open_whole`](crate::server::local_cache::LocalCache::open_whole) (the
//! mount provider's reads of a tree's L2 sidecar and list) of an object over `whole_fill_limit`:
//! the GET of the cache's own upstream, given on whole, with no `LOCATE` and no part of the engine;
//! copied into `obj/` by a cache that writes, so that the next such read is a hit there; while the
//! S3 front's read of the same object is still the engine's.

use tierstore_fetch::EngineConfig;

use super::testing::{LargeRig, MIB, collect, generation, object};
use crate::Op;
use crate::server::local_cache::testing::settled;

/// The key of a large object that is not named by its content (a key under `cas/l/` is checked
/// against its name, which these bytes are not).
const BIG: &str = "cas/whole";

/// The `LOCATE`s the front asked of the engine's upstream.
fn asked(rig: &LargeRig) -> u64 {
    rig.large.counters().counts().locates
}

// Catches: a read of a tree's list over `whole_fill_limit` sent to the engine, so that it takes a
// read buffer, a lane and cells of the path every large read of the node shares.
/// Asserts that a whole read of an object of three cells, over the one-cell limit, by a cache that
/// does not write, is the one GET of the cache's own upstream: every byte, no `LOCATE`, no part
/// asked of the engine's upstream, no read buffer taken; and that the S3 front's read of it after
/// is still routed to the engine (one `LOCATE`, parts of the engine's upstream).
#[tokio::test]
async fn a_whole_read_over_the_limit_is_its_get_and_never_the_engines() {
    let rig = LargeRig::new("whole-read-only");
    let bytes = object(3 * MIB, 1);
    rig.stored(BIG, &bytes, generation(1));
    let opened = rig.rig.cache.open_whole(BIG).await.unwrap();
    assert_eq!(opened.meta.size, 3 * MIB);
    assert_eq!(collect(opened.body).await.unwrap(), bytes.to_vec());
    assert_eq!(rig.rig.calls_on(Op::Get, BIG), 1);
    assert_eq!((asked(&rig), rig.locates()), (0, 0));
    assert!(rig.gets().is_empty());
    assert_eq!(rig.large.buffers.waits(), 0);
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(asked(&rig), 1);
    assert!(!rig.gets().is_empty());
}

// Catches: a list read whole but not kept, so that every preparation of the tree reads it from
// the store again.
/// Asserts that a cache that writes copies an object over the limit, read whole, into `obj/` as it
/// passes, and that the next whole read is a hit there: the cache's own upstream has had one GET of
/// it, and the engine's upstream neither a `LOCATE` nor a part.
#[tokio::test]
async fn a_whole_read_over_the_limit_is_kept_in_obj_and_read_again_from_it() {
    let rig = LargeRig::build(
        "whole-writes",
        usize::MAX,
        EngineConfig::default(),
        |config| {
            config.write_through = true;
            config.budget = 64 * MIB;
        },
        |store| store,
    );
    let bytes = object(3 * MIB, 2);
    rig.stored(BIG, &bytes, generation(2));
    let first = rig.rig.cache.open_whole(BIG).await.unwrap();
    assert_eq!(collect(first.body).await.unwrap(), bytes.to_vec());
    settled(&rig.rig.cache).await;
    assert!(rig.rig.has_file(BIG));
    let again = rig.rig.cache.open_whole(BIG).await.unwrap();
    assert_eq!(again.meta.size, 3 * MIB);
    assert_eq!(collect(again.body).await.unwrap(), bytes.to_vec());
    assert_eq!(rig.rig.calls_on(Op::Get, BIG), 1);
    assert_eq!(rig.locates(), 0);
    assert!(rig.gets().is_empty());
}
