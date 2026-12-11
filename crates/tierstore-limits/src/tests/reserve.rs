//! `try_reserve`: all or nothing, within the budget used, counted, under contention.

use std::thread;

use super::held;
use crate::Resource::{CacheDisk, CacheReserved, Descriptors, Memory, OutboxBytes};
use crate::{Charge, Manager, Over, Refusal, Resource, Why};

/// A manager whose budgets are `budgets`.
fn manager(budgets: &[(Resource, u64)]) -> Manager {
    budgets
        .iter()
        .fold(Manager::builder(), |b, &(r, n)| b.budget(r, n, "test"))
        .build()
}

/// A charge that fits Memory but not Descriptors charges neither, and says which was over with
/// its numbers. Catches a reservation that keeps the parts that fitted.
#[test]
fn try_reserve_is_all_or_nothing_across_resources() {
    let m = manager(&[(Descriptors, 10), (Memory, 1000)]);
    let over = m
        .try_reserve(&Charge::of(Memory, 100).and(Descriptors, 11))
        .unwrap_err();
    assert_eq!(
        over,
        Over {
            resource: Descriptors,
            budget: 10,
            held: 0,
            needed: 11,
            in_use: 0
        }
    );
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 0));
    let fits = m
        .try_reserve(&Charge::of(Memory, 100).and(Descriptors, 10))
        .unwrap();
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (10, 100));
    drop(fits);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 0));
}

/// Tries a three-part charge whose part `failing` is over its budget, and checks nothing stays
/// charged, no peak moved, and only the failing resource counts a refusal.
fn rolls_back(failing: Resource) {
    let parts = [Descriptors, Memory, CacheDisk];
    let m = manager(&[(Descriptors, 10), (Memory, 10), (CacheDisk, 10)]);
    let charge = parts.iter().fold(Charge::EMPTY, |c, &r| {
        c.and(r, if r == failing { 11 } else { 1 })
    });
    let over = m.try_reserve(&charge).unwrap_err();
    assert_eq!(over.resource, failing);
    for r in parts {
        let row = m.row(r);
        assert_eq!((row.held, row.in_use, row.in_use_peak), (0, 0, 0), "{r}");
        assert_eq!(row.refusals, u64::from(r == failing), "{r}");
    }
}

/// The first part over: nothing was charged before it. Catches a rollback that releases a part
/// it never charged (an account below zero).
#[test]
fn try_reserve_rolls_back_when_the_first_part_fails() {
    rolls_back(Descriptors);
}

/// A middle part over: the part before it is released. Catches a rollback that misses it.
#[test]
fn try_reserve_rolls_back_when_a_middle_part_fails() {
    rolls_back(Memory);
}

/// The last part over: both parts before it are released.
#[test]
fn try_reserve_rolls_back_when_the_last_part_fails() {
    rolls_back(CacheDisk);
}

/// Eight threads reserve and drop a charge of 3 a thousand times each against a budget of 10:
/// no sample of `held` taken while a reservation is held passes the budget, and all is released
/// at the end. Catches a check-then-add race that lets two reservations past one free slot.
#[test]
fn concurrent_reserves_never_pass_the_budget() {
    let m = manager(&[(Descriptors, 10)]);
    let charge = Charge::of(Descriptors, 3);
    let granted: u64 = thread::scope(|s| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let m = m.clone();
                s.spawn(move || {
                    let mut granted = 0u64;
                    for _ in 0..1000 {
                        if let Ok(reservation) = m.try_reserve(&charge) {
                            assert!(held(&m, Descriptors) <= 10);
                            granted += 1;
                            drop(reservation);
                        }
                    }
                    granted
                })
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).sum()
    });
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use), (0, 0));
    assert!(granted > 0);
    assert_eq!(granted + row.refusals, 8000);
    assert!(row.in_use_peak <= 9);
}

/// The peak is the highest in use seen, kept after what made it is released. Catches a peak
/// that follows the current value down, or one that misses a charge.
#[test]
fn peak_is_the_highest_held_seen() {
    let m = manager(&[(Descriptors, 100)]);
    let five = m.try_reserve(&Charge::of(Descriptors, 5)).unwrap();
    let three = m.try_reserve(&Charge::of(Descriptors, 3)).unwrap();
    drop(five);
    let two = m.try_reserve(&Charge::of(Descriptors, 2)).unwrap();
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use_peak), (5, 8));
    drop((three, two));
    assert_eq!(m.row(Descriptors).in_use_peak, 8);
}

/// The refusal text names the resource, its budget, what is held and in use, what was needed and
/// why, word for word. Catches a refusal that drops a number an operator needs.
#[test]
fn refusal_names_resource_budget_held_needed() {
    let refusal = Refusal {
        resource: Descriptors,
        budget: 12000,
        held: 11990,
        needed: 15,
        in_use: 11980,
        why: Why::Full,
    };
    assert_eq!(
        refusal.to_string(),
        "descriptors: budget 12000, held 11990 (11980 in use), needed 15: every item that holds \
         it is in use"
    );
    let m = manager(&[(Descriptors, 10)]);
    let _eight = m.try_reserve(&Charge::of(Descriptors, 8)).unwrap();
    let over = m.try_reserve(&Charge::of(Descriptors, 5)).unwrap_err();
    assert_eq!(
        over.to_string(),
        "descriptors: budget 10, held 8 (8 in use), needed 5"
    );
    assert_eq!(
        over.refusal(Why::QueueFull {
            waiting: 2,
            limit: 2
        }),
        Refusal {
            resource: Descriptors,
            budget: 10,
            held: 8,
            needed: 5,
            in_use: 8,
            why: Why::QueueFull {
                waiting: 2,
                limit: 2
            },
        }
    );
    assert_ne!(Why::Full, Why::WaitedOut);
    assert_eq!(
        over.refusal(Why::WaitedOut).to_string(),
        "descriptors: budget 10, held 8 (8 in use), needed 5: the request waited for room and \
         gave up"
    );
}

/// Each reason reads as itself. Catches a reason whose text names another, or drops the queue's
/// numbers.
#[test]
fn every_why_is_displayed() {
    assert_eq!(Why::Full.to_string(), "every item that holds it is in use");
    assert_eq!(
        Why::QueueFull {
            waiting: 64,
            limit: 64
        }
        .to_string(),
        "the queue of requests that wait for it is full (64 waiting, limit 64)"
    );
    assert_eq!(
        Why::WaitedOut.to_string(),
        "the request waited for room and gave up"
    );
}

/// Each refused try counts one refusal, of the resource that was over alone; a reservation that
/// fits counts none. Catches a refusal counted per part, per retry of the atomic update, or not
/// at all.
#[test]
fn refusals_total_counts_each_refusal_once() {
    let m = manager(&[(Descriptors, 10), (Memory, 10)]);
    let _fits = m.try_reserve(&Charge::of(Descriptors, 10)).unwrap();
    assert_eq!(m.row(Descriptors).refusals, 0);
    m.try_reserve(&Charge::of(Descriptors, 1).and(Memory, 1))
        .unwrap_err();
    m.try_reserve(&Charge::of(Descriptors, 1)).unwrap_err();
    assert_eq!(m.row(Descriptors).refusals, 2);
    assert_eq!(m.row(Memory).refusals, 0);
}

/// Reservations of CacheReserved stop at 900 thousandths of its budget, while a fixed lease, which
/// holds what the process already has, is charged past it. Catches an admission limit applied to
/// what is already held, or not applied to reservations.
#[test]
fn admit_permille_limits_reservations_not_leases() {
    let m = Manager::builder()
        .budget(CacheReserved, 1000, "test")
        .admit_permille(CacheReserved, 900)
        .build();
    let _most = m.try_reserve(&Charge::of(CacheReserved, 900)).unwrap();
    let over = m.try_reserve(&Charge::of(CacheReserved, 1)).unwrap_err();
    assert_eq!((over.budget, over.held, over.needed), (900, 900, 1));
    let lease = m.fixed(Charge::of(CacheReserved, 100));
    assert_eq!(held(&m, CacheReserved), 1000);
    lease.resize(CacheReserved, 150);
    assert_eq!(held(&m, CacheReserved), 1050);
    assert_eq!(m.row(CacheReserved).budget, 1000);
}

/// Without a setting, CacheReserved admits 900 thousandths and the other resources the whole
/// budget; a setting over 1000 is the whole budget. Catches the design's 900 lost by default.
#[test]
fn cache_reserved_admits_900_permille_by_default() {
    let m = manager(&[(CacheReserved, 1000), (CacheDisk, 1000)]);
    m.try_reserve(&Charge::of(CacheReserved, 901)).unwrap_err();
    let _all = m.try_reserve(&Charge::of(CacheDisk, 1000)).unwrap();
    let wide = Manager::builder()
        .budget(Memory, 10, "test")
        .admit_permille(Memory, 2000)
        .build();
    wide.try_reserve(&Charge::of(Memory, 11)).unwrap_err();
    let _ten = wide.try_reserve(&Charge::of(Memory, 10)).unwrap();
}

/// The budget used is the share's thousandths of the budget: half at 500, nothing at 0, all at
/// 1000 and above, with no overflow of an unlimited budget. Catches a share that is not applied,
/// or applied to what is held instead of the budget.
#[test]
fn set_share_scales_the_budget_used() {
    let m = manager(&[(Descriptors, 1000)]);
    m.set_share(Descriptors, 500);
    assert_eq!(m.row(Descriptors).budget, 500);
    m.try_reserve(&Charge::of(Descriptors, 501)).unwrap_err();
    drop(m.try_reserve(&Charge::of(Descriptors, 500)).unwrap());
    m.set_share(Descriptors, 0);
    assert_eq!(m.row(Descriptors).budget, 0);
    m.try_reserve(&Charge::of(Descriptors, 1)).unwrap_err();
    m.set_share(Descriptors, 1000);
    assert_eq!(m.row(Descriptors).budget, 1000);
    m.set_share(Descriptors, 2000);
    assert_eq!(m.row(Descriptors).budget, 1000);
    m.set_budget(Descriptors, 40);
    assert_eq!(m.row(Descriptors).budget, 40);
    let unlimited = Manager::unlimited();
    unlimited.set_share(Memory, 500);
    assert_eq!(unlimited.row(Memory).budget, u64::MAX / 2);
}

/// A budget of 0 refuses every charge of the resource but lets an empty charge through. Catches
/// an off-by-one at the edge (`held + needed <= budget`).
#[test]
fn a_zero_budget_refuses_every_charge() {
    let m = manager(&[(Memory, 0)]);
    let over = m.try_reserve(&Charge::of(Memory, 1)).unwrap_err();
    assert_eq!((over.budget, over.held, over.needed), (0, 0, 1));
    let nothing = m.try_reserve(&Charge::EMPTY).unwrap();
    assert!(nothing.charge().is_empty());
}

/// A census's sampled in-use part adds to the exact one and raises the peak; setting it lower
/// lowers in use and not the peak. Catches a sample that overwrites the exact count.
#[test]
fn set_in_use_adds_a_sampled_part() {
    let m = manager(&[(Descriptors, 100)]);
    let _two = m.try_reserve(&Charge::of(Descriptors, 2)).unwrap();
    m.set_in_use(Descriptors, 5);
    let row = m.row(Descriptors);
    assert_eq!(
        (row.held, row.in_use, row.unused, row.in_use_peak),
        (2, 7, 0, 7)
    );
    m.set_in_use(Descriptors, 0);
    let row = m.row(Descriptors);
    assert_eq!((row.in_use, row.in_use_peak), (2, 7));
}

/// `held` says what the account holds as reservations and fixed leases come and go, and reads it
/// without the manager's lock. Catches a holder (the cache's admission) whose gauge of the bytes
/// reserved disagrees with the account, and a read that takes the lock on every release.
#[test]
fn held_follows_the_account_and_takes_no_lock() {
    let m = manager(&[(CacheReserved, 1000)]);
    let locks = m.inner_locks();
    let reserved = m.try_reserve(&Charge::of(CacheReserved, 300)).unwrap();
    assert_eq!(m.held(CacheReserved), 300);
    let lease = m.fixed(Charge::of(CacheReserved, 50));
    assert_eq!(m.held(CacheReserved), 350);
    assert_eq!(m.held(CacheDisk), 0, "another account");
    drop(reserved);
    assert_eq!(m.held(CacheReserved), 50);
    drop(lease);
    assert_eq!(m.held(CacheReserved), 0);
    assert_eq!(m.inner_locks(), locks, "no read or release took the lock");
}

/// A bound set after the manager is made takes the place of the builder's: the budget, the
/// thousandths of it a reservation may fill, and the source the export names, for a resource
/// nothing had charged. A fixed lease is charged past the admission limit, and a lower bound set
/// later refuses what the first let in. Catches an admission limit read once at build, or a
/// source left as the builder's.
#[test]
fn a_bound_set_after_the_build_budgets_admits_and_names_its_source() {
    let m = Manager::builder().build();
    assert!(m.snapshot().rows.is_empty());
    m.set_bound(OutboxBytes, 1000, 800, "outbox.budget");
    let row = m.row(OutboxBytes);
    assert_eq!((row.budget, row.source.as_str()), (1000, "outbox.budget"));
    assert_eq!(m.snapshot().rows.len(), 1, "exported once bounded");
    let fits = m.try_reserve(&Charge::of(OutboxBytes, 800)).unwrap();
    let over = m.try_reserve(&Charge::of(OutboxBytes, 1)).unwrap_err();
    assert_eq!((over.budget, over.held, over.needed), (800, 800, 1));
    let past = m.fixed(Charge::of(OutboxBytes, 150));
    assert_eq!(held(&m, OutboxBytes), 950);
    drop((fits, past));
    m.set_bound(OutboxBytes, 100, 1500, "lowered");
    let whole = m.try_reserve(&Charge::of(OutboxBytes, 100)).unwrap();
    let over = m.try_reserve(&Charge::of(OutboxBytes, 1)).unwrap_err();
    assert_eq!(
        over.budget, 100,
        "an admission past the whole budget is the whole budget"
    );
    assert_eq!(m.row(OutboxBytes).source, "lowered");
    drop(whole);
}
