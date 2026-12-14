//! What each holder holds (`InProcStore::held_now`): the list of holders an operator reads, read
//! with the charge of the holds under one turn of the holds.
//!
//! Catches: a list whose bytes count a group two holders share twice, so that they sum to more
//! than the store charges; a hold by name or of an open entry left out of the list; a holder that
//! ended still listed; a total read apart from the list.

use std::collections::BTreeMap;

use tierstore_fetch_api::entry::EntryStore;
use tierstore_fetch_api::holds::HeldBy;
use tierstore_fetch_api::ids::HolderId;
use tierstore_limits::Manager;
use tierstore_limits::Resource::CacheDisk;

use super::charge_tests::charged;
use super::{MIB, open, scratch, spec};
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
