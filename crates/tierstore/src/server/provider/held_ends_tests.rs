//! A hold ends with its holder (`docs/design/resource-budgets.md`, 5a.3, step H4): the groups a
//! mounted tree's session holds can be let go of once its source ends, and not before. The ends of
//! a source tried here are a `Release`, a `Sweep` that does not keep its run, the end of its
//! placement's lease, and the hand-over at `ready` (`end_all`), which ends every holder. Each test
//! fills the tree's one pack, checks that an eviction to a target of 0 lets nothing of it go while
//! the source holds it, ends the source, and checks that the same eviction now punches its cells.
//! The lease is moved on the cache's injected clock; no test sleeps.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use tierstore_fetch_api::entry::{Entry as _, EntrySpec};
use tierstore_fetch_api::ids::PackId;

use super::testing::{AGENT, Rig, source};
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::until;

/// The lease of a placement the tests' settings give: `trees.ttl` of an hour.
const LEASE_MS: u64 = 3600 * 1000;

/// A provider over a cache that serves its trees from a read path with a fake engine, with room
/// for every tree.
async fn roomy(name: &str) -> (Rig, Served) {
    let rig = Rig::new(name).await;
    let served = Served::new(&format!("{name}-served"), 1 << 30, 1 << 40);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    (rig, served)
}

/// The spec of the tree's one pack, as the session of the source `run` opened it.
fn pack_of(served: &Served, run: &str) -> EntrySpec {
    let session = served
        .trees
        .at(&Rig::place_of(run, 0))
        .expect("the tree is served");
    let pack = &session.tree().expect("a mounted tree").image().packs()[0];
    EntrySpec {
        pack: pack.id.clone(),
        size: pack.size,
    }
}

/// Mounts the source `js.1`, publishes every cell of its tree's pack, and asserts that an eviction
/// to a target of 0 lets none of them go: the session holds them. The pack's spec.
async fn held_and_filled(rig: &Rig, served: &Served, name: &str) -> EntrySpec {
    rig.mounted("js.1", 0).await;
    let spec = pack_of(served, "js.1");
    served.filled(&spec);
    assert_eq!(served.store.held_bytes(), spec.size);
    let report = served.evict_to_zero(&format!("{name}-held"));
    assert_eq!(
        (report.entries_removed, report.cells_punched),
        (0, 0),
        "a cell of a held group was let go"
    );
    spec
}

/// Asserts that once no hold is left on `pack` (none of its groups held, no byte of the cache
/// held), an eviction to a target of 0 punches its cells.
async fn let_go_once_unheld(served: &Served, pack: &PackId, name: &str) {
    until("the holds of the source end", || {
        served.store.held_bytes() == 0
            && served
                .store
                .entry(pack)
                .is_none_or(|entry| !entry.group_held(0))
    })
    .await;
    let report = served.evict_to_zero(&format!("{name}-unheld"));
    assert!(
        u64::from(report.entries_removed) + report.cells_punched > 0,
        "nothing of the pack was let go: {report:?}"
    );
}

/// Asserts that after the `Release` of the tree's one source, its groups can be punched: the
/// session goes with its last source, and its holds with it. Catches a hold that outlives its
/// source, which would pin the cache until the process exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_release_the_groups_of_its_tree_can_be_punched() {
    let name = "prov-ends-release";
    let (rig, served) = roomy(name).await;
    let spec = held_and_filled(&rig, &served, name).await;
    rig.provider.release(source("js.1", 0)).expect("released");
    let_go_once_unheld(&served, &spec.pack, name).await;
}

/// Asserts that a `Sweep` that keeps the run of one of two sources of a tree keeps the tree's
/// groups held (the other source still holds the session), and that a `Sweep` that keeps no run
/// ends them, after which they can be punched. Catches a sweep that ends the holds of a tree a run
/// it keeps still mounts, and one that leaves the holds of the runs it does not keep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sweep_that_omits_every_run_of_a_tree_ends_its_holds_and_one_that_keeps_a_run_does_not() {
    let name = "prov-ends-sweep";
    let (rig, served) = roomy(name).await;
    let spec = held_and_filled(&rig, &served, name).await;
    rig.mounted("js.2", 0).await;
    let released = rig
        .provider
        .sweep(AGENT, &["js.2".to_owned()], &[])
        .expect("swept");
    assert_eq!(released, 1, "the sweep released js.1 alone");
    assert!(!served.trees.holds(&Rig::place_of("js.1", 0)));
    assert!(served.trees.holds(&Rig::place_of("js.2", 0)));
    assert_eq!(served.store.held_bytes(), spec.size, "js.2 holds the tree");
    let report = served.evict_to_zero(&format!("{name}-kept"));
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));

    let swept = rig.provider.sweep(AGENT, &[], &[]).expect("swept");
    assert_eq!(swept, 1, "the sweep released js.2");
    let_go_once_unheld(&served, &spec.pack, name).await;
}

/// Asserts that a placement whose lease ends, with no `Release` and no `Sweep` (an agent that never
/// came back), ends its source in the read path and the tree's session with it, so the tree's
/// groups can be punched: the longest a hold outlives its agent is the lease. One millisecond
/// before the lease's end the tree store's sweep keeps the placement and the holds. Catches a purge
/// of a placement that leaves its source and its session, whose holds would last until the
/// process exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_placement_whose_lease_ends_ends_its_source_and_the_holds_of_its_session() {
    let name = "prov-ends-lease";
    let (rig, served) = roomy(name).await;
    let (store, clock) = (&rig.bench.store, &rig.bench.rig.clock);
    let mounted = clock.now();
    let spec = held_and_filled(&rig, &served, name).await;
    let path = Rig::place_of("js.1", 0);

    clock.set(mounted + LEASE_MS - 1);
    assert_eq!(store.sweep().placements, 0, "the lease runs still");
    assert!(served.trees.holds(&path));
    assert_eq!(served.store.held_bytes(), spec.size);

    clock.advance(1);
    assert_eq!(store.sweep().placements, 1, "the lease ended");
    assert!(!served.trees.holds(&path), "the source ended with it");
    assert!(served.trees.at(&path).is_none(), "and the session");
    let_go_once_unheld(&served, &spec.pack, name).await;
}

/// Asserts that the hand-over at `ready` ends the holds of every session: the instance taken over
/// from serves no tree any more and holds no byte of the cache, so nothing of its holds keeps the
/// tree's groups from the successor, which holds them again from its own placements. (This
/// instance itself removes nothing after `ready`: `large/named_tests.rs`.) Catches a hand-over
/// that keeps the sessions' holds in the instance that is about to exit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hand_over_at_ready_ends_the_holds_of_every_session() {
    let name = "prov-ends-hand";
    let (rig, served) = roomy(name).await;
    let _spec = held_and_filled(&rig, &served, name).await;
    served.trees.hand_over();
    until("the hand-over's holds end", || {
        !served.trees.letting_go() && served.store.held_bytes_by_holder().is_empty()
    })
    .await;
    assert_eq!(served.store.held_bytes(), 0);
}

/// Asserts that the read path ends a source whose placement's lease ended only if no placement is
/// at its path again (a new preparation of the source made meanwhile keeps it, and its holds);
/// once it ends the source, it no longer serves it. Catches an end of a lease that releases the
/// source a new placement at the same path holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_lease_keeps_a_source_placed_again_at_its_path() {
    let name = "prov-ends-again";
    let (rig, served) = roomy(name).await;
    let spec = held_and_filled(&rig, &served, name).await;
    let path = Rig::place_of("js.1", 0);
    assert!(!served.trees.end_source(&path, || false), "placed again");
    assert!(served.trees.holds(&path));
    assert_eq!(served.store.held_bytes(), spec.size);
    assert!(served.trees.end_source(&path, || true));
    assert!(!served.trees.holds(&path));
    assert!(!served.trees.end_source(&path, || true), "ended once");
}
