//! The work of the measure of what of the holds is on disk (`store_charged.rs`): a hold, a
//! holder's end and the open of a pack held by name measure the packs they change, and the
//! evictor's measure (`measure_held`) measures every pack. A store just handed over to has many
//! entries open and many packs held by name, by the mounts placed before it, while the fills of
//! those mounts' packs open each pack's entry, each put in the map under the map's lock: a measure
//! of every pack at each of those opens is a walk of the store per fill.
//!
//! Catches an open, a hold or a holder's end that looks at the packs it does not change; and a
//! measure of the packs a change touches that reads other than a measure of every pack would
//! read then.

use std::sync::Arc;

use tierstore_fetch_api::entry::{Entry, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_limits::Manager;
use tierstore_testkit::dir::TestDir;

use super::charge_tests::charged;
use super::held_present_tests::{GROUP, closed, disk, fill, held_in_use};
use super::{open, pack, scratch, spec};
use crate::inproc::cost::costs;
use crate::inproc::{InProcEntry, InProcStore};

/// How many entries are open with a held group, and how many packs are held by name, beside the
/// packs a test changes.
const CROWD: u64 = 12;

/// A store as a hand-off leaves it, with the dir it lives in, its manager and its open entries:
/// `open-<i>` open with 4 cells of its group present and the group held by holder `100 + i`;
/// `named-<i>` closed and its group held by name by holder `200 + i`; and `t`, of two groups,
/// closed with its first group on disk, both held by name by holder 1.
struct HandedOver {
    _dir: TestDir,
    m: Manager,
    s: InProcStore,
    open: Vec<Arc<InProcEntry>>,
}

fn handed_over(name: &str) -> HandedOver {
    let dir = scratch(name);
    let m = disk(1000);
    let s = charged(&dir, &m);
    for i in 0..CROWD {
        let _ = closed(&s, &format!("named-{i}"), 1, (0, 16));
    }
    let _ = closed(&s, "t", 2, (0, 16));
    let open: Vec<_> = (0..CROWD)
        .map(|i| {
            let e = open(&s, &format!("open-{i}"), GROUP);
            fill(&e, 0, 4);
            e
        })
        .collect();
    for i in 0..CROWD {
        let held = s.hold_groups(HolderId(100 + i), &spec(&format!("open-{i}"), GROUP), &[0]);
        assert_eq!(held.unwrap(), 1);
        let named = s.hold_groups(HolderId(200 + i), &spec(&format!("named-{i}"), GROUP), &[0]);
        assert_eq!(named.unwrap(), 1);
    }
    let t = s.hold_groups(HolderId(1), &spec("t", 2 * GROUP), &[0, 1]);
    assert_eq!(t.unwrap(), 2);
    HandedOver {
        _dir: dir,
        m,
        s,
        open,
    }
}

/// How many packs the measures of `step` looked at, on this thread.
fn measured(step: impl FnOnce()) -> u64 {
    let before = costs();
    step();
    costs().since(before).measured
}

/// The open of a pack held by name, in a store with many other entries open and packs held by
/// name, measures that pack alone: its holds move from its closed entry to its cells, and no other
/// pack's measure changes.
#[test]
fn the_open_of_a_pack_held_by_name_measures_that_pack_alone() {
    let node = handed_over("inproc-measure-open");
    let looked = measured(|| {
        let e = open(&node.s, "t", 2 * GROUP);
        assert!(e.group_held(0) && e.group_held(1));
    });
    assert_eq!(looked, 1);
}

/// The open of a pack no holder holds measures nothing.
#[test]
fn the_open_of_a_pack_nobody_holds_measures_nothing() {
    let node = handed_over("inproc-measure-unheld");
    assert_eq!(measured(|| drop(open(&node.s, "free", GROUP))), 0);
}

/// A hold of one pack's groups, and a tree's hold of two packs (one open, one held by name), each
/// measure the packs they hold.
#[test]
fn a_hold_measures_the_packs_it_holds_alone() {
    let node = handed_over("inproc-measure-hold");
    let one = measured(|| {
        let held = node
            .s
            .hold_groups(HolderId(2), &spec("open-0", GROUP), &[0]);
        assert_eq!(held.unwrap(), 0, "the group was held already");
    });
    assert_eq!(one, 1);

    let packs = vec![
        (spec("open-1", GROUP), vec![0]),
        (spec("t", 2 * GROUP), vec![1]),
    ];
    let two = measured(|| {
        let paid = node.m.empty_reservation();
        let left = node.s.hold_tree(HolderId(3), &packs, paid);
        assert!(left.is_ok());
    });
    assert_eq!(two, 2);
}

/// A holder's end on some packs measures those packs; a holder's end on every pack measures the
/// packs it held, open or by name, and no other.
#[test]
fn a_holders_end_measures_the_packs_it_held_alone() {
    let node = handed_over("inproc-measure-end");
    let on_some = measured(|| assert_eq!(node.s.drop_holder_on(HolderId(1), &[pack("t")]), 1));
    assert_eq!(on_some, 1);

    let packs = vec![
        (spec("open-2", GROUP), vec![0]),
        (spec("named-2", GROUP), vec![0]),
    ];
    let paid = node.m.empty_reservation();
    assert!(node.s.hold_tree(HolderId(4), &packs, paid).is_ok());
    let on_all = measured(|| assert_eq!(node.s.drop_holder(HolderId(4)), 2));
    assert_eq!(on_all, 2);
}

/// The evictor's measure looks at every open entry and every pack held by name: it is the one
/// that counts the cells filled since the last measure of each pack.
#[test]
fn the_evictors_measure_looks_at_every_pack() {
    let node = handed_over("inproc-measure-evictor");
    let open = CROWD;
    let named = CROWD + 1;
    assert_eq!(measured(|| node.s.measure_held()), open + named);
}

/// What the account holds after each change, measured on the packs it touches, is what a measure
/// of every pack reads then: a hold of a pack whose cells were filled since its last measure, a
/// hold of a pack held by name, the open of a pack held by name, a holder's end on some packs and
/// a holder's end on every pack, each followed by the evictor's measure, which changes nothing.
#[test]
fn a_measure_of_the_packs_a_change_touches_reads_as_a_measure_of_every_pack() {
    let node = handed_over("inproc-measure-same");
    let (s, m) = (&node.s, &node.m);
    let same = |step: &str| {
        let (missing, row) = (s.held_missing(), held_in_use(m));
        s.measure_held();
        assert_eq!((s.held_missing(), held_in_use(m)), (missing, row), "{step}");
    };
    same("as handed over");

    fill(&node.open[3], 4, 8);
    let again = s.hold_groups(HolderId(5), &spec("open-3", GROUP), &[0]);
    assert_eq!(again.unwrap(), 0);
    same("a hold of a pack filled since its last measure");

    let named = s.hold_groups(HolderId(5), &spec("named-4", GROUP), &[0]);
    assert_eq!(named.unwrap(), 0);
    same("a hold of a pack held by name");

    let t = open(s, "t", 2 * GROUP);
    same("the open of a pack held by name");

    assert_eq!(s.drop_holder_on(HolderId(1), &[pack("t")]), 1);
    same("a holder's end on some packs");

    assert_eq!(s.drop_holder(HolderId(5)), 2);
    same("a holder's end on every pack");

    for i in 0..CROWD {
        assert_eq!(s.drop_holder(HolderId(100 + i)), 1);
        assert_eq!(s.drop_holder(HolderId(200 + i)), 1);
    }
    same("every holder gone");
    assert_eq!(s.held_missing(), 0);
    drop(t);
}
