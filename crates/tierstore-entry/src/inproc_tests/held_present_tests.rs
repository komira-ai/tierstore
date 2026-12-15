//! What of the held groups is on disk, which the store measures and the manager's account of
//! `cache_disk` takes off what is charged (`store_charged.rs`, section 5a.4 of
//! `docs/design/resource-budgets.md`): a held group counts once, by its cells that count as use
//! and by its hold for the rest, so what is held is what is on disk plus the held groups not
//! present yet. The measure is made again of the packs each hold, each holder's end (on every
//! pack or on some) and each open of a pack held by name changes, and of every pack when the
//! evictor asks for it (`measure_held`); `held_missing` reads the last one.
//!
//! Catches a held group counted by its cells and its hold both; the cells of a group no holder
//! holds taken off what the holds count; a measure left from before a holder's end (what is held
//! read below what is on disk); and a pack held by name, counted by its closed entry, whose
//! measure is not made again once it opens.

use tierstore_fetch_api::entry::{Entry, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_limits::Manager;
use tierstore_limits::Resource::CacheDisk;

use super::charge_tests::charged;
use super::{MIB, open, pack, publish, scratch, spec};
use crate::inproc::{InProcEntry, InProcStore};

/// A group's bytes.
pub(super) const GROUP: u64 = 16 * MIB;

/// A manager whose `cache_disk` budget is `groups` groups and counts holds.
pub(super) fn disk(groups: u64) -> Manager {
    let m = Manager::builder()
        .budget(CacheDisk, groups * GROUP, "test")
        .build();
    m.count_holds(CacheDisk);
    m
}

/// What `m` holds of `cache_disk`, and what of it is in use (the holds).
pub(super) fn held_in_use(m: &Manager) -> (u64, u64) {
    let row = m.row(CacheDisk);
    (row.held, row.in_use)
}

/// Publishes the cells `first..first + count` of `e`.
pub(super) fn fill(e: &InProcEntry, first: u32, count: u32) {
    (first..first + count).for_each(|cell| publish(e, cell, 7));
}

/// Makes the entry of `name`, of `groups` groups, with the cells `first..first + count` published
/// and committed, and lets it go of: closed, counted by the bytes of its files. Those bytes.
pub(super) fn closed(s: &InProcStore, name: &str, groups: u64, (first, count): (u32, u32)) -> u64 {
    let before = s.closed_bytes();
    let e = open(s, name, groups * GROUP);
    fill(&e, first, count);
    e.commit_batch().unwrap();
    drop(e);
    assert_eq!(s.let_go_unused().unwrap(), 1);
    s.closed_bytes() - before
}

/// An open entry of two groups with 8 cells of group 0 and 4 of group 1: a hold of group 0 counts
/// the 12 MiB of cells and the 8 MiB of group 0 not present (20 MiB, 16 MiB in use), and the
/// store says 8 MiB are missing; once group 0 is whole and measured, the account
/// holds the 20 MiB of cells and nothing is missing. A second holder of group 1 (4 cells present)
/// adds its 12 MiB missing; its end on the pack, then the first holder's end, measure again, so
/// what is held is the 20 MiB of cells, never less.
#[test]
fn a_held_group_of_an_open_entry_counts_its_cells_once_and_the_rest_by_its_hold() {
    let dir = scratch("inproc-present-open");
    let m = disk(100);
    let s = charged(&dir, &m);
    let e = open(&s, "p", 2 * GROUP);
    fill(&e, 0, 8);
    fill(&e, 16, 4);
    assert_eq!(held_in_use(&m), (12 * MIB, 0));
    let held = s.hold_groups(HolderId(1), &spec("p", 2 * GROUP), &[0]);
    assert_eq!(held.unwrap(), 1);
    assert_eq!(held_in_use(&m), (20 * MIB, GROUP));
    assert_eq!(s.held_missing(), 8 * MIB);
    assert_eq!(held_in_use(&m), (20 * MIB, GROUP));

    fill(&e, 8, 8);
    assert_eq!(
        s.held_missing(),
        8 * MIB,
        "the last measure, until the next"
    );
    s.measure_held();
    assert_eq!(s.held_missing(), 0);
    assert_eq!(held_in_use(&m), (20 * MIB, GROUP));

    let second = s.hold_groups(HolderId(2), &spec("p", 2 * GROUP), &[1]);
    assert_eq!(second.unwrap(), 1);
    assert_eq!(held_in_use(&m), (32 * MIB, 2 * GROUP));
    assert_eq!(s.held_missing(), 12 * MIB);
    assert_eq!(s.drop_holder_on(HolderId(2), &[pack("p")]), 1);
    assert_eq!(held_in_use(&m), (20 * MIB, GROUP));
    assert_eq!(s.drop_holder(HolderId(1)), 1);
    assert_eq!(held_in_use(&m), (20 * MIB, 0));
    assert_eq!(s.held_missing(), 0);
}

/// A pack held by name whose closed entry is counted: its held bytes are taken to be among the
/// entry's files, up to what the entry is counted with. Group 1 of a closed entry of 32 cells
/// counts nothing more than the entry's files; both groups of a closed entry of one cell count
/// what the files lack of them, so what is held is the holds (32 MiB), never less; a pack held
/// by name with no entry counts its hold whole. Once the first pack is opened, its holds are
/// measured by its cells.
#[test]
fn a_pack_held_by_name_counts_its_closed_entry_once_up_to_its_bytes() {
    let dir = scratch("inproc-present-named");
    let m = disk(100);
    let s = charged(&dir, &m);
    let whole = closed(&s, "c", 2, (0, 32));
    assert!(whole >= 2 * GROUP, "{whole}");
    let one = closed(&s, "d", 2, (0, 1));
    assert!((MIB..GROUP).contains(&one), "{one}");
    assert_eq!(held_in_use(&m), (whole + one, 0));

    let c = s.hold_groups(HolderId(1), &spec("c", 2 * GROUP), &[1]);
    assert_eq!(c.unwrap(), 1);
    assert_eq!(held_in_use(&m), (whole + one, GROUP));
    let d = s.hold_groups(HolderId(2), &spec("d", 2 * GROUP), &[0, 1]);
    assert_eq!(d.unwrap(), 2);
    assert_eq!(held_in_use(&m), (whole + 2 * GROUP, 3 * GROUP));
    let n = s.hold_groups(HolderId(3), &spec("n", GROUP), &[0]);
    assert_eq!(n.unwrap(), 1);
    assert_eq!(held_in_use(&m), (whole + 3 * GROUP, 4 * GROUP));
    assert_eq!(s.held_missing(), 3 * GROUP - one);

    let e = open(&s, "c", 2 * GROUP);
    assert!(e.group_held(1));
    assert_eq!(held_in_use(&m), (2 * GROUP + 3 * GROUP, 4 * GROUP));
    assert_eq!(s.held_missing(), 3 * GROUP - one);
    for holder in 1..=3 {
        assert_eq!(s.drop_holder(HolderId(holder)), 1);
    }
    assert_eq!(held_in_use(&m), (2 * GROUP + one, 0));
}

/// A closed entry with its first group on disk and its second held by name, not present: the
/// held group is taken to be among the files (what is held errs low by it, and is the files'
/// bytes); once the pack is opened, its holds are measured by its cells, and the group counts
/// whole as not present.
#[test]
fn the_open_of_a_pack_held_by_name_measures_its_holds_by_its_cells() {
    let dir = scratch("inproc-present-reopen");
    let m = disk(100);
    let s = charged(&dir, &m);
    let files = closed(&s, "e", 2, (0, 16));
    assert!(files > GROUP, "{files}");
    let held = s.hold_groups(HolderId(1), &spec("e", 2 * GROUP), &[1]);
    assert_eq!(held.unwrap(), 1);
    assert_eq!(held_in_use(&m), (files, GROUP));

    let e = open(&s, "e", 2 * GROUP);
    assert_eq!(e.counts().used(), 16);
    assert_eq!(held_in_use(&m), (GROUP + GROUP, GROUP));
    assert_eq!(s.held_missing(), GROUP);
    assert_eq!(s.drop_holder(HolderId(1)), 1);
    assert_eq!(held_in_use(&m), (GROUP, 0));
}

/// A short last group, half a cell of a pack of a group and half a MiB: its one cell is charged
/// whole (1 MiB), its hold at what is left of the pack (half a MiB), and the held part of the
/// cell counts once, at most the group's bytes: what is held is the cell, and nothing is
/// missing. Catches a held group's cells taken off at more than the group's size, which reads the
/// account below what is on disk.
#[test]
fn a_short_last_group_counts_its_cells_at_most_its_size() {
    let dir = scratch("inproc-present-short");
    let m = disk(100);
    let s = charged(&dir, &m);
    let size = GROUP + MIB / 2;
    let e = open(&s, "s", size);
    fill(&e, 16, 1);
    let held = s.hold_groups(HolderId(1), &spec("s", size), &[1]);
    assert_eq!(held.unwrap(), 1);
    assert_eq!(held_in_use(&m), (MIB, MIB / 2));
    assert_eq!(s.held_missing(), 0);
    assert_eq!(s.drop_holder(HolderId(1)), 1);
    assert_eq!(held_in_use(&m), (MIB, 0));
}
