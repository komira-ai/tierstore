//! Two stores over one directory, each charging its own manager, as the two processes of a
//! hand-over run while their budgets are split (`Manager::begin_overlap`): neither lets go of an
//! entry the other holds, an entry one holds open is a clear refusal to the other until it lets go
//! of it, a split leaves the entries in use open and refuses a new open with the numbers, and a
//! removal of closed entries keeps the one the other process has open.
//!
//! Catches: a split that closes an entry in use to fit; a sweep or a removal of one process that
//! takes an entry the other holds (its data file locked); an entry held by the other process
//! told as a pack that does not exist, which a mount never asks for again.

use std::path::PathBuf;
use std::sync::Arc;

use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_journal::FileKind;
use tierstore_limits::Resource::Descriptors;
use tierstore_limits::{Manager, Refusal, Why};
use tierstore_testkit::dir::TestDir;

use super::charge_tests::charged;
use super::{MIB, open, pack, publish, scratch, spec};
use crate::inproc::{ClosedEntries, FDS_PER_ENTRY, InProcStore};

/// The descriptors of `n` open entries.
fn fds(n: u64) -> u64 {
    n * FDS_PER_ENTRY
}

/// A store of `dir` charging a manager of its own whose descriptor budget holds `entries`
/// entries: one process of the hand-over.
fn process(dir: &TestDir, entries: u64) -> (InProcStore, Manager) {
    let m = Manager::builder()
        .budget(Descriptors, fds(entries), "test")
        .build();
    (charged(dir, &m), m)
}

/// Opens `name` in `s`, the entry held by the caller.
fn opened(s: &InProcStore, name: &str) -> Arc<dyn Entry> {
    s.open(&spec(name, MIB)).unwrap()
}

/// Whether `s` refuses the open of `name` as held by another process, not as a pack it does not
/// know.
fn held_elsewhere(s: &InProcStore, name: &str) -> bool {
    matches!(
        s.open(&spec(name, MIB)).map(drop),
        Err(EntryError::HeldByOtherProcess { pack: p }) if p == pack(name)
    )
}

/// Asserts that a split of the descriptors under six entries in use (a budget of eight entries'
/// halved to four) lets go of none of them, and that the open of a seventh is refused with the
/// split budget's numbers by its exact text (budget four entries', held and in use six, needed
/// one); once the overlap ends, the same open is let in. Catches an entry in use closed to fit the
/// split, and a refusal that names the whole budget or only a count of entries.
#[test]
fn in_use_entries_survive_a_lowered_budget_and_new_opens_are_refused_with_numbers() {
    let dir = scratch("inproc-overlap-in-use");
    let (s, m) = process(&dir, 8);
    let entries: Vec<_> = (0..6).map(|n| opened(&s, &format!("p{n}"))).collect();
    let report = m.begin_overlap().unwrap();
    assert_eq!(report.let_go, 0);
    assert_eq!(s.packs().len(), 6);
    assert_eq!(m.row(Descriptors).budget, fds(4));
    let refused = s.open(&spec("p6", MIB)).map(drop);
    let (budget, held) = (fds(4), fds(6));
    assert_eq!(
        refused.as_ref().err().map(ToString::to_string),
        Some(format!(
            "{:?}: not opened: descriptors: budget {budget}, held {held} ({held} in use), needed \
             {FDS_PER_ENTRY}: every item that holds it is in use",
            pack("p6")
        ))
    );
    let want = Refusal {
        resource: Descriptors,
        budget,
        held,
        needed: FDS_PER_ENTRY,
        in_use: held,
        why: Why::Full,
    };
    assert!(
        matches!(&refused, Err(EntryError::Budget { refusal, .. }) if **refusal == want),
        "{refused:?}"
    );
    assert!(m.end_overlap());
    drop(opened(&s, "p6"));
    drop(entries);
}

/// Opens pack `name` of 2 MiB in `s`, publishes and commits its first cell, and lets it go: the
/// path of its data file.
fn closed_one(s: &InProcStore, name: &str) -> PathBuf {
    let e = open(s, name, 2 * MIB);
    publish(&e, 0, 7);
    e.commit_batch().unwrap();
    let data = e.path(FileKind::Data);
    drop(e);
    assert_eq!(s.let_go_unused().unwrap(), 1, "{name} let go");
    data
}

/// Asserts that the process that does not write (its removal of closed entries is what its free
/// floor runs, during the split) never removes a closed entry the other process has opened since:
/// it is kept, with every file, and stays counted; the entry no one has open is removed. Catches a
/// removal that takes the other process's open entry from under it.
#[test]
fn the_non_writer_never_removes_a_closed_entry_the_other_holds_flocked() {
    let dir = scratch("inproc-overlap-closed");
    let (successor, ms) = process(&dir, 64);
    let a = closed_one(&successor, "a");
    let b = closed_one(&successor, "b");
    let (predecessor, mp) = process(&dir, 64);
    mp.begin_overlap();
    ms.begin_overlap();
    let held = opened(&predecessor, "a");
    let removed = successor.remove_closed(u64::MAX);
    assert_eq!(removed.entries, 1);
    assert!(a.exists(), "the entry the predecessor has open is kept");
    assert!(!b.exists());
    assert!(successor.closed_bytes() > 0, "and still counted");
    let left = successor.closed_bytes();
    drop(held);
    assert_eq!(predecessor.drop_unused(), 1);
    assert_eq!(
        successor.remove_closed(1),
        ClosedEntries {
            entries: 1,
            bytes: left
        }
    );
    assert!(!a.exists());
}

/// Asserts that with the budgets of both processes split and swept, each keeps open the entry it
/// holds in use, and the other's open of it is refused as held by another process; the unused
/// entries each process's sweep let go of can be opened by the other. Catches a sweep of one
/// process that closes what the other holds (no sweep can: each manager has only its own
/// process's entries), and an entry in use let go of by its own process's split.
#[test]
fn both_processes_never_let_go_of_the_others_in_use_items() {
    let dir = scratch("inproc-overlap-both");
    let (predecessor, mp) = process(&dir, 4);
    let (successor, ms) = process(&dir, 4);
    let p_held = opened(&predecessor, "p-held");
    for name in ["p-1", "p-2"] {
        drop(opened(&predecessor, name));
    }
    let s_held = opened(&successor, "s-held");
    for name in ["s-1", "s-2"] {
        drop(opened(&successor, name));
    }
    assert!(mp.begin_overlap().unwrap().let_go >= 2);
    assert!(ms.begin_overlap().unwrap().let_go >= 2);
    assert_eq!(predecessor.packs(), vec![pack("p-held")]);
    assert_eq!(successor.packs(), vec![pack("s-held")]);
    assert!(held_elsewhere(&successor, "p-held"));
    assert!(held_elsewhere(&predecessor, "s-held"));
    drop(opened(&successor, "p-1"));
    drop(opened(&predecessor, "s-1"));
    drop((p_held, s_held));
}

/// Asserts that a pack the predecessor holds open, unused, is refused to the successor as held by
/// another process (the code a mount asks again on, by its exact error, never a pack it does not
/// know), however often it asks; that once the predecessor drops its unused entries (its
/// hand-over's let-go) the successor's next try opens it; and that a pack neither holds is no
/// refusal at all. Catches the lock read as a pack that does not exist, and a let-go that keeps
/// the data file locked.
#[test]
fn a_pack_flocked_by_the_predecessor_is_refused_held_by_other_process_until_it_drops_unused() {
    let dir = scratch("inproc-overlap-flocked");
    let (predecessor, _mp) = process(&dir, 64);
    let (successor, _ms) = process(&dir, 64);
    drop(opened(&predecessor, "p"));
    for _ in 0..3 {
        let err = successor.open(&spec("p", MIB)).err().unwrap();
        assert!(
            matches!(&err, EntryError::HeldByOtherProcess { pack: p } if *p == pack("p")),
            "{err:?}"
        );
        assert!(!matches!(err, EntryError::UnknownPack { .. }));
    }
    assert_eq!(predecessor.drop_unused(), 1);
    drop(opened(&successor, "p"));
    drop(opened(&successor, "fresh"));
}
