//! The recency a served read leaves on its pack's entry (section 7): the touch epoch of every
//! 16-cell group the read covers and the entry's last use, on the injected clock, written by the
//! entry store that serves the pack (the mount maps the state page read-only).
//!
//! Proves, against the real mount server over a real entry store (the rig): a group read later has
//! a later epoch than one read earlier, and the entry's last use is the time of its latest read.
//!
//! Catches: a read on the mount path that leaves every epoch at 0, so that the evictor's coldest
//! groups are the first ones by number, not the ones read longest ago.

use crate::support::{Events, MIB, Tree, VecStage, find, pack_bytes, served};

use tierstore_fetch_api::entry::Entry as _;
use tierstore_tree::ImageOptions;
use tierstore_tree::testing::Rig;

/// A tree of one pack of 17 MiB and 100 bytes, two 16-cell groups: `g0` is 1000 bytes of group 0
/// (cell 0), `g1` 1000 bytes of group 1 (cell 16).
fn two_groups() -> Tree {
    Tree::default()
        .pack("out/a/0", pack_bytes(1, (17 * MIB + 100) as usize))
        .file("g0", "out/a/0", 0, 1000)
        .file("g1", "out/a/0", 16 * MIB, 1000)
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
