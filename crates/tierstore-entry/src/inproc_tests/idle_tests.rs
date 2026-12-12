//! The background fold of the open entries nothing uses ([`InProcStore::fold_idle`]): an entry is
//! folded in place, and kept open, once it has been idle for [`IDLE_FOLD_MS`] since a use its
//! snapshot does not record yet, or once its journal reached [`JOURNAL_FOLD_BYTES`]; at most the
//! cap a call, the longest idle first; never an entry in use; and a fold that fails is counted as
//! none and not tried again until the entry is used again. The drop of the unused entries takes
//! them out of the map a batch at a time. The clock is the number each call passes.
//!
//! Catches: a fold that closes the entry (the descriptors it should keep until the budget's high
//! mark); an idle entry folded at every call, a sync a second for nothing; an entry folded one
//! millisecond early, or one record short of the journal bound; an entry in use folded under its
//! commits; a call that folds more than its cap, or the most recent first; a failed fold retried
//! at every call; a drop that holds the map's lock for every entry at once.

use std::sync::Arc;

use tierstore_fetch_api::entry::{Entry, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_journal::FileKind;
use tierstore_journal::format::{HEADER_LEN, RECORD_LEN, Snapshot};
use tierstore_testkit::dir::TestDir;

use super::{BOOT, MIB, journal_len, open, pack, publish, scratch, spec, store};
use crate::inproc::cost::costs;
use crate::inproc::kind::LET_GO_BATCH;
use crate::inproc::{IDLE_FOLD_MS, InProcStore, JOURNAL_FOLD_BYTES};

/// The time of the first use of these tests.
const T: u64 = 5_000;

/// The snapshot on disk of the entry of `name` in `s`, which is open.
fn snapshot(s: &InProcStore, name: &str) -> Snapshot {
    let path = s.entry(&pack(name)).unwrap().path(FileKind::Snapshot);
    Snapshot::decode(&std::fs::read(path).unwrap()).unwrap()
}

/// The store of a scratch directory called `name`, and the directory.
fn fresh(name: &str) -> (InProcStore, TestDir) {
    let dir = scratch(name);
    (store(&dir, Some(BOOT)), dir)
}

/// Opens the pack `name` of one cell in `s`, uses it at `at`, and lets go of the reference.
fn used(s: &InProcStore, name: &str, at: u64) {
    open(s, name, MIB).touch(at, 0);
}

/// Asserts that an unused entry is not folded one millisecond before it has been idle for the
/// idle age, is folded at it, with its last use in the snapshot and its journal reset, and stays
/// open; that it is not folded again while it is not used; and that a use after the fold makes
/// it due again an idle age later.
#[test]
fn an_unused_entry_idle_for_the_idle_age_is_folded_once_and_kept_open() {
    let (s, _dir) = fresh("idle-age");
    used(&s, "a", T);
    assert_eq!(s.fold_idle(T + IDLE_FOLD_MS - 1, 64).unwrap(), 0);
    assert_eq!(snapshot(&s, "a").epoch, 0, "not folded before the idle age");
    assert_eq!(s.fold_idle(T + IDLE_FOLD_MS, 64).unwrap(), 1);
    let folded = snapshot(&s, "a");
    assert_eq!((folded.epoch, folded.last_use), (1, T));
    assert_eq!(s.packs(), vec![pack("a")], "folded in place, still open");
    assert_eq!(s.open_counts().open, 1);
    assert_eq!(s.fold_idle(T + 10 * IDLE_FOLD_MS, 64).unwrap(), 0);
    assert_eq!(snapshot(&s, "a").epoch, 1, "not folded again");
    let again = T + 20 * IDLE_FOLD_MS;
    s.entry(&pack("a")).unwrap().touch(again, 0);
    assert_eq!(s.fold_idle(again + IDLE_FOLD_MS - 1, 64).unwrap(), 0);
    assert_eq!(s.fold_idle(again + IDLE_FOLD_MS, 64).unwrap(), 1);
    assert_eq!(snapshot(&s, "a").last_use, again);
}

/// Asserts that an entry not used since its open is not folded however long it is open: its
/// snapshot already records its last use.
#[test]
fn an_entry_not_used_since_its_open_is_not_folded() {
    let (s, _dir) = fresh("idle-unused-since-open");
    drop(s.open(&spec("a", MIB)).unwrap());
    assert_eq!(s.fold_idle(u64::MAX, 64).unwrap(), 0);
    assert_eq!(snapshot(&s, "a").epoch, 0);
}

/// Asserts that an entry in use is not folded however idle it is: neither one a reference keeps
/// nor one a holder holds; once neither does, it is.
#[test]
fn an_entry_in_use_is_not_folded_however_idle() {
    let (s, _dir) = fresh("idle-in-use");
    let e = open(&s, "a", MIB);
    e.touch(T, 0);
    let far = T + 100 * IDLE_FOLD_MS;
    assert_eq!(s.fold_idle(far, 64).unwrap(), 0, "a reference keeps it");
    e.hold(HolderId(7));
    drop(e);
    assert_eq!(s.fold_idle(far, 64).unwrap(), 0, "a holder keeps it");
    assert!(s.entry(&pack("a")).unwrap().release(HolderId(7)));
    assert_eq!(s.fold_idle(far, 64).unwrap(), 1);
}

/// Asserts that an unused entry whose journal has reached the bound is folded however recently it
/// was used, and that one record short of the bound it is not: one record a commit of one cell.
#[test]
fn a_journal_at_the_bound_is_folded_however_recent_and_one_record_short_is_not() {
    let (s, _dir) = fresh("idle-journal");
    let record = RECORD_LEN as u64;
    let records = (JOURNAL_FOLD_BYTES - HEADER_LEN as u64) / record;
    let cells = u32::try_from(records).unwrap();
    let e = open(&s, "j", u64::from(cells) * MIB);
    for cell in 0..cells - 1 {
        publish(&e, cell, 1);
        e.commit_batch().unwrap();
    }
    assert_eq!(journal_len(&e), JOURNAL_FOLD_BYTES - record);
    e.touch(T, 0);
    drop(e);
    assert_eq!(s.fold_idle(T, 64).unwrap(), 0, "one record short");
    let e = s.entry(&pack("j")).unwrap();
    publish(&e, cells - 1, 1);
    e.commit_batch().unwrap();
    assert_eq!(journal_len(&e), JOURNAL_FOLD_BYTES);
    drop(e);
    assert_eq!(
        s.fold_idle(T, 64).unwrap(),
        1,
        "at the bound, used just now"
    );
    let e = s.entry(&pack("j")).unwrap();
    assert_eq!(journal_len(&e), HEADER_LEN as u64);
    assert_eq!(snapshot(&s, "j").present.len(), cells);
}

/// Asserts that a call folds at most `most` entries, the longest idle first, and the next call
/// the rest.
#[test]
fn a_call_folds_at_most_its_cap_the_longest_idle_first() {
    let (s, _dir) = fresh("idle-cap");
    for (n, name) in ["e", "d", "c", "b", "a"].iter().enumerate() {
        used(&s, name, T + n as u64);
    }
    let far = T + 10 * IDLE_FOLD_MS;
    assert_eq!(s.fold_idle(far, 3).unwrap(), 3);
    let epochs = |s: &InProcStore| -> Vec<u64> {
        ["e", "d", "c", "b", "a"]
            .iter()
            .map(|name| snapshot(s, name).epoch)
            .collect()
    };
    assert_eq!(epochs(&s), [1, 1, 1, 0, 0]);
    assert_eq!(s.fold_idle(far, 3).unwrap(), 2);
    assert_eq!(epochs(&s), [1; 5]);
}

/// Asserts that an entry whose fold fails (a directory where its new snapshot would be written)
/// is counted as none, its error given after the other entries were folded, and let go of with no
/// fold, its journal refusing every write after the failure; that the next call has nothing to
/// fold; and that the next open of its pack replays its files into an entry whose commits work.
#[test]
fn a_fold_that_fails_lets_go_of_its_entry_so_its_next_open_replays() {
    let (s, _dir) = fresh("idle-fails");
    used(&s, "a", T);
    used(&s, "b", T + 1);
    let blocker = s.entry(&pack("a")).unwrap().path(FileKind::SnapshotTemp);
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();
    let far = T + 10 * IDLE_FOLD_MS;
    let failed = s.fold_idle(far, 64).unwrap_err();
    assert!(failed.to_string().contains("snapshot"), "{failed}");
    assert_eq!(snapshot(&s, "b").epoch, 1, "the other entry folded");
    assert_eq!(s.packs(), vec![pack("b")], "the failed one let go of");
    assert_eq!(s.fold_idle(far, 64).unwrap(), 0, "nothing more to fold");
    std::fs::remove_dir_all(&blocker).unwrap();
    let again = open(&s, "a", MIB);
    publish(&again, 0, 1);
    again.commit_batch().unwrap();
}

/// Asserts that an entry whose journal reached the bound and whose fold fails is let go of, so a
/// pass does not fold the same broken entry each second, and that the next open of its pack
/// replays its journal: every cell committed before the failure is in its snapshot.
#[test]
fn a_long_journal_whose_fold_fails_is_let_go_of_and_replayed_at_its_next_open() {
    let (s, _dir) = fresh("idle-journal-fails");
    let records = (JOURNAL_FOLD_BYTES - HEADER_LEN as u64) / RECORD_LEN as u64;
    let cells = u32::try_from(records).unwrap();
    let e = open(&s, "j", u64::from(cells) * MIB);
    for cell in 0..cells {
        publish(&e, cell, 1);
        e.commit_batch().unwrap();
    }
    assert_eq!(journal_len(&e), JOURNAL_FOLD_BYTES);
    let blocker = e.path(FileKind::SnapshotTemp);
    drop(e);
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();
    let failed = s.fold_idle(T, 64).unwrap_err();
    assert!(failed.to_string().contains("snapshot"), "{failed}");
    assert_eq!(s.packs(), Vec::new(), "let go of");
    assert_eq!(s.fold_idle(T, 64).unwrap(), 0, "nothing more to fold");
    std::fs::remove_dir_all(&blocker).unwrap();
    drop(open(&s, "j", u64::from(cells) * MIB));
    assert_eq!(snapshot(&s, "j").present.len(), cells, "replayed");
}

/// Asserts that a drop of the unused entries takes them out of the map a batch of
/// [`LET_GO_BATCH`] at a time: one hold of the map's lock for each batch, and two for each entry
/// (its count as closed, the end of its closing), so an open of another pack waits for one batch
/// at most, never for every entry.
#[test]
fn a_drop_of_the_unused_entries_locks_the_map_once_for_each_batch() {
    let (s, _dir) = fresh("idle-drop-batches");
    let n = 2 * LET_GO_BATCH + 2;
    for i in 0..n {
        drop(s.open(&spec(&format!("p{i:04}"), MIB)).unwrap());
    }
    let in_use: Arc<dyn Entry> = s.open(&spec("held", MIB)).unwrap();
    let before = costs();
    assert_eq!(s.drop_unused(), n);
    let batches = n.div_ceil(LET_GO_BATCH) as u64;
    assert_eq!(costs().since(before).map_locks, batches + 2 * n as u64);
    assert_eq!(s.packs(), vec![pack("held")]);
    drop(in_use);
}
