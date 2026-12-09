//! The bound of a store's open entries ([`InProcStore::with_open_most`]): an open at the bound
//! makes room by letting go of the least recently used entry nothing uses, an open that finds
//! every entry in use is refused and counted, an open of a pack already open is never refused,
//! and opens from many threads at once never hold more entries open than the bound.
//!
//! Catches: a store that opens an entry, and so a data file's descriptor, for every pack a burst
//! of fills asks for, however many are open, leaving the bound to a later pass of the evictor.

use std::sync::{Arc, mpsc};
use std::thread;

use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};

use super::{BOOT, MIB, pack, scratch, spec, store};
use crate::inproc::fold_hooks::Step;
use crate::inproc::{InProcStore, OpenCounts};

/// The bound of these tests.
const MOST: usize = 4;

/// A store of `dir` that holds at most `most` entries open.
fn bounded(dir: &tierstore_testkit::dir::TestDir, most: usize) -> InProcStore {
    store(dir, Some(BOOT)).with_open_most(most)
}

/// Opens `name` in `s`, the entry held by the caller.
fn held(s: &InProcStore, name: &str) -> Arc<dyn Entry> {
    s.open(&spec(name, MIB)).unwrap()
}

/// Asserts that with 4 entries open and each in use, the open of a fifth pack is refused with
/// `TooManyOpen`, by its exact text, makes no entry and is counted; the 4 stay open.
#[test]
fn an_open_at_the_bound_with_every_entry_in_use_is_refused_and_counted() {
    let dir = scratch("inproc-open-most-refused");
    let s = bounded(&dir, MOST);
    let entries: Vec<_> = (0..MOST).map(|n| held(&s, &format!("p{n}"))).collect();
    let refused = s
        .open(&spec("p4", MIB))
        .err()
        .expect("refused at the bound");
    assert!(matches!(
        &refused,
        EntryError::TooManyOpen { open: MOST, .. }
    ));
    assert_eq!(
        refused.to_string(),
        format!(
            "{:?}: not opened: 4 entries are open, the most the store holds, and every one is in use",
            pack("p4")
        )
    );
    assert_eq!(
        s.open_counts(),
        OpenCounts {
            open: MOST,
            limit: MOST,
            refused: 1
        }
    );
    assert!(s.entry(&pack("p4")).is_none(), "no entry was made");
    drop(entries);
}

/// Asserts that once one of the 4 is no longer used, the open of a fifth pack lets go of it (the
/// least recently used unused one) and opens the fifth: still 4 open, none refused.
#[test]
fn an_open_at_the_bound_lets_go_of_the_least_recently_used_entry_nothing_uses() {
    let dir = scratch("inproc-open-most-room");
    let s = bounded(&dir, MOST);
    let mut entries: Vec<_> = (0..MOST).map(|n| held(&s, &format!("p{n}"))).collect();
    for (at, e) in entries.iter().enumerate() {
        e.touch(1_000 + at as u64, 0);
    }
    // p1 and p2 are let go of by their users; p1 is the least recently used of them.
    drop(entries.remove(2));
    drop(entries.remove(1));
    let fifth = held(&s, "p4");
    assert_eq!(
        s.packs(),
        vec![pack("p0"), pack("p2"), pack("p3"), pack("p4")]
    );
    assert_eq!(
        s.open_counts(),
        OpenCounts {
            open: MOST,
            limit: MOST,
            refused: 0
        }
    );
    drop((entries, fifth));
}

/// Asserts that at the bound, with every entry in use, an open of a pack already open gives its
/// entry and is not refused.
#[test]
fn an_open_of_a_pack_already_open_is_not_refused_at_the_bound() {
    let dir = scratch("inproc-open-most-again");
    let s = bounded(&dir, MOST);
    let entries: Vec<_> = (0..MOST).map(|n| held(&s, &format!("p{n}"))).collect();
    let again = held(&s, "p2");
    assert!(Arc::ptr_eq(&again, &entries[2]), "the same entry");
    assert_eq!(s.open_counts().refused, 0);
    drop((entries, again));
}

/// Asserts that a bound of 0 is taken as 1, and that a store made without one has none: its
/// limit reads `usize::MAX`.
#[test]
fn a_bound_of_zero_is_one_and_a_store_without_one_has_no_bound() {
    let dir = scratch("inproc-open-most-zero");
    assert_eq!(bounded(&dir, 0).open_counts().limit, 1);
    let other = scratch("inproc-open-most-none");
    assert_eq!(store(&other, Some(BOOT)).open_counts().limit, usize::MAX);
}

/// Asserts that 8 threads, each opening 50 packs of its own one after another and dropping each
/// entry before the next, never find more than 16 entries open, closing ones included, and none is
/// refused: at most 8 are in use at once, so an open at the bound always finds one to let go of.
#[test]
fn opens_from_many_threads_never_hold_more_entries_open_than_the_bound() {
    const THREADS: usize = 8;
    const PACKS: usize = 50;
    const BOUND: usize = 16;
    let dir = scratch("inproc-open-most-threads");
    let s = Arc::new(bounded(&dir, BOUND));
    let threads: Vec<_> = (0..THREADS)
        .map(|t| {
            let s = Arc::clone(&s);
            thread::spawn(move || {
                for n in 0..PACKS {
                    let e = s.open(&spec(&format!("t{t}-p{n}"), MIB)).unwrap();
                    let open = s.open_counts().open;
                    assert!(open <= BOUND, "{open} entries open past the bound");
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

/// What the test of an open at the bound during a let-go sees: a step of the store's hooks, or
/// the end of the open it ran on another thread.
#[derive(Debug)]
enum Seen {
    Hook(Step),
    Opened(Result<(), EntryError>),
}

/// Asserts that an open at the bound while a let-go closes an entry (its fold held, so its
/// descriptor still counts) is not refused though every entry in the map is in use: it lets go
/// of nothing more, waits for the closes in flight, seen as a step of the hooks, and once the
/// fold goes on opens its pack, with the bound kept and nothing refused. No clock is read: each
/// wait is a step of the hooks.
#[test]
fn an_open_at_the_bound_waits_for_a_close_in_flight_and_then_opens() {
    let dir = scratch("inproc-open-most-closing");
    let s = Arc::new(bounded(&dir, 2));
    let (tell, seen) = mpsc::channel();
    let (go, hold) = mpsc::channel::<()>();
    let hook = tell.clone();
    s.hooks().watch(move |step| {
        let _ = hook.send(Seen::Hook(step));
    });
    s.hooks().hold_folds(hold);
    drop(held(&s, "old"));
    let _in_use = held(&s, "in-use");
    let letting_go = {
        let s = s.clone();
        thread::spawn(move || s.let_go_unused())
    };
    match seen.recv().unwrap() {
        Seen::Hook(Step::Folding(p)) => assert_eq!(p, pack("old")),
        other => panic!("the fold of old starts, not {other:?}"),
    }
    let opening = {
        let s = s.clone();
        thread::spawn(move || {
            let opened = s.open(&spec("new", MIB)).map(drop);
            let _ = tell.send(Seen::Opened(opened));
        })
    };
    match seen.recv().unwrap() {
        Seen::Hook(Step::AwaitsCloses) => {}
        other => panic!("the open waits for the close in flight, not {other:?}"),
    }
    go.send(()).unwrap();
    assert_eq!(letting_go.join().unwrap().unwrap(), 1);
    let opened = loop {
        match seen.recv().unwrap() {
            Seen::Hook(Step::AwaitsCloses) => {}
            Seen::Opened(opened) => break opened,
            other => panic!("the open ends, not {other:?}"),
        }
    };
    opening.join().unwrap();
    assert!(opened.is_ok(), "{opened:?}");
    let counts = OpenCounts {
        open: 2,
        limit: 2,
        refused: 0,
    };
    assert_eq!(s.open_counts(), counts);
    let mut packs = s.packs();
    packs.sort();
    let mut kept = vec![pack("in-use"), pack("new")];
    kept.sort();
    assert_eq!(packs, kept);
}
