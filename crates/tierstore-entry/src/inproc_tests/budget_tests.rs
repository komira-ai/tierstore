//! The descriptor budget of a store's open entries (`InProcStore::open` against the manager of
//! [`InProcStore::with_limits`], or the budget [`InProcStore::with_open_most`] makes): an open
//! whose entry's charge fits is let in; at the budget it lets go of the least recently used
//! entries nothing uses (a batch, with no fold of their journals), waits for a let-go's close in
//! flight only until its charge fits, and is refused, with the numbers of the budget, only when
//! every entry holding the budget is in use; an open of a pack already open is never refused.
//!
//! Catches: a refusal that says only how many entries are open; an open that overruns the budget;
//! a let-go that folds journals on the opener's thread; an open that waits for every close in
//! flight (a background batch) when one is enough or none is needed; a refusal while an entry
//! another let-go is taking stays unused in the map; and a refusal counted for each try.

use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::page::StatePageLayout;
use tierstore_journal::FileKind;
use tierstore_limits::Resource::{Descriptors, Memory};
use tierstore_limits::{INLINE_BATCH, MANAGER_ITEM_BYTES, Manager, Refusal, Why};
use tierstore_testkit::dir::TestDir;

use super::charge_tests::charged;
use super::{BOOT, MIB, journal_len, open, pack, publish, scratch, spec, state, store};
use crate::inproc::fold_hooks::Step;
use crate::inproc::{FDS_PER_ENTRY, InProcStore, OpenCounts, memory_of};
use crate::layout::entry_dir;

/// The entries of the budget of most of these tests.
const MOST: usize = 4;

/// The descriptors of `n` open entries.
fn fds(n: u64) -> u64 {
    n * FDS_PER_ENTRY
}

/// A store of `dir` that holds at most `most` entries open: a budget of their descriptors.
fn bounded(dir: &TestDir, most: usize) -> InProcStore {
    store(dir, Some(BOOT)).with_open_most(most)
}

/// A store of `dir` charging its entries on a manager whose descriptor budget is `entries`
/// entries', and the manager.
fn budgeted(dir: &TestDir, entries: u64) -> (InProcStore, Manager) {
    let m = Manager::builder()
        .budget(Descriptors, fds(entries), "test")
        .build();
    (charged(dir, &m), m)
}

/// Opens `name` in `s`, the entry held by the caller.
fn opened(s: &InProcStore, name: &str) -> Arc<dyn Entry> {
    s.open(&spec(name, MIB)).unwrap()
}

/// The refusal of a full descriptor budget of `entries` entries, every one in use.
fn full(entries: u64) -> Refusal {
    Refusal {
        resource: Descriptors,
        budget: fds(entries),
        held: fds(entries),
        needed: FDS_PER_ENTRY,
        in_use: fds(entries),
        why: Why::Full,
    }
}

/// Whether `r` is the budget's refusal `want` of the open of `name`.
fn is_refused(r: &Result<(), EntryError>, name: &str, want: Refusal) -> bool {
    matches!(r, Err(EntryError::Budget { pack: p, refusal }) if *p == pack(name) && **refusal == want)
}

/// Asserts that with the budget of 4 entries' descriptors filled by 4 entries in use (each held
/// by a reference), the open of a fifth pack is refused with the budget's refusal, which names
/// the resource, its budget, what is held (all of it in use) and what the entry needed, by its
/// exact text; it makes no entry and is counted once, by the store and by the manager. Catches a
/// refusal that says only how many entries are open (the count bound before the budget), and one
/// counted for each try of the open's loop.
#[test]
fn refusal_names_descriptors_budget_held_needed() {
    let dir = scratch("inproc-budget-refusal");
    let s = bounded(&dir, MOST);
    let entries: Vec<_> = (0..MOST).map(|n| opened(&s, &format!("p{n}"))).collect();
    let refused = s.open(&spec("p4", MIB)).map(drop);
    let all = fds(4);
    assert_eq!(
        refused.as_ref().err().map(ToString::to_string),
        Some(format!(
            "{:?}: not opened: descriptors: budget {all}, held {all} ({all} in use), needed \
             {FDS_PER_ENTRY}: every item that holds it is in use",
            pack("p4")
        ))
    );
    assert!(is_refused(&refused, "p4", full(4)), "{refused:?}");
    assert_eq!(
        s.open_counts(),
        OpenCounts {
            open: MOST,
            limit: MOST,
            refused: 1
        }
    );
    assert_eq!(s.limits().row(Descriptors).refusals, 1);
    assert!(s.entry(&pack("p4")).is_none(), "no entry was made");
    drop(entries);
}

/// Asserts that the memory budget admits opens as the descriptor budget does: with descriptors
/// unbounded and a memory budget of two entries (each the memory of its cells, reserved before
/// the open, and its place on the manager's list), two entries in use fill it, and the open of a
/// third is refused with the memory budget's refusal, by its exact text and numbers (budget,
/// held, in use the memory of the two entries' cells, their places on the list being held but
/// not in use, and the memory of the third's cells needed), counted once on memory
/// and never on descriptors. Once one entry is let go of by its holder, the same open lets go of
/// it and opens. Catches an open that reserves only its descriptors, so that memory is charged
/// past its budget, and a memory refusal told as one of descriptors.
#[test]
fn an_open_whose_memory_does_not_fit_is_refused_with_the_memory_budget() {
    let dir = scratch("inproc-budget-memory");
    let cells = memory_of(&StatePageLayout::for_pack(MIB).unwrap());
    let entry = cells + MANAGER_ITEM_BYTES;
    let m = Manager::builder().budget(Memory, 2 * entry, "test").build();
    let s = charged(&dir, &m);
    let first = opened(&s, "m0");
    let second = opened(&s, "m1");
    assert_eq!(m.row(Memory).held, 2 * entry, "two entries fill the budget");
    let refused = s.open(&spec("m2", MIB)).map(drop);
    let (all, in_use) = (2 * entry, 2 * cells);
    assert_eq!(
        refused.as_ref().err().map(ToString::to_string),
        Some(format!(
            "{:?}: not opened: memory: budget {all}, held {all} ({in_use} in use), needed {cells}: \
             every item that holds it is in use",
            pack("m2")
        ))
    );
    let want = Refusal {
        resource: Memory,
        budget: all,
        held: all,
        needed: cells,
        in_use,
        why: Why::Full,
    };
    assert!(is_refused(&refused, "m2", want), "{refused:?}");
    assert_eq!(s.open_counts().refused, 1);
    assert_eq!(
        (m.row(Memory).refusals, m.row(Descriptors).refusals),
        (1, 0)
    );
    assert!(s.entry(&pack("m2")).is_none(), "no entry was made");
    assert_eq!(m.row(Memory).held, all, "the refused open holds nothing");
    drop(first);
    let third = opened(&s, "m2");
    assert_eq!(s.packs(), vec![pack("m1"), pack("m2")]);
    assert_eq!(m.row(Memory).held, all);
    assert_eq!(s.open_counts().refused, 1);
    drop((second, third));
}

/// Asserts that an open at a full budget lets go of the least recently used entries nothing uses,
/// in the order of their last use (not of their packs), as many as its entry needs and a batch
/// more ([`INLINE_BATCH`]), never one in use, and opens its pack with nothing refused. Of 20
/// entries, 2 in use (the least recently used of all, and one in the middle), the 17 least
/// recently used of the 18 unused go and the most recently used unused one stays. Catches an open
/// that overruns the budget, one that lets go in the packs' order or of an entry in use, and one
/// that lets go of every unused entry.
#[test]
fn open_at_the_budget_lets_go_the_least_recently_used_unused_entry_first() {
    let dir = scratch("inproc-budget-lru");
    let (s, m) = budgeted(&dir, 20);
    let entries: Vec<_> = (0..20u64)
        .map(|n| {
            let e = opened(&s, &format!("e{n:02}"));
            // e19 is the least recently used, e00 the most.
            e.touch(2_000 - n, 0);
            e
        })
        .collect();
    let in_use = [Arc::clone(&entries[19]), Arc::clone(&entries[5])];
    drop(entries);
    let new = opened(&s, "new");
    assert_eq!(1 + INLINE_BATCH, 17, "the entries one open lets go of here");
    let mut packs = s.packs();
    packs.sort();
    let mut kept = vec![pack("e00"), pack("e05"), pack("e19"), pack("new")];
    kept.sort();
    assert_eq!(packs, kept);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.refusals), (fds(4), 0));
    assert_eq!(s.open_counts().refused, 0);
    drop((in_use, new));
}

/// Asserts that an open whose entry's charge does not fit while every entry holding the budget is
/// in use (one held by a holder, one by a reference) is refused with the numbers, and leaves
/// everything as it was: the open entries, what is held, the closed entries' bytes, and no file
/// made for its pack; and that once a reference lets go, the same open makes room and opens.
/// Catches an open that overruns the budget, a refused open that leaves a file or a charge
/// behind, and a refusal that sticks once there is room.
#[test]
fn every_entry_in_use_refuses_and_leaves_state_unchanged() {
    let dir = scratch("inproc-budget-in-use");
    let (s, m) = budgeted(&dir, 2);
    opened(&s, "a").hold(HolderId(1));
    let referenced = opened(&s, "b");
    let before = (s.packs(), m.row(Descriptors).held, s.closed_bytes());
    let refused = s.open(&spec("c", MIB)).map(drop);
    assert!(is_refused(&refused, "c", full(2)), "{refused:?}");
    assert_eq!(
        (s.packs(), m.row(Descriptors).held, s.closed_bytes()),
        before
    );
    let (at, stem) = entry_dir(s.dir(), &pack("c"));
    let data = at.join(format!("{stem}{}", FileKind::Data.suffix()));
    assert!(!data.exists(), "no file was made for the refused pack");
    assert_eq!(m.row(Descriptors).refusals, 1);
    assert_eq!(s.open_counts().refused, 1);
    drop(referenced);
    let c = opened(&s, "c");
    assert_eq!(s.packs(), vec![pack("a"), pack("c")]);
    drop(c);
}

/// Asserts that an open at the budget lets go of an entry with no fold of its journal: no fold
/// starts and the journal keeps every record it had, which the next open of that pack replays
/// (its committed cell comes back). Catches a let-go that writes and syncs a snapshot on the
/// opener's thread.
#[test]
fn relief_does_not_fold_the_journal() {
    let dir = scratch("inproc-budget-no-fold");
    let s = bounded(&dir, 1);
    let first = open(&s, "first", MIB);
    publish(&first, 0, 7);
    first.commit_batch().unwrap();
    let journal = first.path(FileKind::Journal);
    let written = journal_len(&first);
    drop(first);
    let second = opened(&s, "second");
    assert_eq!(s.hooks().folds(), 0, "no fold on the opener's thread");
    assert_eq!(
        std::fs::metadata(&journal).unwrap().len(),
        written,
        "the journal keeps its records: it was not folded"
    );
    assert_eq!(s.packs(), vec![pack("second")]);
    drop(second);
    let again = open(&s, "first", MIB);
    assert_eq!(state(&again, 0), CellState::Present, "replayed");
}

/// What a test of an open that waits sees: a step of the store's hooks, or the end of the open it
/// ran on another thread.
#[derive(Debug)]
enum Seen {
    Hook(Step),
    Opened(Result<(), EntryError>),
}

/// A store of `dir` bounded to `most` entries, whose steps go to the receiver returned, with every
/// fold of a let-go held until a `()` comes on the sender returned; and a sender of the steps'
/// channel for an open's end.
fn watched(
    dir: &TestDir,
    most: usize,
) -> (
    Arc<InProcStore>,
    mpsc::Sender<Seen>,
    mpsc::Receiver<Seen>,
    mpsc::Sender<()>,
) {
    let s = Arc::new(bounded(dir, most));
    let (tell, seen) = mpsc::channel();
    let (go, hold) = mpsc::channel::<()>();
    let hook = tell.clone();
    s.hooks().watch(move |step| {
        let _ = hook.send(Seen::Hook(step));
    });
    s.hooks().hold_folds(hold);
    (s, tell, seen, go)
}

/// The next thing seen that is not the start of an open's round of making room (which comes
/// before each round, as many as the open makes).
fn next(seen: &mpsc::Receiver<Seen>) -> Seen {
    loop {
        match seen.recv().unwrap() {
            Seen::Hook(Step::MakesRoom(_)) => {}
            other => return other,
        }
    }
}

/// Opens `name` in `s` on a thread of its own, which tells `tell` how the open ended.
fn open_on_thread(
    s: &Arc<InProcStore>,
    name: &str,
    tell: mpsc::Sender<Seen>,
) -> thread::JoinHandle<()> {
    let s = Arc::clone(s);
    let spec = spec(name, MIB);
    thread::spawn(move || {
        let _ = tell.send(Seen::Opened(s.open(&spec).map(drop)));
    })
}

/// Lets go of every entry of `s` nothing uses, one after another, on a thread of its own, with no
/// wait for another let-go's closes: what the evictor's pass does in the background.
fn let_go_on_thread(s: &Arc<InProcStore>) -> thread::JoinHandle<Result<usize, EntryError>> {
    let s = Arc::clone(s);
    thread::spawn(move || s.let_go_unused_past(0, usize::MAX))
}

/// Asserts that an open at the budget while a background let-go closes an entry (its fold held,
/// so its descriptors still count) lets go of an unused entry itself and opens at once, before the
/// background close ends, with the budget kept and nothing refused. The steps are explicit
/// progress events, and no clock is read. Catches an open that waits for every close in flight,
/// a background batch's included, when the room it made already fits its entry.
#[test]
fn a_background_close_in_flight_does_not_stall_an_open_that_already_fits() {
    let dir = scratch("inproc-budget-background");
    let (s, tell, seen, go) = watched(&dir, 3);
    opened(&s, "old").touch(1, 0);
    opened(&s, "spare").touch(2, 0);
    let in_use = opened(&s, "in-use");
    in_use.touch(3, 0);
    let letting_go = let_go_on_thread(&s);
    let folding = next(&seen);
    assert!(
        matches!(&folding, Seen::Hook(Step::Folding(p)) if *p == pack("old")),
        "the background fold of old starts: {folding:?}"
    );
    let opening = open_on_thread(&s, "new", tell);
    let ended = next(&seen);
    assert!(
        matches!(ended, Seen::Opened(Ok(()))),
        "the open lets go of spare and opens while old's fold is held: {ended:?}"
    );
    go.send(()).unwrap();
    assert_eq!(letting_go.join().unwrap().unwrap(), 1, "spare was gone");
    opening.join().unwrap();
    let mut packs = s.packs();
    packs.sort();
    let mut kept = vec![pack("in-use"), pack("new")];
    kept.sort();
    assert_eq!(packs, kept);
    assert_eq!(s.hooks().folds(), 1, "the background let-go's fold alone");
    assert_eq!(s.open_counts().refused, 0);
    assert!(s.limits().row(Descriptors).held <= fds(3));
}

/// Asserts that an open at the budget whose room only two background closes in flight can free
/// (every other entry in use) waits, and opens once one of them has ended, while the other is
/// still held. Catches an open that waits for every close in flight, and one refused while a
/// close in flight would free its room.
#[test]
fn an_open_waits_only_until_its_cost_fits() {
    let dir = scratch("inproc-budget-waits");
    let (s, tell, seen, go) = watched(&dir, 3);
    opened(&s, "a").touch(1, 0);
    opened(&s, "b").touch(2, 0);
    let in_use = opened(&s, "c");
    in_use.touch(3, 0);
    let first = let_go_on_thread(&s);
    let folding = next(&seen);
    assert!(
        matches!(&folding, Seen::Hook(Step::Folding(p)) if *p == pack("a")),
        "{folding:?}"
    );
    // a is out of the map: this let-go takes b, whose fold waits behind a's.
    let second = let_go_on_thread(&s);
    let folding = next(&seen);
    assert!(
        matches!(&folding, Seen::Hook(Step::Folding(p)) if *p == pack("b")),
        "{folding:?}"
    );
    let opening = open_on_thread(&s, "d", tell);
    let waits = next(&seen);
    assert!(
        matches!(waits, Seen::Hook(Step::AwaitsCloses)),
        "the open waits for a close: {waits:?}"
    );
    go.send(()).unwrap();
    let ended = next(&seen);
    assert!(
        matches!(ended, Seen::Opened(Ok(()))),
        "one close frees what d needs: it opens with b's fold still held: {ended:?}"
    );
    go.send(()).unwrap();
    assert_eq!(first.join().unwrap().unwrap(), 1);
    assert_eq!(second.join().unwrap().unwrap(), 1);
    opening.join().unwrap();
    let mut packs = s.packs();
    packs.sort();
    assert_eq!(packs, vec![pack("c"), pack("d")]);
    assert_eq!(s.open_counts().refused, 0);
}

/// Asserts that the manager's peak of descriptors in use records the most entries in use: four
/// entries each held by a reference, found in use by the census of an open refused at the budget,
/// stay in the peak after they are let go of. Catches a peak that never sees entries in use only
/// through a reference.
#[test]
fn in_use_peak_records_the_most_entries_in_use() {
    let dir = scratch("inproc-budget-peak");
    let (s, m) = budgeted(&dir, 4);
    let entries: Vec<_> = (0..4).map(|n| opened(&s, &format!("p{n}"))).collect();
    let refused = s.open(&spec("p4", MIB)).map(drop);
    assert!(is_refused(&refused, "p4", full(4)), "{refused:?}");
    drop(entries);
    assert_eq!(m.row(Descriptors).in_use_peak, fds(4));
}

/// Asserts that at the budget, with every entry in use, an open of a pack already open gives its
/// entry and is not refused.
#[test]
fn an_open_of_a_pack_already_open_is_not_refused_at_the_budget() {
    let dir = scratch("inproc-budget-again");
    let s = bounded(&dir, MOST);
    let entries: Vec<_> = (0..MOST).map(|n| opened(&s, &format!("p{n}"))).collect();
    let again = opened(&s, "p2");
    assert!(Arc::ptr_eq(&again, &entries[2]), "the same entry");
    assert_eq!(s.open_counts().refused, 0);
    drop((entries, again));
}

/// Asserts that the limit of the open entries is the manager's budget of descriptors over the
/// descriptors of one entry, rounded down, and follows the budget when it moves.
/// Catches a limit shown that is not the budget's (a bound of a count of its own).
#[test]
fn the_open_limit_is_the_descriptor_budget_over_an_entrys_descriptors() {
    let dir = scratch("inproc-budget-limit");
    let (s, m) = budgeted(&dir, 7);
    assert_eq!(s.open_counts().limit, 7);
    m.set_budget(Descriptors, fds(7) + FDS_PER_ENTRY - 1);
    assert_eq!(
        s.open_counts().limit,
        7,
        "a part of an entry's descriptors is none"
    );
    m.set_budget(Descriptors, fds(12));
    assert_eq!(s.open_counts().limit, 12);
}

/// Asserts that a bound of 0 is taken as 1, as a budget of one entry's descriptors, and that a
/// bound of `usize::MAX` is none, as for a store given no bound: its limit reads `usize::MAX` and
/// its budget is unlimited.
/// Catches a bound that is shown but not made the budget.
#[test]
fn a_bound_of_zero_is_one_and_a_bound_of_usize_max_is_none() {
    let dir = scratch("inproc-budget-zero");
    let one = bounded(&dir, 0);
    assert_eq!(one.open_counts().limit, 1);
    assert_eq!(one.limits().row(Descriptors).budget, FDS_PER_ENTRY);
    let other = scratch("inproc-budget-none");
    let none = store(&other, Some(BOOT)).with_open_most(usize::MAX);
    assert_eq!(none.open_counts().limit, usize::MAX);
    assert_eq!(none.limits().row(Descriptors).budget, u64::MAX);
    let unbounded = scratch("inproc-budget-default");
    let default = store(&unbounded, Some(BOOT));
    assert_eq!(default.open_counts().limit, usize::MAX);
    assert_eq!(default.limits().row(Descriptors).budget, u64::MAX);
}

/// Asserts that 8 threads, each opening 50 packs of its own one after another and dropping each
/// entry before the next, never hold more descriptors than the budget of 16 entries, and none is
/// refused: at most 8 entries are in use at once, so an open at the budget always finds one to
/// let go of, also while another open is letting go of it.
#[test]
fn opens_from_many_threads_never_hold_more_than_the_budget() {
    const THREADS: usize = 8;
    const PACKS: usize = 50;
    const BOUND: usize = 16;
    let dir = scratch("inproc-budget-threads");
    let s = Arc::new(bounded(&dir, BOUND));
    let threads: Vec<_> = (0..THREADS)
        .map(|t| {
            let s = Arc::clone(&s);
            thread::spawn(move || {
                for n in 0..PACKS {
                    let e = s.open(&spec(&format!("t{t}-p{n}"), MIB)).unwrap();
                    let held = s.limits().row(Descriptors).held;
                    assert!(held <= fds(16), "{held} descriptors held past the budget");
                    drop(e);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let counts = s.open_counts();
    assert!(counts.open <= BOUND, "{counts:?}");
    assert_eq!(counts.refused, 0);
}

/// Asserts that an open is not refused while an entry another pass is letting go of (a sweep,
/// stopped at the start of its let-go) is still in the map and unused, though the open's own
/// room-making passes over it and finds nothing left: the open makes room again until the sweep
/// has let it go, then opens. The opened entry is kept in use until the sweep has ended, so the
/// sweep can let go of nothing but `a`. The steps are explicit progress events. Catches a refusal
/// while an unused entry holds the room, which concurrent opens of one store would see.
#[test]
fn an_open_makes_room_again_while_another_pass_lets_go_of_an_unused_entry() {
    let dir = scratch("inproc-budget-leaving");
    let (s, m) = budgeted(&dir, 2);
    let s = Arc::new(s);
    let (tell, seen) = mpsc::channel();
    let hook = tell.clone();
    s.hooks().watch(move |step| {
        let _ = hook.send(Seen::Hook(step));
    });
    opened(&s, "a").touch(1, 0);
    let in_use = opened(&s, "b");
    in_use.touch(2, 0);
    let (reached, at_let_go) = mpsc::channel();
    let (release, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(Some(wait));
    s.kind().before_let_go(move || {
        if let Some(wait) = wait.lock().unwrap().take() {
            reached.send(()).unwrap();
            let _ = wait.recv();
        }
    });
    let sweeping = {
        let m = m.clone();
        thread::spawn(move || m.sweep())
    };
    at_let_go.recv().unwrap();
    let (keep, kept) = mpsc::channel::<()>();
    let opening = {
        let s = Arc::clone(&s);
        let spec = spec("c", MIB);
        thread::spawn(move || match s.open(&spec) {
            Ok(entry) => {
                let _ = tell.send(Seen::Opened(Ok(())));
                let _ = kept.recv();
                drop(entry);
            }
            Err(e) => {
                let _ = tell.send(Seen::Opened(Err(e)));
            }
        })
    };
    for _ in 0..2 {
        let step = seen.recv().unwrap();
        assert!(
            matches!(&step, Seen::Hook(Step::MakesRoom(p)) if *p == pack("c")),
            "the open makes room, a's let-go still stopped: {step:?}"
        );
    }
    release.send(()).unwrap();
    // The open goes on making room, or waits for a's close once the sweep took it, until it fits.
    let ended = loop {
        match seen.recv().unwrap() {
            Seen::Hook(Step::MakesRoom(_) | Step::AwaitsCloses) => {}
            other => break other,
        }
    };
    assert!(matches!(ended, Seen::Opened(Ok(()))), "{ended:?}");
    assert_eq!(sweeping.join().unwrap().let_go, 1);
    assert_eq!(s.packs(), vec![pack("b"), pack("c")]);
    keep.send(()).unwrap();
    opening.join().unwrap();
    assert_eq!(s.open_counts().refused, 0);
}
