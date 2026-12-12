//! The holds of the tree store's placements on their packs (`trees/named.rs`) follow what keeps
//! each placement: an image's packs are held as a tree of records' are; a renewed lease holds them
//! past the lease's first end; a mount's attachment and a read hold them past the lease, until the
//! last of them ends. Once nothing keeps the placement, a pass removes the closed entry of its pack
//! as any other. The evictor's clock and the cache's are moved by hand; the passes are run by the
//! tests.
//!
//! Catches: a hold that misses an image's packs, one that ends at the lease's first end though the
//! lease was renewed, one that ends with the lease while a mount or a read still holds the
//! placement, and one that outlives what kept the placement.

use std::time::Duration;

use tierstore_testkit::dir::TestDir;

use super::named_tests::{OTHER, PACK, node_parts, placed, removed, trees_of, whole, written};
use super::stack::{self, Stack};
use super::stack_tests::holding;
use super::testing::MIB;
use crate::server::local_cache::testing::Rig;
use crate::server::local_cache::trees::testing::{Bench, fs_at};
use crate::server::local_cache::trees::{PlacementId, TreeStore};

/// A lease of a minute.
const MINUTE: Duration = Duration::from_secs(60);

/// A node of `name` restarted over a placement of the bench's tree with a lease of a minute (an
/// image of it if `image`), with its read path at a target of 1 MiB and its tree store open: the
/// rig, the read path, the tree store and the placement. Its scratch directory is `dir`.
async fn node(dir: &TestDir, name: &str, image: bool) -> (Rig, Stack, TreeStore, PlacementId) {
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let (rig, placement) = if image {
        let bench = Bench::new(name).await;
        let mut request = bench.image_request(vec![fs_at("jobs/1")]);
        request.ttl = Some(MINUTE);
        let placement = bench.store.create_image(request).unwrap().placement;
        let Bench { rig, .. } = bench;
        (rig, placement)
    } else {
        placed(name, Some(MINUTE)).await
    };
    let stack = stack::start(node_parts(&root, MIB, &legacy, &holding(&[]))).unwrap();
    stack.first_take().await;
    let trees = trees_of(&rig, &stack);
    (rig, stack, trees, placement)
}

/// Writes the entries of [`PACK`] and [`OTHER`] in `stack`'s store and lets both go: they are
/// closed, 4 MiB against the target of 1 MiB. Their data files.
fn closed_pair(stack: &Stack) -> (std::path::PathBuf, std::path::PathBuf) {
    let named = written(stack, PACK, 2);
    let other = written(stack, OTHER, 2);
    assert_eq!(stack.store().let_go_unused().unwrap(), 2);
    (named, other)
}

/// Asserts that a placement of an image holds the packs the image's files are read from: a pass
/// keeps the entry of [`PACK`] and removes the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packs_of_an_image_placed_are_held() {
    let dir = TestDir::under(std::env::temp_dir(), "tsholds-image");
    let (_rig, stack, _trees, _placement) = node(&dir, "tsholds-image-cache", true).await;
    let (named, other) = closed_pair(&stack);
    assert!(stack.pass().is_some());
    assert!(whole(&named), "the entry of the image's pack is kept");
    assert!(removed(&other));
}

/// Asserts that a lease renewed to ten minutes holds the placement's packs past the minute it was
/// given first, and that once the renewed lease has ended too, a pass removes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewed_lease_holds_the_packs_until_its_new_end() {
    let dir = TestDir::under(std::env::temp_dir(), "tsholds-renew");
    let (rig, stack, trees, placement) = node(&dir, "tsholds-renew-cache", false).await;
    trees.renew(&placement, 10 * MINUTE).unwrap();
    let (named, _other) = closed_pair(&stack);
    rig.clock.advance(2 * 60_000);
    assert!(stack.pass().is_some());
    assert!(whole(&named), "held past the first end of the lease");
    rig.clock.advance(10 * 60_000);
    assert!(stack.pass().is_some());
    assert!(removed(&named), "the renewed lease has ended");
}

/// Asserts that a mount's attachment holds the placement's packs past the end of its lease, and
/// that once the mount detaches (the placement then ends), a pass removes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attached_placement_holds_its_packs_past_its_lease_until_detached() {
    let dir = TestDir::under(std::env::temp_dir(), "tsholds-attach");
    let (rig, stack, trees, placement) = node(&dir, "tsholds-attach-cache", false).await;
    trees.attach(&placement, "run-1").unwrap();
    trees.attach(&placement, "run-2").unwrap();
    let (named, _other) = closed_pair(&stack);
    rig.clock.advance(2 * 60_000);
    assert!(stack.pass().is_some());
    assert!(whole(&named), "held by the mount past the lease");
    assert!(trees.detach(&placement, "run-1"));
    assert!(stack.pass().is_some());
    assert!(whole(&named), "the other run holds it still");
    assert!(trees.detach(&placement, "run-2"));
    assert!(trees.placement(&placement).is_none(), "the placement ended");
    assert!(stack.pass().is_some());
    assert!(removed(&named), "removed once nothing holds the placement");
}

/// Asserts that a read open on the placement holds its packs past the end of its lease, and that
/// once the read ends, a pass removes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_on_a_placement_holds_its_packs_past_its_lease_until_it_ends() {
    let dir = TestDir::under(std::env::temp_dir(), "tsholds-read");
    let (rig, stack, trees, placement) = node(&dir, "tsholds-read-cache", false).await;
    let read = trees.open_read(&placement).unwrap();
    let (named, _other) = closed_pair(&stack);
    rig.clock.advance(2 * 60_000);
    assert!(stack.pass().is_some());
    assert!(whole(&named), "held by the read past the lease");
    drop(read);
    assert!(stack.pass().is_some());
    assert!(removed(&named), "removed once the read ended");
}
