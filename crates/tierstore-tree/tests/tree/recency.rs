//! The recency a served read leaves on its pack's entry (section 7): the touch epoch of every
//! 16-cell group the read covers and the entry's last use, on the injected clock, written by the
//! entry store that serves the pack (the mount maps the state page read-only).
//!
//! Proves, against the real mount server over a real entry store (the rig):
//! - a group read later has a later epoch than one read earlier, and the entry's last use is the
//!   time of its latest read;
//! - a read over two groups stamps both, and only the one not stamped this second when the other
//!   was;
//! - a second read of a group in the same second of the clock stamps nothing (the cost of recency
//!   is at most one stamp per group per second, `TreeStats::stamped`), and one in the next second
//!   stamps it again;
//! - a read that parks, or whose bytes are discarded by the recheck, stamps nothing;
//! - a tree given no recency, or one whose store has no entry of the pack, stamps nothing.
//!
//! Catches: a read on the mount path that leaves every epoch at 0, so that the evictor's coldest
//! groups are the first ones by number, not the ones read longest ago; a stamp on every read; a
//! stamp of a read that was not served.

use std::sync::Arc;

use crate::support::{Events, MIB, Tree, VecStage, find, pack_bytes, parked, served};

use tierstore_fetch_api::entry::{Entry as _, EvictStep};
use tierstore_fetch_api::fake::MemEntryStore;
use tierstore_fetch_api::ids::CellRun;
use tierstore_tree::testing::Rig;
use tierstore_tree::{ImageOptions, Recency};

/// A tree of one pack of 17 MiB and 100 bytes, two 16-cell groups: `g0` is 1000 bytes of group 0
/// (cell 0), `g1` 1000 bytes of group 1 (cell 16), `both` 100 bytes across the two (cells 15 and
/// 16).
fn two_groups() -> Tree {
    Tree::default()
        .pack("out/a/0", pack_bytes(1, (17 * MIB + 100) as usize))
        .file("g0", "out/a/0", 0, 1000)
        .file("g1", "out/a/0", 16 * MIB, 1000)
        .file("both", "out/a/0", 16 * MIB - 50, 100)
}

/// Reads 100 bytes of `path` of `tree` and asserts it is served.
fn read(tree: &tierstore_tree::Tree, path: &str) {
    let events = Events::default();
    let bytes = served(tree.read(find(tree.image(), path), 0, 100, VecStage::new(&events)));
    assert_eq!(bytes.len(), 100, "{path}");
}

fn rig_of(name: &str) -> Rig {
    let tree = two_groups();
    Rig::new(
        env!("CARGO_TARGET_TMPDIR").as_ref(),
        name,
        tree.lists().1,
        tree.pack_list(),
    )
}

#[test]
fn a_served_read_stamps_the_epoch_of_its_group_and_the_last_use_of_its_entry() {
    let rig = rig_of("recency-stamp");
    let tree = rig.tree(ImageOptions::default());
    rig.publish_all();
    let events = Events::default();
    rig.clock().advance(5_000);
    let g1 = find(tree.image(), "g1");
    assert_eq!(
        served(tree.read(g1, 0, 100, VecStage::new(&events))).len(),
        100
    );
    rig.clock().advance(4_000);
    let g0 = find(tree.image(), "g0");
    assert_eq!(
        served(tree.read(g0, 0, 100, VecStage::new(&events))).len(),
        100
    );
    let entry = rig.entry(0);
    assert_eq!(
        (entry.touch_epoch(0), entry.touch_epoch(1)),
        (Some(9), Some(5)),
        "group 0 read at 9 s, group 1 at 5 s"
    );
    assert_eq!(entry.last_use(), 9_000);
}

#[test]
fn a_read_across_two_groups_stamps_both() {
    let rig = rig_of("recency-both");
    let tree = rig.tree(ImageOptions::default());
    rig.publish_all();
    rig.clock().advance(3_000);
    read(&tree, "both");
    let entry = rig.entry(0);
    assert_eq!(
        (entry.touch_epoch(0), entry.touch_epoch(1)),
        (Some(3), Some(3))
    );
    assert_eq!(tree.stats().stamped, 2);
}

#[test]
fn a_second_read_of_a_group_in_the_same_second_stamps_nothing_more() {
    let rig = rig_of("recency-same-second");
    let tree = rig.tree(ImageOptions::default());
    rig.publish_all();
    let entry = rig.entry(0);
    rig.clock().advance(5_000);
    read(&tree, "g0");
    assert_eq!((tree.stats().stamped, entry.last_use()), (1, 5_000));
    rig.clock().advance(999);
    read(&tree, "g0");
    assert_eq!(
        (tree.stats().stamped, entry.last_use(), entry.touch_epoch(0)),
        (1, 5_000, Some(5)),
        "the page already shows second 5"
    );
    rig.clock().advance(1);
    read(&tree, "g0");
    assert_eq!(
        (tree.stats().stamped, entry.last_use(), entry.touch_epoch(0)),
        (2, 6_000, Some(6))
    );
    assert_eq!(tree.stats().served, 3);
}

#[test]
fn a_read_that_parks_or_is_discarded_stamps_nothing() {
    let rig = rig_of("recency-unserved");
    let tree = rig.tree(ImageOptions::default());
    rig.clock().advance(4_000);
    let g0 = find(tree.image(), "g0");
    let events = Events::default();
    parked(tree.read(g0, 0, 100, VecStage::new(&events)));
    rig.publish(0, CellRun { first: 0, count: 1 });
    let evict = || assert!(rig.evict_step(0, 0, EvictStep::Begin));
    parked(tree.read(g0, 0, 100, VecStage::during_fill(&events, &evict)));
    assert_eq!(events.all(), ["fill", "discard"]);
    let entry = rig.entry(0);
    assert_eq!((entry.touch_epoch(0), entry.last_use()), (Some(0), 0));
    assert_eq!(tree.stats().stamped, 0);
}

#[test]
fn a_tree_with_no_recency_stamps_nothing() {
    let rig = rig_of("recency-none");
    let tree = rig.bare_tree(ImageOptions::default());
    rig.publish_all();
    rig.clock().advance(7_000);
    read(&tree, "g0");
    let entry = rig.entry(0);
    assert_eq!((entry.touch_epoch(0), entry.last_use()), (Some(0), 0));
    assert_eq!(tree.stats().stamped, 0);
}

#[test]
fn a_pack_whose_entry_the_store_lacks_is_not_stamped() {
    let rig = rig_of("recency-no-entry");
    let tree = rig
        .bare_tree(ImageOptions::default())
        .with_recency(Recency {
            entries: Arc::new(MemEntryStore::new()),
            clock: Arc::new(rig.clock().clone()),
        });
    rig.publish_all();
    rig.clock().advance(7_000);
    read(&tree, "g0");
    let entry = rig.entry(0);
    assert_eq!((entry.touch_epoch(0), entry.last_use()), (Some(0), 0));
    assert_eq!(tree.stats().stamped, 0);
}

#[test]
fn a_read_across_two_groups_stamps_only_the_one_not_stamped_this_second() {
    let rig = rig_of("recency-one-of-two");
    let tree = rig.tree(ImageOptions::default());
    rig.publish_all();
    let entry = rig.entry(0);
    rig.clock().advance(3_000);
    read(&tree, "g0");
    rig.clock().advance(500);
    read(&tree, "both");
    assert_eq!(
        (entry.touch_epoch(0), entry.touch_epoch(1)),
        (Some(3), Some(3))
    );
    assert_eq!(
        (tree.stats().stamped, entry.last_use()),
        (2, 3_500),
        "group 1 alone stamped at 3.5 s"
    );
}
