//! The opens of a holder whose mount was admitted as a whole (`InProcStore::open_as`, `pooled.rs`):
//! a new entry draws its charge from the pool of the holder's mount and is never refused, even
//! with the budget full of other entries in use; a pack open already gives back at once what the
//! pool held for it; an open beyond its pool, or with none, reserves as any open does; and a
//! holder's drop asks a mount that waits for room to make it again.
//!
//! Catches: a mount refused part way through its opens; a pack two mounts share charged twice; a
//! pool overrun charged past the budget; and a mount that waits on, holding nothing, while the
//! entries a closed mount let go of could make its room.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_limits::Resource::{Descriptors, Memory};
use tierstore_limits::{Charge, Manager, Owner, Refusal, Why};

use super::charge_tests::{charged, held};
use super::{MIB, pack, scratch, spec};
use crate::inproc::{FDS_PER_ENTRY, InProcStore, open_charge};

/// The holder whose mount the tests pool for, and the owner of its pool.
const MOUNT: HolderId = HolderId(7);

/// The charge of `n` new entries of 1 MiB.
fn entries(n: u64) -> Charge {
    let one = open_charge(MIB);
    Charge::of(Descriptors, n * one.get(Descriptors)).and(Memory, n * one.get(Memory))
}

/// A manager whose descriptor budget is `n` entries'.
fn budget(n: u64) -> Manager {
    Manager::builder()
        .budget(Descriptors, n * FDS_PER_ENTRY, "test")
        .build()
}

/// Opens `name` (1 MiB) in `s` for no holder, the entry held by the caller.
fn opened(s: &InProcStore, name: &str) -> Arc<dyn Entry> {
    s.open(&spec(name, MIB)).unwrap()
}

/// Opens `name` (1 MiB) in `s` on behalf of [`MOUNT`].
fn opened_as(s: &InProcStore, name: &str) -> Result<Arc<dyn Entry>, EntryError> {
    s.open_as(&spec(name, MIB), MOUNT)
}

/// Whether `r` is the refusal of a full descriptor budget of `n` entries: its resource, budget,
/// what is held (all of it) and what the entry needed, every item that holds it in use.
fn refused_full(r: &Result<Arc<dyn Entry>, EntryError>, n: u64) -> bool {
    let all = n * FDS_PER_ENTRY;
    matches!(r, Err(EntryError::Budget { refusal, .. }) if matches!(**refusal, Refusal {
        resource: Descriptors,
        budget,
        held,
        needed: FDS_PER_ENTRY,
        why: Why::Full,
        ..
    } if budget == all && held == all))
}

/// Asserts that a mount admitted for three entries opens all three, though the budget of six is
/// full (its pool and three entries in use that others hold) and an open for no holder is refused
/// with the full budget's numbers: each draw takes its entry's charge out of the pool, so the
/// budget holds six entries' descriptors throughout and the pool ends empty. Catches the outage's
/// shape: a mount admitted whole refused part way through its opens.
#[test]
fn admitted_mount_opens_every_pack_even_when_other_entries_fill_the_budget() {
    let dir = scratch("inproc-pooled-every-pack");
    let m = budget(6);
    let s = charged(&dir, &m);
    m.pool(Owner(MOUNT.0), m.try_reserve(&entries(3)).unwrap());
    let others: Vec<_> = ["o0", "o1", "o2"].map(|n| opened(&s, n)).into();
    assert!(refused_full(&s.open(&spec("o3", MIB)), 6));
    let mine: Vec<_> = ["m0", "m1", "m2"]
        .map(|n| opened_as(&s, n).expect("a draw is never refused"))
        .into();
    assert_eq!(held(&m, Descriptors), 6 * FDS_PER_ENTRY);
    assert_eq!(m.pooled(Owner(MOUNT.0)), Some(Charge::EMPTY));
    assert_eq!(s.opens_beyond_pool(), 0);
    m.refund_pool(Owner(MOUNT.0));
    drop((others, mine));
}

/// Asserts that an open on behalf of the mount of a pack open already gives the open entry and
/// gives back at once what the mount's pool held for it, so the budget holds the entry's
/// descriptors once; the pool keeps what it holds for the mount's other pack. Catches a pack two
/// mounts share charged once for its entry and again for the second mount's pool.
#[test]
fn an_open_as_of_an_open_pack_gives_its_part_of_the_pool_back() {
    let dir = scratch("inproc-pooled-open-pack");
    let m = budget(10);
    let s = charged(&dir, &m);
    let shared = opened(&s, "shared");
    m.pool(Owner(MOUNT.0), m.try_reserve(&entries(2)).unwrap());
    assert_eq!(held(&m, Descriptors), 3 * FDS_PER_ENTRY);
    let again = opened_as(&s, "shared").unwrap();
    assert_eq!(again.pack(), shared.pack());
    assert_eq!(held(&m, Descriptors), 2 * FDS_PER_ENTRY);
    assert_eq!(m.pooled(Owner(MOUNT.0)), Some(entries(1)));
    assert!(s.open(&spec("shared", 2 * MIB)).is_err());
    assert_eq!(m.pooled(Owner(MOUNT.0)), Some(entries(1)));
    m.refund_pool(Owner(MOUNT.0));
    assert_eq!(held(&m, Descriptors), FDS_PER_ENTRY);
}

/// Asserts that an open on behalf of a mount whose pool does not cover the entry (one descriptor
/// pooled) reserves as any open does: with the budget full of an entry in use it is refused with
/// the budget's numbers, the pool untouched; once that entry is unused it lets it go and opens.
/// Each such open is counted (`InProcStore::opens_beyond_pool`). Catches an estimate's overrun
/// drawn over the budget with no trace.
#[test]
fn an_open_as_beyond_its_pool_reserves_as_any_open_and_is_counted() {
    let dir = scratch("inproc-pooled-beyond");
    let m = budget(3);
    let s = charged(&dir, &m);
    let one = Charge::of(Descriptors, 1);
    m.pool(Owner(MOUNT.0), m.try_reserve(&one).unwrap());
    let held_entry = opened(&s, "p");
    let other = opened(&s, "q");
    let refused = opened_as(&s, "r").map(|_| "opened");
    assert!(
        matches!(&refused, Err(EntryError::Budget { refusal, .. }) if refusal.why == Why::Full),
        "{refused:?}"
    );
    assert_eq!(s.opens_beyond_pool(), 1);
    assert_eq!(m.pooled(Owner(MOUNT.0)), Some(one));
    drop(other);
    let r = opened_as(&s, "r").expect("room is made as for any open");
    assert_eq!(s.opens_beyond_pool(), 2);
    assert_eq!(m.pooled(Owner(MOUNT.0)), Some(one));
    assert!(s.entry(&pack("q")).is_none(), "the unused entry was let go");
    drop((held_entry, r));
}

/// Asserts that an open on behalf of a holder with no pool is an open: refused at a budget full
/// of entries in use, counted refused and not beyond a pool. Catches a holder with no mount
/// admitted whose open draws over the budget.
#[test]
fn an_open_as_with_no_pool_is_an_open() {
    let dir = scratch("inproc-pooled-none");
    let m = budget(1);
    let s = charged(&dir, &m);
    let first = opened(&s, "p");
    assert!(refused_full(&opened_as(&s, "q"), 1));
    assert_eq!((s.open_counts().refused, s.opens_beyond_pool()), (1, 0));
    drop(first);
}

/// Polls `future` once, with a waker that does nothing.
fn poll_once<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// Asserts that a mount waiting for an entry's descriptors, held by a closed mount's holder
/// (every entry in use), is admitted once that holder is dropped on its packs: the drop asks the
/// waiting request to make room again, which lets go of one of the entries now unused. Catches a
/// mount that waits on, holding nothing, until its deadline while unused entries hold its room.
#[test]
fn a_dropped_holder_asks_a_waiting_mount_to_make_room_again() {
    let dir = scratch("inproc-pooled-drop-wakes");
    let m = budget(2);
    let s = charged(&dir, &m);
    let closed = HolderId(3);
    for name in ["p", "q"] {
        let entry = opened(&s, name);
        assert_eq!(s.hold_groups(closed, &spec(name, MIB), &[0]).unwrap(), 1);
        drop(entry);
    }
    let need = Charge::of(Descriptors, FDS_PER_ENTRY);
    let mut admit = pin!(m.admit(&need, std::future::pending()));
    assert!(poll_once(admit.as_mut()).is_pending());
    assert_eq!(m.row(Descriptors).waits, 1);
    assert_eq!(s.drop_holder_on(closed, &[pack("p"), pack("q")]), 2);
    let Poll::Ready(admitted) = poll_once(admit.as_mut()) else {
        panic!("the waiting mount was not admitted after the holder's drop");
    };
    assert_eq!(admitted.unwrap().charge(), need);
    assert!(s.open_counts().open < 2, "an unused entry was let go");
}

/// Asserts the same of a holder dropped whole (`drop_holder`). Catches a drop of every pack of a
/// holder that leaves a waiting mount asleep.
#[test]
fn a_holder_dropped_whole_asks_a_waiting_mount_to_make_room_again() {
    let dir = scratch("inproc-pooled-drop-whole");
    let m = budget(1);
    let s = charged(&dir, &m);
    let closed = HolderId(4);
    let entry = opened(&s, "p");
    assert_eq!(s.hold_groups(closed, &spec("p", MIB), &[0]).unwrap(), 1);
    drop(entry);
    let need = Charge::of(Descriptors, FDS_PER_ENTRY);
    let mut admit = pin!(m.admit(&need, std::future::pending()));
    assert!(poll_once(admit.as_mut()).is_pending());
    assert_eq!(s.drop_holder(closed), 1);
    let Poll::Ready(admitted) = poll_once(admit.as_mut()) else {
        panic!("the waiting mount was not admitted after the holder's drop");
    };
    assert_eq!(admitted.unwrap().charge(), need);
}
