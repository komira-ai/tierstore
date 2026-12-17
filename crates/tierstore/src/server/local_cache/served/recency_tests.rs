//! The recency of the trees served through the mount protocol (Linux, the FUSE front; section 7):
//! a served read of a session's tree stamps the touch epoch of its group and the last use of its
//! entry on the trees' clock, and the evictor's two orders follow those stamps: the group read
//! longest ago is punched first, and the unheld entry read longest ago is removed first.
//!
//! Each test reads the cold item first and the one the evictor would take on a tie of stamps (the
//! first by pack and group) last, so an eviction by pack order and not by recency fails it.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use std::sync::Arc;

use tierstore_entry::inproc::InProcEntry;
use tierstore_evict::{EvictConfig, Evictor, EvictorLock, Pause};
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry as _, EntryStore as _};
use tierstore_fetch_api::ids::{CellRun, HolderId, PackId};
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_list::TreeListL2;
use tierstore_testkit::dir::TestDir;
use tierstore_tree::{ReadStep, Tree};

use super::testing::{Served, read};
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::testing::until;
use crate::server::provider::testing::{list_of, sidecar_of};
use crate::{BlobSource, ListEntry, ListKind, Mode, TreeDigest};

const MIB: usize = 1 << 20;

/// The pack of the tree of [`list_of`]: `bin/tool` is its first 16 MiB, group 0 whole;
/// `bin/other` (cell 16) and `lib/deep/data` (cell 17) are in group 1.
fn two_groups() -> Pack {
    Pack::new("cas/pack/one", &[16 * MIB, MIB, 1000])
}

/// The L2 list of the tree of [`list_of`] of `pack`, with `extra/q` (10 zero bytes) in a pack of
/// its own if `extra`, and the tree's digest.
fn list(pack: &Pack, extra: bool) -> (TreeDigest, Arc<TreeListL2<Vec<u8>>>) {
    let mut tree = list_of(pack);
    if extra {
        tree.entries.push(ListEntry {
            path: "extra/q".to_owned(),
            kind: ListKind::File {
                mode: Mode::new(0o644).expect("a mode"),
                size: 10,
                source: Some(BlobSource {
                    key: Arc::from("cas/pack/two"),
                    offset: 0,
                }),
                sha256: Some(TreeDigest::of(&[0u8; 10])),
            },
        });
    }
    let v2 = tree.encode_v2().expect("a list to encode");
    let list = TreeListL2::open(sidecar_of(pack, &v2)).expect("a list");
    (TreeDigest::of(&v2), Arc::new(list))
}

/// The id of pack `n` of `list`.
fn pack_id(list: &TreeListL2<Vec<u8>>, n: u32) -> PackId {
    PackId {
        key: list.pack_record(n).expect("a pack").key,
        root: list.pack_root(n).expect("a root"),
    }
}

/// The entry of `pack` in the trees' store.
fn entry(served: &Served, pack: &PackId) -> Arc<InProcEntry> {
    served.store.entry(pack).expect("the pack's entry")
}

/// Publishes every cell of `pack` with `bytes`, the pack's bytes.
fn publish(served: &Served, pack: &PackId, bytes: &[u8]) {
    let entry = entry(served, pack);
    for (n, chunk) in bytes.chunks(MIB).enumerate() {
        let first = u32::try_from(n).expect("a cell");
        for cell in entry.claim(CellRun { first, count: 1 }) {
            entry.publish(cell, chunk).expect("published");
        }
    }
}

/// The session's tree of the source `jobs` of `served`, opened.
async fn mounted(
    served: &Served,
    digest: TreeDigest,
    list: &Arc<TreeListL2<Vec<u8>>>,
) -> Arc<Tree> {
    served.trees.known(digest, "jobs", list.clone());
    let session = served.trees.open(&digest).await.expect("a session");
    Arc::clone(session.tree().expect("a tree through the mount protocol"))
}

/// Whether `path` of `tree` is served.
fn serves(tree: &Tree, path: &str) -> bool {
    matches!(read(tree, path), ReadStep::Served(_))
}

/// A pause the evictor never needs: no read is in flight while it runs.
struct NoReaders;

impl Pause for NoReaders {
    fn pause(&self, attempt: u32) {
        panic!("the evictor waited for readers (attempt {attempt}) with none in flight");
    }
}

/// The evictor of the trees' store, with no grace window, its lock in `dir`.
fn evictor(served: &Served, dir: &TestDir) -> Evictor {
    Evictor::new(
        served.store.clone(),
        EvictorLock::acquire(dir.path()).expect("the evictor lock"),
        Arc::new(served.clock.clone()),
        Arc::new(NoReaders),
        EvictConfig {
            grace_ms: 0,
            ..EvictConfig::new(1 << 30)
        },
        served.cache.clone(),
    )
}

/// Asserts that a served read of a mounted tree stamps the epoch of the group it read and the last
/// use of its pack's entry, each on the trees' clock: group 1 read at 5 s and group 0 at 9 s have
/// epochs 5 and 9, and the entry's last use is 9000 ms.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_of_a_mounted_tree_stamps_its_group_and_its_entry_on_the_clock() {
    let served = Served::new("served-recency-stamp", 1 << 30, 1 << 40);
    let pack = two_groups();
    let (digest, list) = list(&pack, false);
    let tree = mounted(&served, digest, &list).await;
    let id = pack_id(&list, 0);
    publish(&served, &id, pack.bytes());
    served.clock.advance(5_000);
    assert!(serves(&tree, "bin/other"));
    served.clock.advance(4_000);
    assert!(serves(&tree, "bin/tool"));
    let entry = entry(&served, &id);
    assert_eq!(
        (entry.touch_epoch(0), entry.touch_epoch(1)),
        (Some(9), Some(5))
    );
    assert_eq!(entry.last_use(), 9_000);
}

/// Asserts that with group 1 of a held pack read at 5 s and group 0 at 9 s, an eviction that
/// needs one byte punches group 1 (its two cells) and leaves group 0 present: the group read
/// longest ago goes first, not the first group by number. While the mount holds the groups, the
/// eviction punches neither; its holds end, and a hold of the entry alone keeps the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_evictor_punches_the_group_read_longest_ago_first() {
    let served = Served::new("served-recency-punch", 1 << 30, 1 << 40);
    let pack = two_groups();
    let (digest, list) = list(&pack, false);
    let tree = mounted(&served, digest, &list).await;
    let id = pack_id(&list, 0);
    publish(&served, &id, pack.bytes());
    served.clock.advance(5_000);
    assert!(serves(&tree, "bin/other"));
    served.clock.advance(4_000);
    assert!(serves(&tree, "bin/tool"));
    let dir = TestDir::under(std::env::temp_dir(), "served-recency-punch-lock");
    let evictor = evictor(&served, &dir);
    let held = evictor
        .evict(18 * MIB as u64 - 1)
        .expect("past the grace window");
    assert_eq!((held.entries_removed, held.cells_punched), (0, 0));
    entry(&served, &id).hold(HolderId(1));
    assert_eq!(served.store.drop_holder(HolderId(super::FIRST_HOLDER)), 1);
    let report = evictor
        .evict(18 * MIB as u64 - 1)
        .expect("past the grace window");
    assert_eq!((report.entries_removed, report.cells_punched), (0, 2));
    let entry = entry(&served, &id);
    let state = |cell| entry.state().load(cell).and_then(|byte| byte.state());
    assert_eq!(
        (state(16), state(17)),
        (Some(CellState::Absent), Some(CellState::Absent))
    );
    assert!((0..16).all(|cell| state(cell) == Some(CellState::Present)));
}

/// Asserts that of two unheld entries, the one whose pack was read at 2 s is removed whole before
/// the one read at 6 s, whichever comes first by pack: the read that came later is what keeps an
/// entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_evictor_removes_the_unheld_entry_read_longest_ago_first() {
    let served = Served::new("served-recency-remove", 1 << 30, 1 << 40);
    let pack = Pack::new("cas/pack/one", &[1000, 2000, 3000]);
    let (digest, list) = list(&pack, true);
    let tree = mounted(&served, digest, &list).await;
    let (one, two) = (pack_id(&list, 0), pack_id(&list, 1));
    let (one_path, two_path) = if one.key.0 == pack.key {
        ("bin/tool", "extra/q")
    } else {
        ("extra/q", "bin/tool")
    };
    let bytes = |id: &PackId| {
        if id.key.0 == pack.key {
            pack.bytes().to_vec()
        } else {
            vec![0u8; MIB]
        }
    };
    publish(&served, &one, &bytes(&one));
    publish(&served, &two, &bytes(&two));
    // The entry first by pack is read last: an order by pack alone removes it.
    let (cold, warm, cold_path, warm_path) = if one < two {
        (two, one, two_path, one_path)
    } else {
        (one, two, one_path, two_path)
    };
    served.clock.advance(2_000);
    assert!(serves(&tree, cold_path));
    served.clock.advance(4_000);
    assert!(serves(&tree, warm_path));
    assert!(served.trees.release("jobs"));
    drop(tree);
    served.trees.holders_ended().await;
    until("the session's holds are dropped", || {
        [&cold, &warm]
            .iter()
            .all(|id| served.store.entry(id).is_some_and(|e| e.holders() == 0))
    })
    .await;
    let dir = TestDir::under(std::env::temp_dir(), "served-recency-remove-lock");
    let report = evictor(&served, &dir)
        .evict(2 * MIB as u64 - 1)
        .expect("past the grace window");
    assert_eq!((report.entries_removed, report.cells_punched), (1, 0));
    assert!(served.store.entry(&cold).is_none(), "the entry read at 2 s");
    assert!(served.store.entry(&warm).is_some(), "the entry read at 6 s");
}
