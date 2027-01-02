//! Accounts of holds (`Manager::count_holds`): what is in use is what reservations hold, the
//! admission limit is the low mark less what cannot go and bounds what is in use, and the refusal
//! names the limit, all that is held, the holds and what was needed.

use super::held;
use super::store::with;
use super::task::{Task, never};
use crate::Resource::{CacheDisk, Descriptors};
use crate::{Charge, Manager, Over, Refusal, Why};

/// A manager whose `cache_disk` has a budget of 1000 and is an account of holds.
fn holds() -> Manager {
    let m = Manager::builder().budget(CacheDisk, 1000, "test").build();
    m.count_holds(CacheDisk);
    m
}

/// A charge of `n` bytes of the cache's disk.
fn disk(n: u64) -> Charge {
    Charge::of(CacheDisk, n)
}

/// What is in use of `cache_disk` now.
fn in_use(m: &Manager) -> u64 {
    m.row(CacheDisk).in_use
}

/// Cells the cache keeps (a fixed lease, as a closed entry's files) are held and not in use, so
/// they never refuse a hold: holds are admitted up to 80% of the budget whatever is held, and the
/// first hold past it is refused with the limit, all that is held, the holds and the need, in the
/// text the design gives. Catches holds bounded by what is held (a cache full of cells nobody holds
/// would refuse every job), a limit other than the low mark, and a refusal that names the cells
/// as in use.
#[test]
fn holds_are_bounded_at_the_low_mark_whatever_the_cache_keeps() {
    let m = holds();
    assert!(m.counts_holds(CacheDisk));
    assert!(!m.counts_holds(Descriptors));
    let kept = m.fixed(disk(700));
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (700, 0));
    let first = m.try_reserve(&disk(800)).unwrap();
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (1500, 800));
    let over = m.try_reserve(&disk(1)).unwrap_err();
    let want = Over {
        resource: CacheDisk,
        budget: 800,
        held: 1500,
        needed: 1,
        in_use: 800,
    };
    assert_eq!(over, want);
    assert_eq!(
        over.to_string(),
        "cache_disk: budget 800, held 1500 (800 in use), needed 1"
    );
    assert_eq!(m.row(CacheDisk).refusals, 1);
    drop(first);
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (700, 0));
    drop(kept);
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (0, 0));
}

/// What cannot go is taken from the limit: a hold that fitted no longer does, a waiting hold is
/// granted when what cannot go shrinks, and a hold that cannot fit even with no other hold is
/// refused at once with the lowered limit. Catches a limit that ignores what cannot go, and a
/// change of it that does not wake the waiting holds.
#[test]
fn what_cannot_go_lowers_the_limit_and_its_fall_admits_a_waiting_hold() {
    let m = holds();
    m.set_cannot_go(CacheDisk, 300);
    let first = m.try_reserve(&disk(500)).unwrap();
    let hundred = disk(100);
    let mut waiting = Task::new(m.admit(&hundred, never()));
    waiting.pending();
    assert_eq!(m.waiting(CacheDisk), (1, 100));
    assert_eq!(m.row(CacheDisk).waits, 1);
    m.set_cannot_go(CacheDisk, 200);
    assert_eq!(waiting.wakes(), 1);
    let second = waiting.ready().unwrap();
    assert_eq!(in_use(&m), 600);
    let refused = m.refuse_beyond_limit(&disk(601)).unwrap_err();
    let want = Refusal {
        resource: CacheDisk,
        budget: 600,
        held: 600,
        needed: 601,
        in_use: 600,
        why: Why::Full,
    };
    assert_eq!(refused, want);
    drop((first, second));
}

/// What of the holds is charged as items too, as the holder measured it, is counted once: 300 of
/// cells kept and a hold of 400, 250 of whose bytes are those cells, hold 450 (300 on disk and the
/// 150 of the hold not present yet), with the hold's 400 in use; a refusal names those numbers;
/// the measure frees nothing (in use and the limit stay) and wakes no waiting hold; and a measure
/// of more than is charged reads as nothing held, not a wrap. Catches a held group counted by its
/// cells and its hold both, and a measure that admits a waiting hold.
#[test]
fn the_present_part_of_the_holds_is_held_once() {
    let m = holds();
    let cells = m.fixed(disk(300));
    let hold = m.try_reserve(&disk(400)).unwrap();
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (700, 400));
    m.set_held_present(CacheDisk, 250);
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (450, 400));
    let rest = m.try_reserve(&disk(400)).unwrap();
    let one = disk(1);
    let mut waiting = Task::new(m.admit(&one, never()));
    waiting.pending();
    m.set_held_present(CacheDisk, 300);
    assert_eq!(waiting.wakes(), 0);
    let over = m.try_reserve(&disk(1)).unwrap_err();
    let want = Over {
        resource: CacheDisk,
        budget: 800,
        held: 800,
        needed: 1,
        in_use: 800,
    };
    assert_eq!(over, want);
    m.set_held_present(CacheDisk, 10_000);
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (0, 800));
    drop(waiting);
    drop((hold, rest, cells));
}

/// On an account of holds, a listed lease marked in use, a census and a reservation made a fixed
/// lease count held and not in use; on any other account the same three count in use, as before.
/// Catches cells of a held entry, or a census of open entries, counted as holds, and holds a
/// fixed lease keeps in use.
#[test]
fn only_reservations_are_in_use_on_an_account_of_holds() {
    let builder =
        Manager::builder()
            .budget(CacheDisk, 1000, "test")
            .budget(Descriptors, 1000, "test");
    let (m, store, kind) = with(builder, 4);
    m.count_holds(CacheDisk);
    let id = store.add(&m, kind, disk(40).and(Descriptors, 4), 1);
    store.item(id).lease.set_in_use(true);
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (40, 0));
    assert_eq!(m.row(Descriptors).in_use, 4);
    store.item(id).lease.resize(CacheDisk, 50);
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (50, 0));
    store.item(id).lease.set_in_use(false);
    assert_eq!(m.row(Descriptors).in_use, 0);
    m.set_in_use(CacheDisk, 30);
    m.set_in_use(Descriptors, 3);
    assert_eq!((in_use(&m), m.row(Descriptors).in_use), (0, 3));
    let hold = m.try_reserve(&disk(20).and(Descriptors, 2)).unwrap();
    assert_eq!((in_use(&m), m.row(Descriptors).in_use), (20, 5));
    let fixed = hold.into_fixed();
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (70, 0));
    assert_eq!(m.row(Descriptors).in_use, 5);
    drop(fixed);
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (50, 0));
    store.remove(id);
    assert_eq!(held(&m, CacheDisk), 0);
}

/// A hold that does not fit is refused by `reserve` with nothing let go of: no item on the list
/// holds a hold, so none is asked about. Catches room made for a hold by closing entries, which
/// frees none of it.
#[test]
fn room_is_never_made_for_a_hold() {
    let (m, store, kind) = with(Manager::builder().budget(CacheDisk, 1000, "test"), 4);
    m.count_holds(CacheDisk);
    store.add(&m, kind, disk(900), 1);
    let first = m.reserve(&disk(800)).unwrap();
    let refused = m.reserve(&disk(1)).unwrap_err();
    assert_eq!(refused.why, Why::Full);
    assert_eq!((refused.held, refused.in_use), (1700, 800));
    assert!(store.asked().is_empty());
    assert!(store.calls().is_empty());
    drop(first);
}

/// A reservation absorbs another of its manager whole, with nothing charged again or released;
/// one of another manager is given back untouched. Catches a merge that charges twice, and one
/// that releases on the wrong manager.
#[test]
fn a_reservation_absorbs_another_of_its_manager_only() {
    let m = holds();
    let mut ledger = m.try_reserve(&disk(10)).unwrap();
    let more = m.try_reserve(&disk(30)).unwrap();
    ledger.absorb(more).unwrap();
    assert_eq!((ledger.charge(), in_use(&m)), (disk(40), 40));
    let other = holds();
    let theirs = other.try_reserve(&disk(5)).unwrap();
    let back = ledger.absorb(theirs).unwrap_err();
    assert_eq!((ledger.charge(), back.charge()), (disk(40), disk(5)));
    assert_eq!((in_use(&m), in_use(&other)), (40, 5));
    drop(ledger);
    assert_eq!(in_use(&m), 0);
}

/// The least budget at which a hold fits is found exactly, whatever moves the limit: with nothing
/// held 800 of a budget of 1000 fit and 801 need 1002 (1001 leaves a limit of 800); the holds count
/// and the cells kept do not; what cannot go, the share and the carve-outs each raise it by what
/// they take; and the budget it names admits the hold, one less does not. Catches a budget that
/// ignores the holds or counts the cells, one off by the rounding of the thousandths, and one that
/// leaves out the share, the carve-outs or what cannot go.
#[test]
fn the_budget_for_a_hold_is_the_least_at_which_it_fits() {
    let m = holds();
    assert_eq!(m.budget_for(CacheDisk, 800), Some(1000));
    assert_eq!(m.budget_for(CacheDisk, 801), Some(1002));
    let first = m.try_reserve(&disk(400)).unwrap();
    let kept = m.fixed(disk(700));
    assert_eq!(m.budget_for(CacheDisk, 0), Some(500));
    assert_eq!(m.budget_for(CacheDisk, 400), Some(1000));
    m.set_cannot_go(CacheDisk, 100);
    assert_eq!(m.budget_for(CacheDisk, 400), Some(1125));
    m.set_share(CacheDisk, 500);
    assert_eq!(m.budget_for(CacheDisk, 400), Some(2250));
    m.carve(CacheDisk, "test", 50);
    assert_eq!(m.budget_for(CacheDisk, 400), Some(2350));
    m.set_budget(CacheDisk, 2349);
    assert!(m.try_reserve(&disk(400)).is_err());
    m.set_budget(CacheDisk, 2350);
    let second = m.try_reserve(&disk(400)).unwrap();
    assert_eq!(m.budget_for(CacheDisk, 0), Some(2350));
    drop((first, second, kept));
}

/// No budget fits a hold past what the process's own limit leaves, nor one whose sum with the
/// holds does not fit a number: both are `None`, and a hold within the process's limit is still
/// named its budget. Catches a search that returns the largest budget it tried as if it fitted.
#[test]
fn no_budget_fits_a_hold_past_the_process_limit() {
    let m = Manager::builder()
        .budget(CacheDisk, 1000, "test")
        .process_limit(CacheDisk, 1000)
        .build();
    m.count_holds(CacheDisk);
    assert_eq!(m.budget_for(CacheDisk, 800), Some(1000));
    assert_eq!(m.budget_for(CacheDisk, 801), None);
    let one = m.try_reserve(&disk(1)).unwrap();
    assert_eq!(m.budget_for(CacheDisk, u64::MAX), None);
    drop(one);
}

/// A look at whether a hold fits charges nothing and counts as the admission does: 800 of a
/// budget of 1000 fit and 801 do not; the holds count and the cells kept do not; what cannot go
/// lowers it; and nothing is held or refused by the look. Catches a look that counts the cells, one
/// off by one at the limit, and one that charges or counts a refusal.
#[test]
fn a_look_at_whether_a_hold_fits_counts_as_the_admission_and_charges_nothing() {
    let m = holds();
    assert!(m.fits(CacheDisk, 800));
    assert!(!m.fits(CacheDisk, 801));
    let kept = m.fixed(disk(700));
    let hold = m.try_reserve(&disk(300)).unwrap();
    assert!(m.fits(CacheDisk, 500));
    assert!(!m.fits(CacheDisk, 501));
    m.set_cannot_go(CacheDisk, 100);
    assert!(m.fits(CacheDisk, 400));
    assert!(!m.fits(CacheDisk, 401));
    assert_eq!((held(&m, CacheDisk), in_use(&m)), (1000, 300));
    assert_eq!(m.row(CacheDisk).refusals, 0);
    drop((hold, kept));
}
