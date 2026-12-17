//! The closed entries of `packs-v2/` whose packs a live placement of the node's tree store names
//! (its own tree's files, or those of a tree it holds by digest): a removal of closed entries keeps
//! them, at the start of a restarted node before its tree store has read its placements, and at a
//! pass after it has. The entries no live placement names are removed as before: those of no
//! placement, of a placement released, and of one whose lease has ended. The instance an update
//! took over from removes and evicts nothing from the hand-over's `ready` until it exits, whatever
//! its placements name. An entry the earlier store of a restart still has
//! open when the restarted node takes the evictor lock is neither counted nor removed. The
//! evictor's and the committer's clock is injected and moved by hand; the passes are run by the
//! tests, and a restart starts once the earlier stack's data files are unlocked, as after a
//! process's exit.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::fake::FakeUpstream;
use tierstore_fetch_api::ids::CellRun;
use tierstore_journal::FileKind;
use tierstore_testkit::dir::TestDir;

use super::super::testing::{Rig, wait_until};
use super::super::trees::testing::{Bench, built, fs_at};
use super::super::trees::{CreateRequest, PlacementId, TreeStore};
use super::pass::Step;
use super::stack::{self, Stack, StackParts};
use super::stack_tests::{holding, parts};
use super::testing::{MIB, generation, pack_id};
use crate::{NewEntry, NewKind};

/// The pack the placed tree's files are members of.
pub(super) const PACK: &str = "cas/pack/one";

/// A pack no placement names.
pub(super) const OTHER: &str = "cas/other";

/// The parts of the read path of a cache node at `root`, whose target is `budget`: as the node's
/// start gives them, so that its store removes no closed entry until the tree store, opened after
/// the read path, has read its placements.
pub(super) fn node_parts(
    root: &Path,
    budget: u64,
    legacy: &Path,
    upstream: &std::sync::Arc<FakeUpstream>,
) -> StackParts {
    let mut parts = parts(root, budget, legacy, upstream);
    parts.keep_until_named = true;
    parts
}

/// Opens the pack `key` of `cells` cells in the store of `stack` and publishes every cell, as a
/// fill does: the path of its data file. Nothing holds the entry once this returns.
pub(super) fn written(stack: &Stack, key: &str, cells: u32) -> PathBuf {
    let spec = EntrySpec {
        pack: pack_id(key, generation(1)),
        size: u64::from(cells) * MIB,
    };
    stack.store().open(&spec).unwrap();
    let entry = stack.store().entry(&spec.pack).unwrap();
    for cell in entry.claim(CellRun {
        first: 0,
        count: cells,
    }) {
        entry.publish(cell, &vec![7; MIB as usize]).unwrap();
    }
    entry.path(FileKind::Data)
}

/// The data, journal and snapshot files of the entry whose data file is `data`.
fn files(data: &Path) -> [PathBuf; 3] {
    ["pack", "jnl", "meta"].map(|suffix| data.with_extension(suffix))
}

/// Whether the data, journal and snapshot of the entry whose data file is `data` are all there.
pub(super) fn whole(data: &Path) -> bool {
    files(data).iter().all(|file| file.exists())
}

/// Whether no open file holds the lock of the data file `data`: the store that had its entry open
/// is gone.
fn unlocked(data: &Path) -> bool {
    std::fs::File::open(data).is_ok_and(|file| file.try_lock().is_ok())
}

/// Whether none of the data, journal and snapshot of the entry whose data file is `data` is there.
pub(super) fn removed(data: &Path) -> bool {
    files(data).iter().all(|file| !file.exists())
}

/// A cache named `name` with [`PACK`] in its upstream, and the placement of the small tree of the
/// tree-store bench, whose files are members of it, at `jobs/1` with a lease of `ttl` (none:
/// `trees.ttl`): the placement record of a node, on disk. The tree store that made it is dropped.
pub(super) async fn placed(name: &str, ttl: Option<Duration>) -> (Rig, PlacementId) {
    let bench = Bench::new(name).await;
    assert_eq!(bench.pack.key, PACK);
    let mut request = bench.request(vec![fs_at("jobs/1")]);
    request.ttl = ttl;
    let placement = bench.store.create(request).unwrap().placement;
    let Bench { rig, .. } = bench;
    (rig, placement)
}

/// The tree store of the node of `rig` opened over its cache, as the node's start opens it once
/// the read path `stack` is attached: it reads the placement record.
pub(super) fn trees_of(rig: &Rig, stack: &Stack) -> TreeStore {
    assert!(rig.cache.serve_trees(stack.served()));
    Bench::reopen(rig.cache.clone())
}

/// Asserts that after a restart a running job's packs are kept: the process before wrote the
/// entries of [`PACK`], which a placement on disk names, and of [`OTHER`], which none names, and
/// stopped, leaving both closed on the volume, 4 MiB against a target of 1 MiB. The restarted
/// node's start, which takes the evictor lock before its tree store has read the placements,
/// removes neither; its first pass after the tree store is open removes the entry of [`OTHER`]
/// (data, journal and snapshot) and keeps that of [`PACK`] whole. Catches a removal of the closed
/// entries that does not look at the placements, which deleted the entries of a placed tree
/// whole at the start, so that the job's next read was a fetch from the cold store again. The
/// restarted node starts once the earlier store's data files are unlocked, as after a process's
/// exit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_the_closed_entries_of_a_placed_tree_are_kept_and_the_others_removed() {
    let dir = TestDir::under(std::env::temp_dir(), "tsnamed-restart");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let before = stack::start(parts(&root, 64 * MIB, &legacy, &upstream)).unwrap();
    before.first_take().await;
    let named = written(&before, PACK, 2);
    let other = written(&before, OTHER, 2);
    // A restart starts once the earlier process is gone, whose exit unlocks its entries' data
    // files. In one process the earlier store outlives its stack until the runtime drops the
    // fetch engine's aborted loops, which hold it: the restart waits until both are unlocked.
    drop(before);
    wait_until("the earlier store's data files are unlocked", || {
        unlocked(&named) && unlocked(&other)
    })
    .await;
    let (rig, _placement) = placed("tsnamed-restart-cache", None).await;
    let after = stack::start(node_parts(&root, MIB, &legacy, &upstream)).unwrap();
    after.first_take().await;
    assert!(
        whole(&named) && whole(&other),
        "the start removes no closed entry before the placements are read"
    );
    let _trees = trees_of(&rig, &after);
    assert!(after.pass().is_some());
    assert!(whole(&named), "the entry of a placed tree's pack is kept");
    assert!(removed(&other), "the entry no placement names is removed");
    assert!(
        after.store().closed_bytes() > 0,
        "the entry kept is still counted closed"
    );
}

/// Asserts that a restarted node whose evictor takes the lock while the earlier store still has
/// its entries open (their data files locked) neither counts nor removes them: its pass keeps
/// both whole, the entry of [`OTHER`], which no placement names, too, and counts no closed byte.
/// The boundary of the restart above: the entries counted when the lock is taken are those no
/// process has open. Catches a count or a removal that takes an entry another process still has
/// open, whose files would be removed under it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_a_restart_the_entries_the_earlier_store_still_has_open_are_kept() {
    let dir = TestDir::under(std::env::temp_dir(), "tsnamed-open");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let before = stack::start(parts(&root, 64 * MIB, &legacy, &upstream)).unwrap();
    before.first_take().await;
    let named = written(&before, PACK, 2);
    let other = written(&before, OTHER, 2);
    // Held until the end: the earlier store's entries stay open, their data files locked.
    let earlier = before.store().clone();
    drop(before);
    let (rig, _placement) = placed("tsnamed-open-cache", None).await;
    let after = stack::start(node_parts(&root, MIB, &legacy, &upstream)).unwrap();
    after.first_take().await;
    let _trees = trees_of(&rig, &after);
    assert!(after.pass().is_some(), "the restarted node is the evictor");
    assert!(whole(&named), "the entry of a placed tree's pack is kept");
    assert!(
        whole(&other),
        "the entry the earlier store has open is kept"
    );
    assert_eq!(after.store().closed_bytes(), 0, "neither entry is counted");
    drop(earlier);
}

/// Asserts that the instance an update took over from removes and evicts nothing from `ready`
/// until it exits (`docs/design/resource-budgets.md`, 5a.6): it cannot see the holds the successor
/// rebuilt, so the entries the hand-over let go of (4 MiB closed, past a budget of 1 MiB) stay
/// whole, the entry of [`OTHER`], which no placement of its own names, too, and so does an entry a
/// read still has open (2 MiB more), whose cells no hold covers. Its pass, its sweep past the high mark, the
/// room a writer asks for and the room a fill asks of the entries no process has open let go of
/// nothing: the evictor's shedder records no step. Catches a predecessor whose passes after the
/// hand-over removed, with no grace, the entries of every tree whose mount the hand-over ended,
/// before the successor opened them again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_ready_the_instance_taken_over_from_removes_and_evicts_nothing() {
    let dir = TestDir::under(std::env::temp_dir(), "tsnamed-hand");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let (rig, _placement) = placed("tsnamed-hand-cache", None).await;
    let first = stack::start(node_parts(&root, MIB, &legacy, &upstream)).unwrap();
    first.first_take().await;
    let _trees = trees_of(&rig, &first);
    let named = written(&first, PACK, 2);
    let other = written(&first, OTHER, 2);
    let read = written(&first, "cas/read", 2);
    // A read of the S3 front that drains holds the entry open past the hand-over's let-go.
    let reading = first
        .store()
        .entry(&pack_id("cas/read", generation(1)))
        .unwrap();
    first.served().hand_over();
    wait_until("the hand-over's let-go is done", || {
        !first.served().letting_go()
    })
    .await;
    assert_eq!(first.store().packs().len(), 1, "the read's entry is open");
    let _ = first.take_steps();
    assert!(first.pass().is_some(), "still the holder of the lock");
    (first.room())(u64::MAX);
    (first.leftovers())(u64::MAX);
    let steps = first.take_steps();
    assert!(
        !steps.contains(&Step::RemoveClosed) && !steps.contains(&Step::Evict),
        "the shedder let go after ready: {steps:?}"
    );
    assert!(whole(&named), "the entry of a placed tree's pack is kept");
    assert!(whole(&other), "the entry no placement names is kept too");
    assert!(whole(&read), "the entry a read has open is not evicted");
    assert_eq!(reading.counts().present, 2, "nor punched");
}

/// Asserts that a tree held by digest keeps its packs while the tree holding it is placed: the
/// child tree's own placement is released, the parent's placement stays, and a pass keeps the
/// entry of the child's pack. Catches a set of named packs that reads only the placed tree's own
/// files, not those of the trees below it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packs_of_a_tree_held_by_digest_are_kept_while_its_holder_is_placed() {
    let dir = TestDir::under(std::env::temp_dir(), "tsnamed-child");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let (rig, child) = placed("tsnamed-child-cache", None).await;
    let first = stack::start(node_parts(&root, MIB, &legacy, &upstream)).unwrap();
    first.first_take().await;
    let trees = trees_of(&rig, &first);
    let tree = trees.placement(&child).unwrap().tree;
    trees
        .create(CreateRequest {
            built: built(vec![NewEntry {
                path: "toolchain".to_owned(),
                kind: NewKind::Tree { digest: tree },
            }]),
            at: vec![fs_at("jobs/2")],
            ttl: None,
            ready: false,
        })
        .unwrap();
    trees.release(&child).unwrap();
    let named = written(&first, PACK, 2);
    let other = written(&first, OTHER, 2);
    assert_eq!(first.store().let_go_unused().unwrap(), 2);
    assert!(first.pass().is_some());
    assert!(whole(&named), "the entry of the held tree's pack is kept");
    assert!(removed(&other), "the entry no placement names is removed");
}

/// Asserts that a placement that is released, or whose lease has ended, names no pack any more:
/// a pass removes the closed entry of its pack as any other. The boundary of the rule: a pack is
/// kept for as long as a live placement names it, not after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packs_of_a_released_or_ended_placement_are_removed() {
    for ended in [false, true] {
        let dir = TestDir::under(std::env::temp_dir(), "tsnamed-ended");
        let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
        let upstream = holding(&[]);
        let ttl = Duration::from_secs(60);
        let (rig, placement) = placed("tsnamed-ended-cache", Some(ttl)).await;
        let first = stack::start(node_parts(&root, MIB, &legacy, &upstream)).unwrap();
        first.first_take().await;
        let trees = trees_of(&rig, &first);
        if ended {
            rig.clock.advance(2 * 60_000);
        } else {
            trees.release(&placement).unwrap();
        }
        let named = written(&first, PACK, 2);
        assert_eq!(first.store().let_go_unused().unwrap(), 1);
        assert!(first.pass().is_some());
        assert!(
            removed(&named),
            "ended {ended}: removed once no live placement names it"
        );
    }
}

/// Asserts that once the tree store is dropped (the process stops), a removal keeps every closed
/// entry again rather than none: what the placements named can no longer be told, so nothing is
/// removed for want of a name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn once_the_tree_store_is_dropped_every_closed_entry_is_kept() {
    let dir = TestDir::under(std::env::temp_dir(), "tsnamed-dropped");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let (rig, _placement) = placed("tsnamed-dropped-cache", None).await;
    let first = stack::start(node_parts(&root, MIB, &legacy, &upstream)).unwrap();
    first.first_take().await;
    drop(trees_of(&rig, &first));
    let named = written(&first, PACK, 2);
    let other = written(&first, OTHER, 2);
    assert_eq!(first.store().let_go_unused().unwrap(), 2);
    assert!(first.pass().is_some());
    assert!(whole(&named) && whole(&other), "both are kept");
}
