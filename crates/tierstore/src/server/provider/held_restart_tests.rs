//! The holds of the trees a process before this one placed (`docs/design/resource-budgets.md`,
//! 5a.6, step H4): they are rebuilt from the placement record and the tree's L2 sidecar by
//! `resume`, not stored. After a restart, with no read and no `Mount`, every group of a placed
//! tree is held by name, charged once as the cache's bytes in use, and kept by an eviction to a
//! target of 0 (cells of an open entry) and by a removal of closed entries; the first `Mount`
//! takes the holds over with no gap and charges nothing more; its `Release` ends them. No closed
//! entry is removed until the first pass of `resume` has ended, nor, after a take of the write
//! role, until the pass that take starts has ended: an order on the end of the pass, not a timer.
//!
//! The passes of `resume` are held back by holding the provider's lock of them (`resuming`): at the
//! provider's start on a runtime of one thread, so the pass the provider spawns cannot run before
//! the test takes it; at a take, taken before the take begins its pass. The end of a pass is
//! waited for by its effect, a removal that removes, never by a timer.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{PackId, PackKey, PackRoot};
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_list::TreeListL2;

use super::Provider;
use super::serving::resume;
use super::testing::{Rig, list_of, settings, sidecar_of, source};
use crate::server::local_cache::Tick;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::testing::Bench;
use crate::server::lock::Received;

/// The spec of the one pack of the rig's tree, as the tree's L2 list names it.
fn pack_spec(rig: &Rig) -> EntrySpec {
    let v2 = list_of(&rig.bench.pack).encode_v2().expect("a list");
    let list = TreeListL2::open(sidecar_of(&rig.bench.pack, &v2)).expect("a list");
    let record = list.pack_record(0).expect("a pack");
    EntrySpec {
        pack: PackId {
            key: record.key,
            root: list.pack_root(0).expect("a root"),
        },
        size: record.pack_size,
    }
}

/// The spec of a pack no tree names, of `size` bytes.
fn other_spec(size: u64) -> EntrySpec {
    EntrySpec {
        pack: PackId {
            key: PackKey("cas/other".to_owned()),
            root: PackRoot::Digest([9; 32]),
        },
        size,
    }
}

/// Fills the entry of `spec` and lets it go: a closed entry of the volume, as the process before
/// left it.
fn closed(served: &Served, spec: &EntrySpec) {
    served.filled(spec);
    served.store.drop_unused();
    assert!(
        served.store.entry(&spec.pack).is_none(),
        "the entry is closed"
    );
}

/// A rig whose provider (the process before) prepared and mounted the source `js.1`, on a cache
/// with no read path, and a read path attached to the cache after it: the process that took over,
/// whose provider is not made yet.
async fn before_the_restart(name: &str) -> (Rig, Served) {
    before_the_restart_of(name, &["js.1"]).await
}

/// [`before_the_restart`], with the sources `runs` of the same tree mounted.
async fn before_the_restart_of(name: &str, runs: &[&str]) -> (Rig, Served) {
    let rig = Rig::new(name).await;
    for run in runs {
        rig.mounted(run, 0).await;
    }
    let served = Served::new(&format!("{name}-served"), 1 << 30, 1 << 40);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    (rig, served)
}

/// The provider of the process that took over, over the rig's tree store.
fn restarted(rig: &Rig) -> Provider {
    Provider::with(
        rig.bench.store.clone(),
        rig.bench.rig.cache.clone(),
        settings(),
    )
}

/// Asserts that after a restart, with no read and no `Mount`, the first pass of `resume` holds
/// every group of the placed tree by name and charges it once (the pack's bytes); that an eviction
/// to a target of 0 lets none of its cells go once an entry of the pack is open (a fill of another
/// tree opened it) and that, once nothing uses that entry, it stays open with its cells while a
/// removal of closed entries removes one no tree names; that the first `Mount` of one of its two
/// sources takes the holds over and charges nothing more; and that the `Release` of the last source
/// ends them, after which the closed entry is removed. Catches a restart that holds nothing of a
/// running job's tree until its next `Mount`, whose cells the evictor punches and whose closed
/// entries it removes meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_every_group_of_a_placed_tree_is_held_with_no_read_and_no_mount() {
    let name = "prov-restart-held";
    // Two sources of the same tree: one hold by name for both.
    let (rig, served) = before_the_restart_of(name, &["js.1", "js.2"]).await;
    let next = restarted(&rig);
    resume(&next.shared).await;
    let spec = pack_spec(&rig);
    let path = Rig::place_of("js.1", 0);
    assert!(served.trees.holds(&path));
    assert!(served.trees.holds(&Rig::place_of("js.2", 0)));
    assert!(served.trees.at(&path).is_none(), "no session");
    assert!(served.engine.ensures().is_empty(), "nothing asked");
    assert_eq!(
        served.store.held_bytes(),
        spec.size,
        "held, and charged once"
    );

    // An entry of the pack opened (a fill of another tree): its held group stays.
    served.filled(&spec);
    assert!(served.store.entry(&spec.pack).expect("open").group_held(0));
    let report = served.evict_to_zero(&format!("{name}-open"));
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));
    // Let go of: the held entry stays open with its cells, and a removal of closed entries
    // removes one no tree names.
    served.store.drop_unused();
    closed(&served, &other_spec(2 << 20));
    assert_eq!(removed_once_rebuilt(&served).await, 1);
    let kept = served.store.open(&spec).expect("the held pack's entry");
    assert!(
        kept.counts().present > 0,
        "the held entry is kept, with its cells"
    );
    drop(kept);
    served.store.drop_unused();

    next.mount(source("js.1", 0)).await.expect("mounted");
    assert!(served.trees.at(&path).is_some(), "the session is open");
    assert_eq!(served.store.held_bytes(), spec.size, "charged once still");

    next.release(source("js.1", 0)).expect("released");
    assert_eq!(
        served.store.held_bytes(),
        spec.size,
        "js.2 holds the session"
    );
    next.release(source("js.2", 0)).expect("released");
    until("the holds end with the last source", || {
        served.store.held_bytes() == 0
    })
    .await;
    served.store.drop_unused();
    assert_eq!(removed_once_rebuilt(&served).await, 1);
}

/// Lets go of the entries nothing uses and removes closed entries until a removal removes one,
/// giving up the thread between two: how many that removal removed. A removal waits for the holds
/// to be rebuilt, so this returns once the passes of `resume` under way have ended. The entries are
/// let go of at each turn, for a session's last use of an entry may end after its holds have: the
/// task that watches a tree served through the mount protocol holds the tree until the runtime
/// drops it, which the end of the session asks (an abort) but does not wait for.
async fn removed_once_rebuilt(served: &Served) -> usize {
    let mut removed = 0;
    until(
        "a closed entry is removed once the holds are rebuilt",
        || {
            served.store.drop_unused();
            removed = served.store.remove_closed(u64::MAX).entries;
            removed > 0
        },
    )
    .await;
    removed
}

/// Asserts that no closed entry is removed until the first pass of `resume` has ended, not even
/// one no placement names: what the pass will hold is not known before it ends. Once it has ended
/// the entry no tree names is removed, and the placed tree's is kept and held by name. Catches
/// holds said known when the tree store has read its placements, before `resume` has held their
/// groups, so that a removal of closed entries at the evictor's take of its lock, in its sweep or
/// for a writer's room runs between the two.
#[tokio::test(flavor = "current_thread")]
async fn no_closed_entry_is_removed_before_the_first_pass_of_resume_ends() {
    let name = "prov-restart-gate";
    let (rig, served) = before_the_restart(name).await;
    let spec = pack_spec(&rig);
    closed(&served, &spec);
    closed(&served, &other_spec(2 << 20));
    let next = restarted(&rig);
    // Taken before the provider's spawned pass runs: this runtime has one thread, and nothing
    // since the provider was made has given it up.
    let held_back = next.shared.resuming.lock().await;
    assert_eq!(
        served.store.remove_closed(u64::MAX).entries,
        0,
        "a closed entry was removed before the holds were rebuilt"
    );
    drop(held_back);
    assert_eq!(removed_once_rebuilt(&served).await, 1);
    assert!(
        served.store.closed_bytes() >= spec.size,
        "the placed tree's entry is kept"
    );
    assert_eq!(served.store.held_bytes(), spec.size, "held by name");
}

/// Asserts that a take of the cache's write role (the successor of a hand-over) removes no closed
/// entry from its take until the pass of `resume` it starts has ended, though the pass of the
/// provider's start had ended before: the take may find placements the process taken over from
/// made since. Once it has ended the tree placed since is held and the entry no tree names is
/// removed. Catches a take that lets the removals run while its pass of `resume` still reads the
/// sidecars of the trees it found.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_take_of_the_write_role_removes_no_closed_entry_until_its_pass_of_resume_ends() {
    let name = "prov-restart-take";
    let rig = Rig::new(name).await;
    let cache = &rig.bench.rig;
    let holder = cache.locked();
    let successor = cache.locked();
    let served = Served::new(&format!("{name}-served"), 1 << 30, 1 << 40);
    assert!(successor.serve_trees(served.trees.clone()));
    let next = Provider::with(
        Bench::reopen(successor.clone()),
        successor.clone(),
        settings(),
    );
    // A first closed entry, removed once the pass of the provider's start has ended.
    closed(&served, &other_spec(1 << 20));
    assert_eq!(removed_once_rebuilt(&served).await, 1);
    rig.mounted("js.1", 0).await;
    closed(&served, &other_spec(2 << 20));

    // Held while the take's pass is begun: the pass waits for it, and the removals with it.
    let held_back = next.shared.resuming.lock().await;
    let (lock, fd) = holder.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &lock).unwrap();
    holder.hand_writes();
    assert_eq!(successor.take_handed(received).unwrap(), Tick::Took);
    assert_eq!(
        served.store.remove_closed(u64::MAX).entries,
        0,
        "a closed entry was removed before the take's holds were rebuilt"
    );
    drop(held_back);
    assert_eq!(removed_once_rebuilt(&served).await, 1);
    assert!(served.trees.holds(&Rig::place_of("js.1", 0)));
    assert!(
        served.store.held_bytes() > 0,
        "the tree placed since is held"
    );
}
