//! What each holder holds (`holds::GroupHolds::held_by`, `holds::NamedHolds::held_by`): the list
//! of holders an operator reads, whose bytes sum to what a store charges for its holds.
//!
//! Proves that each held group is counted once, to the holder of the lowest id that holds it, the
//! other holders of it told it as shared; that a short last group is counted by what is left of
//! the pack; that the holds of an open entry and those by name add up into one list; and that a
//! holder that ended is not listed.
//!
//! Catches a list whose bytes count a shared group once per holder (so they sum to more than the
//! store charges), a group counted to no holder, a last group counted at a whole group's size, a
//! holder's groups miscounted, and an ended holder still listed.
#![allow(
    clippy::unwrap_used,
    reason = "an integration test: a failed unwrap is the failure it reports"
)]

use std::collections::BTreeMap;

use tierstore_fetch_api::holds::{GroupHolds, HeldBy, NamedHolds, group_bytes};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};

const MIB: u64 = 1 << 20;
const GROUP: u64 = 16 * MIB;

fn pack(s: &str) -> PackId {
    PackId {
        key: PackKey(s.to_owned()),
        root: PackRoot::Digest([3; 32]),
    }
}

fn held(bytes: u64, shared: u64, groups: u32) -> HeldBy {
    HeldBy {
        bytes,
        shared,
        groups,
    }
}

#[test]
fn a_shared_group_of_an_entry_is_counted_to_its_lowest_holder_once() {
    // 40 cells: groups 0 and 1 whole, group 2 of 8 cells.
    let size = 40 * MIB;
    assert_eq!(group_bytes(size, 2), 8 * MIB);
    let holds = GroupHolds::new(3);
    holds.hold(HolderId(9), &[1, 2]);
    holds.hold(HolderId(4), &[0, 1]);
    let mut by = BTreeMap::new();
    holds.held_by(size, &mut by);
    let expected = BTreeMap::from([
        (HolderId(4), held(2 * GROUP, 0, 2)),
        (HolderId(9), held(8 * MIB, GROUP, 2)),
    ]);
    assert_eq!(by, expected);
    let total: u64 = by.values().map(|h| h.bytes).sum();
    assert_eq!(total, 2 * GROUP + 8 * MIB, "each held group once");
}

#[test]
fn an_ended_holder_is_not_listed_and_its_shared_group_goes_to_the_next() {
    let size = 32 * MIB;
    let holds = GroupHolds::new(2);
    holds.hold(HolderId(1), &[0]);
    holds.hold(HolderId(2), &[0, 1]);
    assert!(holds.forget(HolderId(1)));
    let mut by = BTreeMap::new();
    holds.held_by(size, &mut by);
    assert_eq!(by, BTreeMap::from([(HolderId(2), held(2 * GROUP, 0, 2))]));
}

#[test]
fn no_hold_lists_no_holder() {
    let mut by = BTreeMap::new();
    GroupHolds::new(4).held_by(64 * MIB, &mut by);
    NamedHolds::default().held_by(&mut by);
    assert!(by.is_empty());
}

#[test]
fn holds_by_name_and_of_an_entry_add_into_one_list() {
    let mut named = NamedHolds::default();
    // A pack of 20 cells by name: group 1 is 4 cells.
    named
        .hold(HolderId(5), &pack("a"), 20 * MIB, &[0, 1])
        .unwrap();
    named.hold(HolderId(3), &pack("a"), 20 * MIB, &[1]).unwrap();
    named.hold(HolderId(5), &pack("b"), 16 * MIB, &[0]).unwrap();
    let entry = GroupHolds::new(1);
    entry.hold(HolderId(5), &[0]);
    let mut by = BTreeMap::new();
    named.held_by(&mut by);
    entry.held_by(16 * MIB, &mut by);
    let expected = BTreeMap::from([
        (HolderId(3), held(4 * MIB, 0, 1)),
        // Of "a" group 0 (group 1 is holder 3's), of "b" group 0, and the entry's group 0.
        (HolderId(5), held(3 * GROUP, 4 * MIB, 4)),
    ]);
    assert_eq!(by, expected);
}

#[test]
fn the_holds_by_name_of_one_pack_are_those_of_the_whole_list_for_that_pack() {
    let mut named = NamedHolds::default();
    named
        .hold(HolderId(5), &pack("a"), 20 * MIB, &[0, 1])
        .unwrap();
    named.hold(HolderId(3), &pack("a"), 20 * MIB, &[1]).unwrap();
    named.hold(HolderId(5), &pack("b"), 16 * MIB, &[0]).unwrap();
    let mut of_a = BTreeMap::new();
    named.held_by_of(&pack("a"), &mut of_a);
    let expected = BTreeMap::from([
        (HolderId(3), held(4 * MIB, 0, 1)),
        (HolderId(5), held(GROUP, 4 * MIB, 2)),
    ]);
    assert_eq!(of_a, expected);
    let mut of_b = BTreeMap::new();
    named.held_by_of(&pack("b"), &mut of_b);
    assert_eq!(of_b, BTreeMap::from([(HolderId(5), held(GROUP, 0, 1))]));
    // A pack nobody holds by name adds nothing, and the two packs add up to the whole list.
    named.held_by_of(&pack("c"), &mut of_b);
    named.held_by_of(&pack("a"), &mut of_b);
    let mut whole = BTreeMap::new();
    named.held_by(&mut whole);
    assert_eq!(of_b, whole);
}

#[test]
fn an_entry_says_whether_a_holder_holds_a_group_of_it() {
    let holds = GroupHolds::new(2);
    assert!(!holds.holds(HolderId(1)));
    holds.hold(HolderId(1), &[1]);
    holds.hold(HolderId(2), &[1]);
    assert!(holds.holds(HolderId(1)));
    assert!(!holds.holds(HolderId(3)), "a holder of no group");
    // A hold of a group outside the entry holds nothing.
    holds.hold(HolderId(3), &[7]);
    assert!(!holds.holds(HolderId(3)));
    assert!(holds.forget(HolderId(1)));
    assert!(!holds.holds(HolderId(1)));
    assert!(holds.holds(HolderId(2)));
}

#[test]
fn the_packs_a_holder_holds_by_name_are_named_in_order_and_none_once_it_ended() {
    let mut named = NamedHolds::default();
    assert!(named.packs_of(HolderId(5)).is_empty());
    named.hold(HolderId(5), &pack("b"), 16 * MIB, &[0]).unwrap();
    named.hold(HolderId(3), &pack("c"), 16 * MIB, &[0]).unwrap();
    named.hold(HolderId(5), &pack("a"), 16 * MIB, &[0]).unwrap();
    assert_eq!(named.packs_of(HolderId(5)), vec![pack("a"), pack("b")]);
    assert_eq!(named.packs_of(HolderId(3)), vec![pack("c")]);
    assert_eq!(named.forget(HolderId(5)), 2);
    assert!(named.packs_of(HolderId(5)).is_empty());
}

/// The bytes each pack held by name holds, each group once whoever holds it and a short last group
/// by what is left of the pack, and no pack once its last holder ended: what a store measures of
/// the holds of packs that are not open. Catches a shared group counted once per holder, and a
/// pack with no holder left still counted.
#[test]
fn the_held_bytes_of_each_pack_held_by_name_count_each_group_once() {
    let mut named = NamedHolds::default();
    assert_eq!(named.held_bytes().count(), 0);
    let size = 40 * MIB;
    named.hold(HolderId(1), &pack("a"), size, &[0, 2]).unwrap();
    named.hold(HolderId(2), &pack("a"), size, &[2]).unwrap();
    named.hold(HolderId(2), &pack("b"), GROUP, &[0]).unwrap();
    let bytes: Vec<(PackId, u64)> = named
        .held_bytes()
        .map(|(pack, bytes)| (pack.clone(), bytes))
        .collect();
    assert_eq!(bytes, [(pack("a"), GROUP + 8 * MIB), (pack("b"), GROUP)]);
    assert_eq!(named.forget(HolderId(2)), 2);
    let bytes: Vec<(PackId, u64)> = named
        .held_bytes()
        .map(|(pack, bytes)| (pack.clone(), bytes))
        .collect();
    assert_eq!(bytes, [(pack("a"), GROUP + 8 * MIB)]);
}
