//! The holds of a prepared tree (`docs/design/resource-budgets.md`, 5a.3, step H3): a tree's
//! session holds every group of cells its Prepare will ensure before the first ensure is asked, a
//! `Mount` of the source finds the same session and the same holds (no instant in which the
//! groups are held by nobody), and the holds end with the source. On both readers: the mount
//! protocol (the FUSE front of Linux) and the reads in this process (the NFS front of macOS).
//!
//! The tree reads the first 7 MiB of a pack of 32 MiB (two groups of 16 cells): a fifth of a pack
//! of at most 64 MiB, which the planner fetches whole (`PlanConfig::small_whole_cov_percent`), so
//! Prepare ensures the cells of group 1 too, which no range of the tree touches.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use std::collections::BTreeSet;
use std::sync::Arc;

use tierstore_evict::{EvictConfig, EvictReport, Evictor, EvictorLock, Pause, ReserveError};
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry as _, EntryStore as _};
use tierstore_fetch_api::ids::{CellRun, PackId};
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_limits::{Refusal, Resource, Why};
use tierstore_list::TreeListL2;
use tierstore_testkit::dir::TestDir;

use super::testing::Served;
use super::{ServeError, Session};
use crate::server::local_cache::pack_testing::Pack;
use crate::server::provider::testing::sidecar_of;
use crate::{BlobSource, ListEntry, ListKind, Mode, TreeDigest, TreeList};

const MIB: usize = 1 << 20;

/// The cells of the pack: two groups of 16.
const CELLS: u32 = 32;

/// The path of the tree's one source.
const SOURCE: &str = "mount-provider/agent/run/0";

/// The pack, the digest of the tree that reads its first blob (`bin/tool`, 7 MiB), and its L2
/// list.
fn tree() -> (Pack, TreeDigest, Arc<TreeListL2<Vec<u8>>>) {
    let pack = Pack::new("cas/pack/whole", &[7 * MIB, 25 * MIB]);
    let file = ListEntry {
        path: "bin/tool".to_owned(),
        kind: ListKind::File {
            mode: Mode::new(0o755).expect("a mode"),
            size: 7 * MIB as u64,
            source: Some(BlobSource {
                key: Arc::from(pack.key.as_str()),
                offset: 0,
            }),
            sha256: Some(TreeDigest::of(pack.content(0))),
        },
    };
    let v2 = TreeList {
        entries: vec![file],
    }
    .encode_v2()
    .expect("a list to encode");
    let list = TreeListL2::open(sidecar_of(&pack, &v2)).expect("a list");
    (pack, TreeDigest::of(&v2), Arc::new(list))
}

/// The id of the tree's one pack.
fn pack_id(list: &TreeListL2<Vec<u8>>) -> PackId {
    PackId {
        key: list.pack_record(0).expect("a pack").key,
        root: list.pack_root(0).expect("a root"),
    }
}

/// The session of the tree for its source, as the provider's Prepare and `Mount` open it.
async fn opened(served: &Served, digest: &TreeDigest) -> Arc<Session> {
    served
        .trees
        .open_for(digest, Some(SOURCE))
        .await
        .expect("a session")
}

/// The cells the engine was asked to ensure of `pack`.
fn ensured(served: &Served, pack: &PackId) -> BTreeSet<u32> {
    served
        .engine
        .ensures()
        .iter()
        .filter(|ensured| ensured.pack == *pack)
        .flat_map(|ensured| ensured.runs.iter())
        .flat_map(|run| run.first..run.first + run.count)
        .collect()
}

/// Publishes `cells` of `pack` with the pack's bytes, as the engine's fill would.
fn fill(served: &Served, id: &PackId, pack: &Pack, cells: &BTreeSet<u32>) {
    let entry = served.store.entry(id).expect("the pack's entry");
    for &cell in cells {
        let start = cell as usize * MIB;
        let bytes = &pack.bytes()[start..(start + MIB).min(pack.bytes().len())];
        for claimed in entry.claim(CellRun {
            first: cell,
            count: 1,
        }) {
            entry.publish(claimed, bytes).expect("published");
        }
    }
}

/// A pause the evictor never needs: no read is in flight while it runs.
struct NoReaders;

impl Pause for NoReaders {
    fn pause(&self, attempt: u32) {
        panic!("the evictor waited for readers (attempt {attempt}) with none in flight");
    }
}

/// An eviction of the trees' store to a target of 0 bytes, with no grace window, its lock in a
/// scratch directory named `name`.
fn evict_to_zero(served: &Served, name: &str) -> EvictReport {
    let dir = TestDir::under(std::env::temp_dir(), name);
    let evictor = Evictor::new(
        served.store.clone(),
        EvictorLock::acquire(dir.path()).expect("the evictor lock"),
        Arc::new(served.clock.clone()),
        Arc::new(NoReaders),
        EvictConfig {
            grace_ms: 0,
            ..EvictConfig::new(1 << 30)
        },
        served.cache.clone(),
    );
    evictor.evict(0).expect("past the grace window")
}

/// Whether each group of the pack's entry is held.
fn held_groups(served: &Served, id: &PackId) -> [bool; 2] {
    let entry = served.store.entry(id).expect("the pack's entry");
    [entry.group_held(0), entry.group_held(1)]
}

/// Prepare a tree, fill what it ensured, evict to a target of 0 before any read: every cell
/// Prepare ensured is still present, and nothing is punched or removed.
async fn prepared_cells_survive_an_evict_to_zero(served: Served, name: &str) {
    let (pack, digest, list) = tree();
    let id = pack_id(&list);
    served.trees.known(digest, SOURCE, list.clone());
    let session = opened(&served, &digest).await;
    assert!(served.trees.prepare(&digest, &session) > 0);
    let cells = ensured(&served, &id);
    // The planner fetches the pack whole: group 1, which the tree's range does not touch, too.
    assert_eq!(cells, (0..CELLS).collect());
    fill(&served, &id, &pack, &cells);

    let report = evict_to_zero(&served, name);
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));
    let entry = served.store.entry(&id).expect("the pack's entry");
    let state = |cell| entry.state().load(cell).and_then(|byte| byte.state());
    let gone: Vec<u32> = cells
        .iter()
        .copied()
        .filter(|&cell| state(cell) != Some(CellState::Present))
        .collect();
    assert_eq!(gone, Vec::<u32>::new(), "cells Prepare ensured were let go");
}

/// Asserts, through the mount protocol, that every cell Prepare ensured is present after an
/// eviction to a target of 0 that runs before the first read. Catches holds taken of the ranges'
/// groups alone while Prepare ensures the pack whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prepared_trees_cells_survive_an_evict_to_zero_before_its_first_read_mounted() {
    let served = Served::new("served-prepare-held-mount", 1 << 30, 1 << 40);
    prepared_cells_survive_an_evict_to_zero(served, "served-prepare-held-mount-lock").await;
}

/// Asserts, for a tree read in this process, that every cell Prepare ensured is present after an
/// eviction to a target of 0 that runs before the first read. Catches a session that holds its
/// packs' entries but none of their groups.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prepared_trees_cells_survive_an_evict_to_zero_before_its_first_read_in_process() {
    let served = Served::in_process("served-prepare-held-inproc", 1 << 30, 1 << 40);
    prepared_cells_survive_an_evict_to_zero(served, "served-prepare-held-inproc-lock").await;
}

/// The session Prepare opens holds every group before the first ensure; the source's `Mount`
/// finds that session, with the same holds and the same bytes held; the release of the source
/// ends them, and the pack's entry can then be removed.
async fn the_holds_pass_from_prepare_to_mount_with_no_gap(served: Served) {
    let (_, digest, list) = tree();
    let id = pack_id(&list);
    served.trees.known(digest, SOURCE, list.clone());
    let prepared = opened(&served, &digest).await;
    // Held before Prepare asks for anything: the cells arrive held.
    assert!(served.engine.ensures().is_empty());
    assert_eq!(held_groups(&served, &id), [true, true]);
    let held = served.store.held_bytes();
    assert_eq!(held, u64::from(CELLS) * MIB as u64);
    assert!(served.trees.prepare(&digest, &prepared) > 0);

    let mounted = opened(&served, &digest).await;
    assert!(
        Arc::ptr_eq(&prepared, &mounted),
        "the Mount found another session"
    );
    assert_eq!(held_groups(&served, &id), [true, true]);
    assert_eq!(served.store.held_bytes(), held);

    assert!(served.trees.release(SOURCE));
    drop((prepared, mounted));
    assert_eq!(held_groups(&served, &id), [false, false]);
    assert_eq!(served.store.held_bytes(), 0);
}

/// Asserts, through the mount protocol, that the groups Prepare ensures are held before its
/// first ensure and stay held, by the one session, through the source's `Mount`, until the
/// source is released. Catches an unheld instant between Prepare and `Mount`, and a hold that
/// outlives its source.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_holds_pass_from_prepare_to_mount_with_no_unheld_instant_mounted() {
    let served = Served::new("served-prepare-mount-holds", 1 << 30, 1 << 40);
    the_holds_pass_from_prepare_to_mount_with_no_gap(served).await;
}

/// Asserts the same of a tree read in this process. Catches a session of this process that
/// holds no group.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_holds_pass_from_prepare_to_mount_with_no_unheld_instant_in_process() {
    let served = Served::in_process("served-prepare-mount-holds-inproc", 1 << 30, 1 << 40);
    the_holds_pass_from_prepare_to_mount_with_no_gap(served).await;
}

/// A tree whose holds need more than the held limit (0.8 of a 10 MiB budget) is refused at once
/// with the numbers of `cache_disk`, and nothing of it is held.
async fn a_tree_over_the_held_limit_is_refused(served: Served) {
    let (_, digest, list) = tree();
    served.trees.known(digest, SOURCE, list.clone());
    let refused = served.trees.open_for(&digest, Some(SOURCE)).await;
    let Err(ServeError::Refused(ReserveError::Budget(refusal))) = refused else {
        panic!("the tree was not refused for the bytes of its holds");
    };
    let limit = 10 * MIB as u64 * 800 / 1000;
    let needed = u64::from(CELLS) * MIB as u64;
    let expected = Refusal {
        resource: Resource::CacheDisk,
        budget: limit,
        held: 0,
        needed,
        in_use: 0,
        why: Why::Full,
    };
    assert_eq!(refusal, expected);
    assert_eq!(
        refusal.to_string(),
        format!(
            "cache_disk: budget {limit}, held 0 (0 in use), needed {needed}: every item that \
             holds it is in use"
        )
    );
    assert_eq!(served.store.held_bytes(), 0);
    assert!(served.store.entry(&pack_id(&list)).is_none());
}

/// Asserts, through the mount protocol, the refusal of a tree over the held limit with the
/// numbers of `cache_disk`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_over_the_held_limit_is_refused_with_the_cache_disk_numbers_mounted() {
    let served = Served::new("served-prepare-held-limit", 10 * MIB as u64, 1 << 40);
    a_tree_over_the_held_limit_is_refused(served).await;
}

/// Asserts the same of a tree read in this process. Catches a tree of this process charged on
/// another account than the holds, which no limit of the holds bounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_over_the_held_limit_is_refused_with_the_cache_disk_numbers_in_process() {
    let served = Served::in_process("served-prepare-held-limit-inproc", 10 * MIB as u64, 1 << 40);
    a_tree_over_the_held_limit_is_refused(served).await;
}
