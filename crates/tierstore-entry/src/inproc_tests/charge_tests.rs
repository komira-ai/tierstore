//! What an in-process store's entries are charged on the resource manager it is given
//! ([`InProcStore::with_limits`]): the descriptors and the memory each open entry holds, the cache
//! bytes of its cells that count as use (a tally each cell transition keeps), the bytes of each
//! closed entry's files on a charge of its own, and the in-use part a holder makes exact. The
//! manager bounds nothing here: what an open does is unchanged.
//!
//! Catches: an entry charged nothing or the wrong count of descriptors or bytes of memory; a
//! charge released before the entry's descriptors close, or at a removal while a reference still
//! holds the entry; a tally of the cells that drifts from their count; a let-go entry still charged
//! its descriptors, or charged its cache bytes twice (once open, once closed); an entry opened again
//! charged both as open and as closed; and an entry a holder holds, whole or by a group, counted in
//! use only at the next census.

use std::fs::File;
use std::sync::{Arc, Mutex};

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{ClaimedCell, Entry, EntryStore, EvictStep, Settle};
use tierstore_fetch_api::fake::MemCounters;
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::page::{CounterRegion, StatePageLayout};
use tierstore_journal::FileKind;
use tierstore_limits::Resource::{CacheDisk, Descriptors, Memory};
use tierstore_limits::{MANAGER_ITEM_BYTES, Manager, Resource};
use tierstore_testkit::dir::TestDir;

use super::{BOOT, MIB, byte, cell_bytes, open, pack, publish, run, scratch, spec, store};
use crate::inproc::{FDS_PER_ENTRY, InProcEntry, InProcStore, memory_of};

/// A store of `dir` charging its entries on `manager`.
pub(super) fn charged(dir: &TestDir, manager: &Manager) -> InProcStore {
    store(dir, Some(BOOT)).with_limits(manager.clone())
}

/// What `manager` holds of `resource`.
pub(super) fn held(manager: &Manager, resource: Resource) -> u64 {
    manager.row(resource).held
}

/// Asserts that each open entry is charged three descriptors on Linux (its data file read-write,
/// the read-only descriptor it passes to mounts, and its state memfd), counted held and not in
/// use while nothing holds it, and the manager the store charges is the one it was given.
#[cfg(target_os = "linux")]
#[test]
fn entry_charges_three_descriptors_on_linux() {
    let dir = scratch("inproc-charge-fds");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    assert_eq!(FDS_PER_ENTRY, 3);
    let _p = open(&s, "p", 2 * MIB);
    assert_eq!(held(&m, Descriptors), 3);
    let _q = open(&s, "q", MIB);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use), (6, 0));
    assert_eq!(s.limits().row(Descriptors).held, 6);
}

/// Asserts that each open entry is charged one descriptor on macOS, its data file: its cells are
/// on the heap and it passes no descriptor.
#[cfg(target_os = "macos")]
#[test]
fn entry_charges_one_descriptor_on_macos() {
    let dir = scratch("inproc-charge-fds-macos");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    assert_eq!(FDS_PER_ENTRY, 1);
    let p = open(&s, "p", 2 * MIB);
    assert!(p.fds().is_none());
    assert_eq!(held(&m, Descriptors), 1);
}

/// Asserts that an entry is charged the memory its layout takes, the state memfd's pages and a
/// reader counter per 16-cell group on Linux (a byte per cell and an epoch and a counter per group
/// on the heap on macOS), for a pack of one cell, of 17 cells (two groups) and of 4,096 cells, and
/// that the manager holds their sum and its own bytes for each entry on its list.
#[test]
fn memory_charge_follows_the_layout() {
    let dir = scratch("inproc-charge-memory");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    #[cfg(target_os = "linux")]
    let expected = [4096 + 4, 4096 + 8, 8192 + 1024];
    #[cfg(not(target_os = "linux"))]
    let expected = [1 + 8, 17 + 16, 4096 + 2048];
    let sizes = [1, 16 * MIB + 1, 4096 * MIB];
    let mut entries = Vec::new();
    for (n, (size, bytes)) in sizes.into_iter().zip(expected).enumerate() {
        let layout = StatePageLayout::for_pack(size).unwrap();
        assert_eq!(memory_of(&layout), bytes, "pack {n}");
        let e = open(&s, &format!("p{n}"), size);
        assert_eq!(e.charge().get(Memory), bytes, "pack {n}");
        entries.push(e);
    }
    assert_eq!(
        held(&m, Memory),
        expected.iter().sum::<u64>() + 3 * MANAGER_ITEM_BYTES
    );
    drop(entries);
    assert_eq!(s.drop_unused(), 3);
    assert_eq!(held(&m, Memory), 0);
}

/// Asserts that the charge of an entry is released only after the entry's descriptors have
/// closed: at the moment the lease is about to be released, the entry's data file is no longer
/// locked (a fresh open of it takes the lock) and its files are dropped, while the manager still
/// holds the entry's descriptors; once released, it holds none. Catches a lease declared before
/// the files (released while the descriptors are still open), which would let a new open be
/// admitted against descriptors not yet closed.
#[test]
fn lease_is_released_after_the_descriptors_close() {
    let dir = scratch("inproc-charge-release-order");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let e = open(&s, "p", 2 * MIB);
    let (data, files) = (e.path(FileKind::Data), e.files_weak());
    let seen = Arc::new(Mutex::new(None));
    let (at_release, manager) = (seen.clone(), m.clone());
    e.charged().on_release(move || {
        let unlocked = File::open(&data).unwrap().try_lock().is_ok();
        let closed = files.upgrade().is_none();
        *at_release.lock().unwrap() = Some((unlocked, closed, held(&manager, Descriptors)));
    });
    drop(e);
    assert_eq!(*seen.lock().unwrap(), None, "the map still holds the entry");
    assert_eq!(s.drop_unused(), 1);
    assert_eq!(*seen.lock().unwrap(), Some((true, true, FDS_PER_ENTRY)));
    assert_eq!(held(&m, Descriptors), 0);
}

/// Asserts that a removed entry stays charged while a reference to it lives (its descriptors are
/// still open), and is released when the last reference drops; a removed entry is not counted
/// closed. Catches a charge released at the removal, under the descriptors a fill still holds.
#[test]
fn charge_is_released_when_the_last_arc_drops_not_at_remove() {
    let dir = scratch("inproc-charge-last-arc");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let e = open(&s, "p", 2 * MIB);
    publish(&e, 0, 1);
    assert_eq!(held(&m, CacheDisk), MIB);
    assert!(s.remove(&pack("p")).unwrap());
    assert_eq!(
        [Descriptors, CacheDisk].map(|r| held(&m, r)),
        [FDS_PER_ENTRY, MIB]
    );
    assert_eq!(s.closed_bytes(), 0);
    drop(e);
    assert_eq!(
        [Descriptors, Memory, CacheDisk].map(|r| held(&m, r)),
        [0, 0, 0]
    );
}

/// The cell transitions the tally test runs, one per number.
#[derive(Debug, Clone, Copy)]
enum Op {
    Claim(u32, u32),
    Abandon(u32),
    Publish(u32),
    Bad(u32),
    Evict(u32, EvictStep),
    Settle(u32, Settle),
    Recheck(u32),
    Commit,
}

/// The `n`th number of a fixed sequence (a linear congruential generator): the same sequence on
/// every run.
fn next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

/// The operation `n` names on a pack of `cells` cells, at the cell `cell`.
fn op(n: u64, cell: u32, cells: u32) -> Op {
    match n % 12 {
        0 => Op::Claim(cell, 1 + cell % 3),
        1 => Op::Abandon(cell),
        2 | 3 => Op::Publish(cell),
        4 => Op::Bad(cell),
        5 => Op::Evict(cell, EvictStep::Begin),
        6 => Op::Evict(cell, EvictStep::Abort),
        7 => Op::Evict(cell, EvictStep::Finish),
        8 => Op::Settle(cell, Settle::RecheckOk),
        9 => Op::Settle(cell, Settle::RecheckFailed),
        10 => Op::Settle(cell, Settle::ExpireBad),
        _ if cell * 2 < cells => Op::Recheck(cell),
        _ => Op::Commit,
    }
}

/// Asserts that after each of 600 transitions of a fixed pseudo-random sequence (claims, abandons,
/// publishes, marks bad, the evictor's three steps, settles, cells made `recheck` and commits, each
/// on a cell in any state, so that many CAS lose), the entry's tally of the cells that count as use
/// equals the count of its cells, and the manager holds a whole cell of cache bytes for each; and
/// that every kind of transition was won at least once. Catches a transition into or out of
/// `present`, `claimed` or `recheck` that the tally misses or counts twice, and a lost CAS counted.
#[test]
fn used_cells_tally_matches_counts_after_random_ops() {
    let dir = scratch("inproc-charge-tally");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let cells = 16;
    let e = open(&s, "p", u64::from(cells) * MIB);
    let mut state = 7;
    let mut won = [0u32; 8];
    for i in 0..600 {
        let n = next(&mut state);
        let cell = u32::try_from(next(&mut state) % u64::from(cells)).unwrap();
        let op = op(n, cell, cells);
        let (kind, ok) = match op {
            Op::Claim(first, count) => (0, !e.claim(run(first, count)).is_empty()),
            Op::Abandon(c) => {
                let before = e.counts();
                e.abandon(ClaimedCell::won(c));
                (1, e.counts() != before)
            }
            Op::Publish(c) => (
                2,
                e.publish(ClaimedCell::won(c), &cell_bytes(&e, c, 9))
                    .is_ok(),
            ),
            Op::Bad(c) => {
                let before = e.counts();
                e.mark_bad(ClaimedCell::won(c));
                (3, e.counts() != before)
            }
            Op::Evict(c, step) => (4, e.evict_cell_cas(c, step)),
            Op::Settle(c, how) => (5, e.settle(c, how)),
            Op::Recheck(c) => {
                e.force(c, byte(CellState::Recheck));
                (6, true)
            }
            Op::Commit => (7, e.commit_batch().is_ok()),
        };
        won[kind] += u32::from(ok);
        let used = e.counts().used();
        assert_eq!(e.used_cells(), used, "after op {i}: {op:?}");
        assert_eq!(held(&m, CacheDisk), used * MIB, "after op {i}: {op:?}");
    }
    assert!(won.iter().all(|&n| n > 0), "every kind of op won: {won:?}");
}

/// Asserts that an entry let go of keeps only the bytes of its files charged, on the closed
/// record's own charge: no descriptor, no memory, and the cache's bytes exactly the closed
/// entries' bytes, whether it was let go with a fold of its journal or dropped without one.
/// Catches a let-go that leaves the open entry's charge behind, or that charges the cache bytes
/// both as open and as closed.
#[test]
fn a_let_go_entry_keeps_only_its_closed_bytes_charged() {
    let dir = scratch("inproc-charge-let-go");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let p = open(&s, "p", 4 * MIB);
    publish(&p, 0, 1);
    publish(&p, 2, 3);
    p.commit_batch().unwrap();
    drop(p);
    assert_eq!(s.let_go_unused().unwrap(), 1);
    let folded = s.closed_bytes();
    assert!(folded >= 2 * MIB, "{folded}");
    assert_eq!(
        [Descriptors, Memory, CacheDisk].map(|r| held(&m, r)),
        [0, 0, folded]
    );
    let q = open(&s, "q", 2 * MIB);
    publish(&q, 1, 4);
    q.commit_batch().unwrap();
    drop(q);
    assert_eq!(s.drop_unused(), 1);
    assert!(s.closed_bytes() > folded);
    assert_eq!(
        [Descriptors, Memory, CacheDisk].map(|r| held(&m, r)),
        [0, 0, s.closed_bytes()]
    );
}

/// Asserts that opening a closed entry again replaces the closed record's charge by the open
/// entry's: the cache's bytes are then the open entry's cells alone, never its cells and its
/// closed files together. Catches a reopen that charges the entry twice.
#[test]
fn reopening_a_closed_entry_does_not_double_charge() {
    let dir = scratch("inproc-charge-reopen");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let p = open(&s, "p", 4 * MIB);
    publish(&p, 0, 1);
    publish(&p, 2, 3);
    p.commit_batch().unwrap();
    drop(p);
    assert_eq!(s.let_go_unused().unwrap(), 1);
    assert_eq!(held(&m, CacheDisk), s.closed_bytes());
    let p = open(&s, "p", 4 * MIB);
    assert_eq!(s.closed_bytes(), 0);
    assert_eq!(p.used_cells(), 2);
    assert_eq!(
        [Descriptors, CacheDisk].map(|r| held(&m, r)),
        [FDS_PER_ENTRY, 2 * MIB]
    );
}

/// Asserts that an entry an earlier process left is charged the bytes of its files once counted,
/// that opening it replaces that charge by the open entry's, and that a removal of a closed entry
/// releases its charge. Catches entries left on the volume that no account holds, and a removal
/// that leaves their bytes charged.
#[test]
fn an_entry_left_by_an_earlier_process_is_charged_until_opened_or_removed() {
    let dir = scratch("inproc-charge-left");
    {
        let first = store(&dir, Some(BOOT));
        for name in ["p", "q"] {
            let e = open(&first, name, 2 * MIB);
            publish(&e, 0, 1);
            e.commit_batch().unwrap();
        }
        // Dropped with its entries open: a process that ended.
    }
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let left = s.count_left();
    assert_eq!(left.entries, 2);
    assert_eq!(held(&m, CacheDisk), left.bytes);
    let p = open(&s, "p", 2 * MIB);
    assert_eq!(p.used_cells(), 1);
    assert_eq!(held(&m, CacheDisk), s.closed_bytes() + MIB);
    let removed = s.remove_closed(u64::MAX);
    assert_eq!(removed.entries, 1);
    assert_eq!(held(&m, CacheDisk), MIB);
}

/// Asserts that an entry's charge counts in use exactly while a holder holds it, by holds and
/// releases and by a holder's attachment and its drop, however many holds one holder has or
/// holders there are, with no census; and that the in-use memory is the held entry's alone.
/// Catches an in-use gauge that waits for a sweep's census to see a mount's holds, and one that
/// drops a held entry from in use at the first of its holders' releases.
#[test]
fn in_use_counts_holders_exactly() {
    let dir = scratch("inproc-charge-holders");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let p = open(&s, "p", MIB);
    let q = open(&s, "q", MIB);
    let in_use = |r| m.row(r).in_use;
    assert_eq!(in_use(Descriptors), 0);
    let (one, two, three) = (HolderId(1), HolderId(2), HolderId(3));
    p.hold(one);
    p.hold(one);
    p.hold(two);
    assert_eq!(in_use(Descriptors), FDS_PER_ENTRY);
    assert_eq!(in_use(Memory), p.charge().get(Memory));
    assert!(p.release(one));
    assert!(p.release(one));
    assert_eq!(in_use(Descriptors), FDS_PER_ENTRY, "two still holds it");
    assert!(!p.release(one));
    assert!(p.release(two));
    assert_eq!((in_use(Descriptors), in_use(Memory)), (0, 0));
    s.register_holder(three, Arc::new(MemCounters::new(64)))
        .unwrap();
    let region = CounterRegion {
        offset: 0,
        groups: 1,
    };
    s.attach(&pack("q"), three, region).unwrap();
    assert_eq!(in_use(Descriptors), FDS_PER_ENTRY);
    assert_eq!(s.drop_holder(three), 1);
    assert_eq!(in_use(Descriptors), 0);
    assert_eq!(held(&m, Descriptors), 2 * FDS_PER_ENTRY);
    assert!(format!("{q:?}").contains("charged: Charged { used: 0, lease: Lease"));
    let shown = format!("{s:?}");
    assert!(shown.contains("manager: Manager"), "{shown}");
    assert!(shown.contains("entries: OpenEntries"), "{shown}");
}

/// Asserts that a hold of groups alone makes an entry's descriptors and memory in use at once,
/// with no census: for a group of an open entry, past the end of a hold of the whole entry by the
/// same holder, and for a hold by name that the entry takes when its pack is opened; and that the
/// end of the holder makes them not in use again. Catches a charge marked in use only by holds of
/// whole entries, which a census would let go while a job still reads the held groups.
#[test]
fn in_use_counts_holders_of_groups_exactly() {
    let dir = scratch("inproc-charge-groups");
    let m = Manager::unlimited();
    let s = charged(&dir, &m);
    let p = open(&s, "p", MIB);
    let in_use = |r| m.row(r).in_use;
    let (one, two) = (HolderId(1), HolderId(2));
    assert_eq!(s.hold_groups(one, &spec("p", MIB), &[0]).unwrap(), 1);
    assert_eq!(in_use(Descriptors), FDS_PER_ENTRY);
    assert_eq!(in_use(Memory), p.charge().get(Memory));
    p.hold(one);
    assert!(p.release(one));
    assert_eq!(
        (in_use(Descriptors), in_use(Memory)),
        (FDS_PER_ENTRY, p.charge().get(Memory)),
        "the hold of its group stays"
    );
    assert_eq!(s.hold_groups(two, &spec("q", MIB), &[0]).unwrap(), 1);
    assert_eq!(
        in_use(Descriptors),
        FDS_PER_ENTRY,
        "a hold by name opens nothing"
    );
    let q = open(&s, "q", MIB);
    assert_eq!(
        in_use(Descriptors),
        2 * FDS_PER_ENTRY,
        "the opened entry takes it"
    );
    assert_eq!(s.drop_holder(one), 1);
    assert_eq!(in_use(Descriptors), FDS_PER_ENTRY);
    assert_eq!(s.drop_holder(two), 1);
    assert_eq!((in_use(Descriptors), in_use(Memory)), (0, 0));
    assert_eq!(held(&m, Descriptors), 2 * FDS_PER_ENTRY, "both still open");
    drop((p, q));
}

/// Asserts that a sweep that reaches an entry removed from the store while a reference still
/// holds it, its pack opened again since, leaves the newer entry of the pack alone for it (answered
/// busy) and lets go of the newer entry only by its own turn on the list. Catches a let-go that
/// finds an entry by its pack alone and closes the one a reader has just opened.
#[test]
fn a_let_go_never_takes_a_newer_entry_of_the_pack() {
    let dir = scratch("inproc-charge-newer");
    let m = Manager::builder()
        .budget(Descriptors, 2 * FDS_PER_ENTRY, "test")
        .build();
    let s = charged(&dir, &m);
    let old = open(&s, "p", MIB);
    old.touch(1, 0);
    assert!(s.remove(&pack("p")).unwrap());
    let new = open(&s, "p", MIB);
    new.touch(5, 0);
    assert!(!Arc::ptr_eq(&old, &new));
    drop(new);
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (1, 1));
    assert!(
        s.get(&pack("p")).is_none(),
        "the newer entry, let go by its own turn"
    );
    assert_eq!(
        held(&m, Descriptors),
        FDS_PER_ENTRY,
        "the removed one, still referenced"
    );
    drop(old);
    assert_eq!(held(&m, Descriptors), 0);
}

/// Four open entries on a manager whose descriptor budget they fill: `held` (a holder holds it),
/// `pinned` (a reference holds it), and `old` and `new`, unused, `old` used first.
fn four_entries(dir: &TestDir, m: &Manager) -> (InProcStore, [Arc<InProcEntry>; 2]) {
    let s = charged(dir, m);
    let names = ["held", "pinned", "old", "new"];
    let entries = names.map(|n| open(&s, n, MIB));
    for (at, e) in [10, 20, 1, 30].into_iter().zip(&entries) {
        e.touch(at, 0);
    }
    entries[0].hold(HolderId(1));
    let [held, pinned, ..] = entries;
    (s, [held, pinned])
}

/// Asserts that a sweep over the store's entries lets go of the least recently used unused entry
/// alone, down to the sweep's low mark, and that the gauges then split what is held into in use
/// (the held entry exactly, the referenced one by the census) and unused (the one unused entry
/// left). Catches a sweep that lets go of an entry in use, and gauges that count every entry held
/// as unused.
#[test]
fn gauges_split_held_into_in_use_and_unused_after_a_sweep() {
    let dir = scratch("inproc-charge-gauges");
    let m = Manager::builder()
        .budget(Descriptors, 4 * FDS_PER_ENTRY, "test")
        .build();
    let (s, _kept) = four_entries(&dir, &m);
    let report = m.sweep();
    assert_eq!(report.let_go, 1);
    assert!(s.get(&pack("old")).is_none());
    assert!(s.get(&pack("new")).is_some());
    let row = m.row(Descriptors);
    assert_eq!(
        (row.held, row.in_use, row.unused),
        (3 * FDS_PER_ENTRY, 2 * FDS_PER_ENTRY, FDS_PER_ENTRY)
    );
    assert_eq!(
        s.count_left().entries,
        0,
        "the let-go entry is counted closed"
    );
    assert_eq!(held(&m, CacheDisk), s.closed_bytes());
}

/// Asserts that an entry taken into use between the sweep's look and its let-go is kept and
/// answered busy: it stays open and charged. Catches a let-go that drops an entry a reader has
/// just taken.
#[test]
fn an_entry_taken_before_the_let_go_is_busy() {
    let dir = scratch("inproc-charge-busy");
    let m = Manager::builder()
        .budget(Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let s = charged(&dir, &m);
    let e = open(&s, "p", MIB);
    let weak = Arc::downgrade(&e);
    drop(e);
    let taken = Arc::new(Mutex::new(None));
    let stash = taken.clone();
    s.kind()
        .before_let_go(move || *stash.lock().unwrap() = weak.upgrade());
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (0, 1));
    assert!(taken.lock().unwrap().is_some());
    assert!(s.get(&pack("p")).is_some());
    assert_eq!(held(&m, Descriptors), FDS_PER_ENTRY);
}

/// Asserts that a sweep for the cache's bytes lets go of no entry, used or not: the evictor alone
/// frees the cache's bytes, and a let-go would free none. Catches a sweep for disk space that
/// closes entries.
#[test]
fn a_sweep_for_cache_bytes_lets_go_of_no_entry() {
    let dir = scratch("inproc-charge-disk-sweep");
    let m = Manager::builder().budget(CacheDisk, MIB, "test").build();
    let s = charged(&dir, &m);
    let e = open(&s, "p", 2 * MIB);
    publish(&e, 0, 1);
    drop(e);
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (0, 1));
    assert!(s.get(&pack("p")).is_some());
    assert_eq!(held(&m, CacheDisk), MIB);
    assert_eq!(m.row(CacheDisk).in_use, MIB, "the census counts it in use");
    assert_eq!(m.row(CacheDisk).unused, 0);
}

/// Asserts that an entry a holder holds is never let go, though nothing but the store references
/// it: its hold, not a reference, keeps it in use. Catches an in-use test that counts references
/// alone and closes an entry a mount holds.
#[test]
fn a_held_entry_is_never_let_go() {
    let dir = scratch("inproc-charge-held");
    let m = Manager::builder()
        .budget(Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let s = charged(&dir, &m);
    let e = open(&s, "p", MIB);
    e.hold(HolderId(1));
    drop(e);
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (0, 1));
    assert!(s.get(&pack("p")).is_some());
    assert_eq!(held(&m, Descriptors), FDS_PER_ENTRY);
}

/// Asserts that an entry a reference outside the store holds (a fill's, a read's) is in use to the
/// sweep's look: the sweep skips it without asking to let it go, and it stays open and charged.
/// Catches an in-use look that counts the store's reference and its own as a user.
#[test]
fn a_referenced_entry_is_in_use_to_the_sweep() {
    let dir = scratch("inproc-charge-referenced");
    let m = Manager::builder()
        .budget(Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let s = charged(&dir, &m);
    let e = open(&s, "p", MIB);
    let asked = Arc::new(Mutex::new(false));
    let seen = asked.clone();
    s.kind().before_let_go(move || *seen.lock().unwrap() = true);
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (0, 1));
    assert!(
        !*asked.lock().unwrap(),
        "the sweep asked to let a referenced entry go"
    );
    assert!(s.get(&pack("p")).is_some());
    assert_eq!(held(&m, Descriptors), FDS_PER_ENTRY);
    drop(e);
}

/// Asserts that an entry a holder holds is in use to the sweep's look even before its lease is
/// marked (the moment between `hold` counting the holder and marking the lease, made here by
/// unmarking it), and that only the store references: the sweep skips it without asking to let it
/// go. Catches an in-use look that counts the references alone and leaves the held entry to the
/// let-go's own check.
#[test]
fn a_held_entry_whose_lease_is_not_yet_marked_is_in_use() {
    let dir = scratch("inproc-charge-held-unmarked");
    let m = Manager::builder()
        .budget(Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let s = charged(&dir, &m);
    let e = open(&s, "p", MIB);
    e.hold(HolderId(1));
    e.charged().held(false);
    drop(e);
    let asked = Arc::new(Mutex::new(false));
    let seen = asked.clone();
    s.kind().before_let_go(move || *seen.lock().unwrap() = true);
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (0, 1));
    assert!(
        !*asked.lock().unwrap(),
        "the sweep asked to let a held entry go"
    );
    assert!(s.get(&pack("p")).is_some());
    assert_eq!(held(&m, Descriptors), FDS_PER_ENTRY);
}

/// Asserts that once the store is dropped, a sweep lets go of none of the entries a reference
/// still holds, and counts none in use by the census. Catches a kind that outlives its store and
/// reaches for its map.
#[test]
fn a_dropped_store_lets_go_of_nothing() {
    let dir = scratch("inproc-charge-dropped-store");
    let m = Manager::builder()
        .budget(Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let e = open(&charged(&dir, &m), "p", MIB);
    let report = m.sweep();
    assert_eq!(report.let_go, 0);
    assert_eq!(held(&m, Descriptors), FDS_PER_ENTRY);
    assert_eq!(m.row(Descriptors).in_use, 0);
    drop(e);
    assert_eq!(held(&m, Descriptors), 0);
}
