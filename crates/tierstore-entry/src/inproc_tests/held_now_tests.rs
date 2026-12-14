//! What each holder holds (`InProcStore::held_now`): the list of holders an operator reads, read
//! with the charge of the holds under one turn of the holds.
//!
//! The bytes counted to each holder are also kept as the holds change
//! (`InProcStore::held_bytes_by_holder`), read with no lock of the map of entries: after every
//! change they are those of the walk.
//!
//! Catches: a list whose bytes count a group two holders share twice, so that they sum to more
//! than the store charges; a hold by name or of an open entry left out of the list; a holder that
//! ended still listed; a total read apart from the list; kept bytes that miss a hold, an end, a
//! group moving to a lower id that takes it or to the next holder when its holder ends, a pack
//! named twice, a refused hold, or a pack's holds moving into its entry as it opens; and a read of
//! the kept bytes that takes the map's lock.

use std::collections::BTreeMap;

use tierstore_fetch_api::entry::EntryStore;
use tierstore_fetch_api::holds::HeldBy;
use tierstore_fetch_api::ids::HolderId;
use tierstore_limits::Manager;
use tierstore_limits::Resource::CacheDisk;

use super::charge_tests::charged;
use super::{MIB, open, pack, scratch, spec};
use crate::inproc::cost::costs;
use crate::inproc::{HeldNow, InProcStore};

/// A group's bytes.
const GROUP: u64 = 16 * MIB;

/// A manager whose `cache_disk` budget is 100 groups and counts holds.
fn disk() -> Manager {
    let m = Manager::builder()
        .budget(CacheDisk, 100 * GROUP, "test")
        .build();
    m.count_holds(CacheDisk);
    m
}

/// Holds `groups` of the pack `name` of `size` bytes for `holder`, charged.
fn hold(s: &InProcStore, holder: u64, name: &str, size: u64, groups: &[u32]) {
    let paid = s.limits().empty_reservation();
    s.hold_tree(
        HolderId(holder),
        &[(spec(name, size), groups.to_vec())],
        paid,
    )
    .unwrap();
}

/// Holder 7 holds groups 0 and 1 of a pack by name, and holder 3 group 1 of it and the short last
/// group of an open entry, which holder 7 shares: each held group is counted once, to the lower
/// id, the other holder told it as shared, and the bytes sum to what the store charges, which is
/// the account's in use. Once holder 3 ends, its shared groups are holder 7's.
#[test]
fn each_held_group_is_counted_once_and_the_holders_sum_to_the_charge() {
    let dir = scratch("inproc-held-now");
    let m = disk();
    let s = charged(&dir, &m);
    assert_eq!(s.held_now(), HeldNow::default());

    let short = GROUP + 5 * MIB;
    let _entry = open(&s, "q", short);
    hold(&s, 7, "p", 2 * GROUP, &[0, 1]);
    hold(&s, 3, "p", 2 * GROUP, &[1]);
    hold(&s, 3, "q", short, &[1]);
    hold(&s, 7, "q", short, &[0, 1]);
    let now = s.held_now();
    let expected = BTreeMap::from([
        (
            HolderId(3),
            HeldBy {
                bytes: GROUP + 5 * MIB,
                shared: 0,
                groups: 2,
            },
        ),
        (
            HolderId(7),
            HeldBy {
                bytes: 2 * GROUP,
                shared: GROUP + 5 * MIB,
                groups: 4,
            },
        ),
    ]);
    assert_eq!(now.by_holder, expected);
    assert_eq!(now.in_use, 3 * GROUP + 5 * MIB);
    let summed: u64 = now.by_holder.values().map(|h| h.bytes).sum();
    assert_eq!(
        (summed, s.held_bytes(), m.row(CacheDisk).in_use),
        (now.in_use, now.in_use, now.in_use)
    );

    s.drop_holder(HolderId(3));
    let after = s.held_now();
    let only = BTreeMap::from([(
        HolderId(7),
        HeldBy {
            bytes: 3 * GROUP + 5 * MIB,
            shared: 0,
            groups: 4,
        },
    )]);
    assert_eq!(after.by_holder, only);
    assert_eq!(after.in_use, 3 * GROUP + 5 * MIB);
    s.drop_holder(HolderId(7));
    assert_eq!(s.held_now(), HeldNow::default());
}

/// The bytes the walk counts to each holder that is counted any: what the store keeps.
fn walked(s: &InProcStore) -> BTreeMap<HolderId, u64> {
    s.held_now()
        .by_holder
        .into_iter()
        .filter(|(_, held)| held.bytes > 0)
        .map(|(holder, held)| (holder, held.bytes))
        .collect()
}

/// Asserts that the bytes the store keeps for each holder are those the walk counts, and that they
/// sum to what the store charges; `step` names the step just taken.
fn kept_as_walked(s: &InProcStore, step: &str) {
    let kept = s.held_bytes_by_holder();
    assert_eq!(kept, walked(s), "after {step}");
    assert_eq!(kept.values().sum::<u64>(), s.held_bytes(), "after {step}");
}

/// Each change of the holds moves the kept bytes as the walk counts them: a hold by name, a lower
/// id taking a group a higher one held, the pack opening with its holds, a hold of the open entry,
/// an end on some packs (one named twice), a refused hold, and a holder's end everywhere, whose
/// groups go to the next lowest holder.
#[test]
fn the_kept_bytes_of_each_holder_follow_every_change_of_the_holds() {
    let dir = scratch("inproc-held-kept");
    let m = disk();
    let s = charged(&dir, &m);
    kept_as_walked(&s, "nothing");
    let short = 2 * GROUP + 5 * MIB;
    hold(&s, 7, "p", short, &[0, 1, 2]);
    kept_as_walked(&s, "a hold by name");
    hold(&s, 3, "p", short, &[1, 2]);
    assert_eq!(
        s.held_bytes_by_holder(),
        BTreeMap::from([(HolderId(3), GROUP + 5 * MIB), (HolderId(7), GROUP)])
    );
    kept_as_walked(&s, "a lower id holding groups a higher one holds");
    let _entry = open(&s, "p", short);
    kept_as_walked(&s, "the pack opening with its holds");
    hold(&s, 9, "p", short, &[0]);
    hold(&s, 2, "q", 2 * GROUP, &[0, 1]);
    hold(&s, 9, "q", 2 * GROUP, &[1]);
    kept_as_walked(&s, "holds of the open entry and of another pack by name");
    let q = pack("q");
    assert_eq!(s.drop_holder_on(HolderId(2), &[q.clone(), q]), 1);
    assert_eq!(s.held_bytes_by_holder()[&HolderId(9)], GROUP);
    kept_as_walked(&s, "an end on a pack named twice");
    let refused = s.hold_tree(
        HolderId(1),
        &[(spec("p", short + MIB), vec![0])],
        s.limits().empty_reservation(),
    );
    assert!(refused.is_err());
    kept_as_walked(&s, "a hold refused at another size");
    s.drop_holder(HolderId(3));
    assert_eq!(
        s.held_bytes_by_holder(),
        BTreeMap::from([(HolderId(7), short), (HolderId(9), GROUP)])
    );
    kept_as_walked(&s, "an end everywhere");
    s.drop_holder(HolderId(7));
    s.drop_holder(HolderId(9));
    assert!(s.held_bytes_by_holder().is_empty());
    kept_as_walked(&s, "every holder ended");
}

/// A hold refused for want of room changes no holder's bytes.
#[test]
fn a_hold_refused_at_the_budget_keeps_every_holders_bytes() {
    let dir = scratch("inproc-held-kept-budget");
    let m = Manager::builder()
        .budget(CacheDisk, 2 * GROUP, "test")
        .build();
    let s = charged(&dir, &m);
    hold(&s, 4, "p", 2 * GROUP, &[0, 1]);
    let before = s.held_bytes_by_holder();
    let refused = s.hold_tree(
        HolderId(1),
        &[(spec("q", GROUP), vec![0])],
        s.limits().empty_reservation(),
    );
    assert!(refused.is_err());
    assert_eq!(s.held_bytes_by_holder(), before);
    kept_as_walked(&s, "a hold refused at the budget");
}

/// A long run of holds, ends and opens chosen by a fixed sequence, over packs some of which are
/// open, of holders whose ids interleave: after each step the kept bytes are the walk's.
#[test]
fn the_kept_bytes_are_the_walks_after_each_of_a_long_mixed_run_of_changes() {
    let dir = scratch("inproc-held-kept-run");
    let m = disk();
    let s = charged(&dir, &m);
    let size = 2 * GROUP + 5 * MIB;
    let names = ["a", "b", "c", "d"];
    let mut opened = Vec::new();
    // A linear congruential sequence: the same run every time.
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: u64| {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) % n
    };
    for step in 0..400 {
        let holder = HolderId(1 + next(6));
        let name = names[next(4) as usize];
        match next(10) {
            0..=3 => {
                let groups: Vec<u32> = (0..3).filter(|_| next(2) == 0).collect();
                let paid = s.limits().empty_reservation();
                s.hold_tree(holder, &[(spec(name, size), groups)], paid)
                    .unwrap();
            }
            4 => {
                s.hold_groups(holder, &spec(name, size), &[next(3) as u32])
                    .unwrap();
            }
            5 => {
                let other = pack(names[next(4) as usize]);
                let _ = s.drop_holder_on(holder, &[pack(name), other.clone(), other]);
            }
            6 => {
                let _ = s.drop_holder(holder);
            }
            7 if opened.len() < 2 => opened.push(open(&s, name, size)),
            _ => {
                let paid = s.limits().empty_reservation();
                let two = [(spec(name, size), vec![2]), (spec("e", GROUP), vec![0])];
                s.hold_tree(holder, &two, paid).unwrap();
            }
        }
        kept_as_walked(&s, &format!("step {step}"));
    }
}

/// The kept bytes are read with no lock of the map of entries; the walk takes it once.
#[test]
fn the_kept_bytes_are_read_without_the_map_lock() {
    let dir = scratch("inproc-held-kept-lock");
    let m = disk();
    let s = charged(&dir, &m);
    let _entry = open(&s, "q", GROUP);
    hold(&s, 3, "q", GROUP, &[0]);
    let before = costs();
    let kept = s.held_bytes_by_holder();
    assert_eq!(costs().since(before).map_locks, 0);
    assert_eq!(kept, BTreeMap::from([(HolderId(3), GROUP)]));
    let before = costs();
    let _ = s.held_now();
    assert_eq!(costs().since(before).map_locks, 1);
}
