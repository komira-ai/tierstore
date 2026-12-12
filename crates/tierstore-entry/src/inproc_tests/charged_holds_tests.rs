//! The charge of the held groups (`store_charged.rs`): each group a holder holds is charged on
//! the store's manager as in use of `cache_disk`, at its size, once however many holders hold it,
//! from what an admission paid or within the admission limit, and released when its last holder
//! ends.
//!
//! Catches: a group two holders share charged twice, or released when the first of them ends; a
//! hold past the limit taken uncharged, or taken in part; an admission's payment kept past what
//! the hold needed; a holder's end on some packs that releases the groups of others.

use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_limits::Resource::CacheDisk;
use tierstore_limits::{Charge, Manager, Refusal, Why};

use super::charge_tests::charged;
use super::{MIB, open, pack, scratch, spec};
use crate::inproc::{InProcStore, PackHold};

/// A group's bytes.
const GROUP: u64 = 16 * MIB;

/// A manager whose `cache_disk` budget is `groups` groups and counts holds, so its admission limit
/// is 80% of that.
fn disk(groups: u64) -> Manager {
    let m = Manager::builder()
        .budget(CacheDisk, groups * GROUP, "test")
        .build();
    m.count_holds(CacheDisk);
    m
}

/// What is in use of `cache_disk`: the holds.
fn in_use(m: &Manager) -> u64 {
    m.row(CacheDisk).in_use
}

/// One pack of a tree's hold.
fn part(name: &str, size: u64, groups: &[u32]) -> PackHold {
    (spec(name, size), groups.to_vec())
}

/// Holds `packs` for `holder` with nothing paid; what was left of the payment.
fn hold(s: &InProcStore, holder: u64, packs: &[PackHold]) -> Result<u64, EntryError> {
    let nothing = s.limits().empty_reservation();
    s.hold_tree(HolderId(holder), packs, nothing)
        .map(|left| left.charge().get(CacheDisk))
}

/// Two holders share group 1 of a pack not open: the second hold is charged only group 2, the
/// end of the first releases only group 0, and the shared group stays charged until the second
/// ends. The same for an open entry, whose last group is charged at what is left of the pack.
#[test]
fn a_shared_group_is_charged_once_and_until_its_last_holder_ends() {
    let dir = scratch("inproc-charged-shared");
    let m = disk(100);
    let s = charged(&dir, &m);
    let size = 3 * GROUP;
    assert_eq!(hold(&s, 1, &[part("p", size, &[0, 1])]).unwrap(), 0);
    assert_eq!((in_use(&m), s.held_bytes()), (2 * GROUP, 2 * GROUP));
    hold(&s, 2, &[part("p", size, &[1, 2])]).unwrap();
    assert_eq!(in_use(&m), 3 * GROUP);
    assert_eq!(s.drop_holder(HolderId(1)), 1);
    assert_eq!(in_use(&m), 2 * GROUP);
    assert_eq!(s.drop_holder(HolderId(2)), 1);
    assert_eq!((in_use(&m), s.held_bytes()), (0, 0));

    let short = GROUP + 3 * MIB;
    let entry = open(&s, "q", short);
    hold(&s, 3, &[part("q", short, &[0, 1])]).unwrap();
    hold(&s, 4, &[part("q", short, &[1])]).unwrap();
    assert_eq!(in_use(&m), GROUP + 3 * MIB);
    assert_eq!(s.drop_holder(HolderId(3)), 1);
    assert_eq!(in_use(&m), 3 * MIB);
    assert!(entry.group_held(1));
    assert_eq!(s.drop_holder(HolderId(4)), 1);
    assert_eq!(in_use(&m), 0);
}

/// A hold by name keeps its charge when its pack is opened and its holds move into the entry,
/// and the holder's end releases it from the entry.
#[test]
fn a_hold_by_name_keeps_its_charge_when_its_pack_opens() {
    let dir = scratch("inproc-charged-opens");
    let m = disk(100);
    let s = charged(&dir, &m);
    hold(&s, 1, &[part("p", 2 * GROUP, &[0, 1])]).unwrap();
    let entry = open(&s, "p", 2 * GROUP);
    assert!(entry.group_held(0));
    assert_eq!(in_use(&m), 2 * GROUP);
    hold(&s, 2, &[part("p", 2 * GROUP, &[0])]).unwrap();
    assert_eq!(in_use(&m), 2 * GROUP);
    s.drop_holder(HolderId(1));
    assert_eq!(in_use(&m), GROUP);
    s.drop_holder(HolderId(2));
    assert_eq!(in_use(&m), 0);
}

/// At the held limit (80 of 100 groups less nothing) a hold needing one group more is refused
/// with the numbers, and none of its packs is held, though its first pack would have fitted.
/// Catches a hold past the limit, and a tree held in part.
#[test]
fn at_the_held_limit_a_hold_needing_more_is_refused_whole_with_the_numbers() {
    let dir = scratch("inproc-charged-limit");
    let m = disk(10);
    let s = charged(&dir, &m);
    hold(&s, 1, &[part("a", 7 * GROUP, &[0, 1, 2, 3, 4, 5, 6])]).unwrap();
    let tree = [part("b", GROUP, &[0]), part("c", GROUP, &[0])];
    let refused = hold(&s, 2, &tree).unwrap_err();
    let want = Refusal {
        resource: CacheDisk,
        budget: 8 * GROUP,
        held: 7 * GROUP,
        needed: 2 * GROUP,
        in_use: 7 * GROUP,
        why: Why::Full,
    };
    match refused {
        EntryError::Budget { pack: p, refusal } => assert_eq!((p, *refusal), (pack("b"), want)),
        other => panic!("{other:?}"),
    }
    assert_eq!(in_use(&m), 7 * GROUP);
    assert_eq!(s.drop_holder(HolderId(2)), 0);
    assert_eq!(s.unheld_bytes(&tree), 2 * GROUP);
}

/// What an admission paid is used for the groups new to the hold and the rest given back; what it
/// lacks is charged within the limit; a payment of another manager pays nothing and is released.
/// Catches a payment kept whole past the hold, and a hold charged twice (paid and charged).
#[test]
fn a_payment_covers_the_new_groups_and_the_rest_is_given_back() {
    let dir = scratch("inproc-charged-paid");
    let m = disk(100);
    let s = charged(&dir, &m);
    hold(&s, 1, &[part("p", 2 * GROUP, &[0])]).unwrap();
    let paid = m.try_reserve(&Charge::of(CacheDisk, 3 * GROUP)).unwrap();
    let tree = [part("p", 2 * GROUP, &[0, 1]), part("q", GROUP, &[0])];
    assert_eq!(s.unheld_bytes(&tree), 2 * GROUP);
    let left = s.hold_tree(HolderId(2), &tree, paid).unwrap();
    assert_eq!(left.charge(), Charge::EMPTY);
    assert_eq!((in_use(&m), s.held_bytes()), (3 * GROUP, 3 * GROUP));

    let short = m.try_reserve(&Charge::of(CacheDisk, MIB)).unwrap();
    s.hold_tree(HolderId(3), &[part("r", GROUP, &[0])], short)
        .unwrap();
    assert_eq!(in_use(&m), 4 * GROUP);

    let other = Manager::unlimited();
    let theirs = other.try_reserve(&Charge::of(CacheDisk, GROUP)).unwrap();
    s.hold_tree(HolderId(4), &[part("t", GROUP, &[0])], theirs)
        .unwrap();
    assert_eq!((in_use(&m), other.row(CacheDisk).in_use), (5 * GROUP, 0));
    for h in 1..=4 {
        s.drop_holder(HolderId(h));
    }
    assert_eq!(in_use(&m), 0);
}

/// A tree that names a pack twice is charged its groups once; one that names a pack at two sizes
/// is refused and holds nothing; an empty tree holds nothing and gives the payment back.
#[test]
fn a_pack_named_twice_is_charged_once_and_at_two_sizes_is_refused() {
    let dir = scratch("inproc-charged-twice");
    let m = disk(100);
    let s = charged(&dir, &m);
    let twice = [part("p", 2 * GROUP, &[0]), part("p", 2 * GROUP, &[0, 1])];
    assert_eq!(s.unheld_bytes(&twice), 2 * GROUP);
    hold(&s, 1, &twice).unwrap();
    assert_eq!(in_use(&m), 2 * GROUP);
    let sizes = [part("q", GROUP, &[0]), part("q", 2 * GROUP, &[0])];
    let refused = hold(&s, 2, &sizes).unwrap_err();
    assert!(
        matches!(refused, EntryError::SizeMismatch { size, existing, .. } if size == 2 * GROUP && existing == GROUP),
        "{refused:?}"
    );
    assert_eq!(in_use(&m), 2 * GROUP);
    let paid = m.try_reserve(&Charge::of(CacheDisk, MIB)).unwrap();
    let back = s.hold_tree(HolderId(3), &[], paid).unwrap();
    assert_eq!(back.charge(), Charge::of(CacheDisk, MIB));
}

/// A group past the pack's end, or a pack open at another size, is refused and nothing held.
#[test]
fn a_hold_the_store_refuses_charges_nothing() {
    let dir = scratch("inproc-charged-refused");
    let m = disk(100);
    let s = charged(&dir, &m);
    let _entry = open(&s, "p", GROUP);
    let past = hold(&s, 1, &[part("p", GROUP, &[1])]).unwrap_err();
    assert!(
        matches!(past, EntryError::CellOutOfRange { .. }),
        "{past:?}"
    );
    let other_size = hold(&s, 1, &[part("p", 2 * GROUP, &[0])]).unwrap_err();
    assert!(
        matches!(other_size, EntryError::SizeMismatch { .. }),
        "{other_size:?}"
    );
    hold(&s, 2, &[part("q", GROUP, &[0])]).unwrap();
    let named = hold(&s, 1, &[part("q", 2 * GROUP, &[0])]).unwrap_err();
    assert!(
        matches!(named, EntryError::SizeMismatch { .. }),
        "{named:?}"
    );
    assert_eq!(in_use(&m), GROUP);
}

/// `drop_holder_on` releases the groups of the packs it names alone, open or by name; the
/// trait's `hold_groups` is charged as a hold of one pack.
#[test]
fn a_holders_end_on_some_packs_releases_only_their_groups() {
    let dir = scratch("inproc-charged-on");
    let m = disk(100);
    let s = charged(&dir, &m);
    let _entry = open(&s, "p", GROUP);
    assert_eq!(
        s.hold_groups(HolderId(1), &spec("p", GROUP), &[0]).unwrap(),
        1
    );
    s.hold_groups(HolderId(1), &spec("q", GROUP), &[0]).unwrap();
    s.hold_groups(HolderId(1), &spec("r", GROUP), &[0]).unwrap();
    assert_eq!(in_use(&m), 3 * GROUP);
    assert_eq!(s.drop_holder_on(HolderId(1), &[pack("p"), pack("q")]), 2);
    assert_eq!(in_use(&m), GROUP);
    assert_eq!(s.drop_holder(HolderId(1)), 1);
    assert_eq!(in_use(&m), 0);
}
