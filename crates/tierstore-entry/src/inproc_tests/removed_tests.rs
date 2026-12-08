//! An entry removed while something still holds a reference to it (a fill that publishes into
//! it, the committer's set of entries to commit): its journal and snapshot are written by path,
//! and once the pack is opened again those paths are the new entry's. Nothing the removed entry
//! does after its removal may reach the new entry's files, or a restart in the same boot restores
//! its cells `present` over the new entry's data file, a hole, and reads them as zeros.
//!
//! Catches: a commit of the removed entry that appends its `ADD` records to the new entry's
//! journal; a fold of the removed entry that renames its snapshot over the new entry's; a punch
//! of the removed entry that appends its `PUNCH` records to the new entry's journal.

use tierstore_fetch_api::cell::CellState;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::entry::EvictStep;
use tierstore_fetch_api::entry::{Entry, EntryStore};
use tierstore_journal::FileKind;

use super::{BOOT, MIB, journal_len, open, pack, publish, scratch, state, store};
#[cfg(target_os = "linux")]
use super::{cell_bytes, run};

/// Asserts that a commit of an entry after its removal, once the pack was opened again, leaves
/// the new entry's journal as it was, and that after a crash the pack's cell is `absent` (fetched
/// again), not `present` over the new data file's hole.
#[test]
fn a_commit_of_a_removed_entry_does_not_reach_the_next_entry_of_its_pack() {
    let dir = scratch("inproc-removed-commit");
    {
        let s = store(&dir, Some(BOOT));
        let old = open(&s, "p", 2 * MIB);
        publish(&old, 0, 7);
        assert!(s.remove(&pack("p")).unwrap());
        let new = open(&s, "p", 2 * MIB);
        let before = journal_len(&new);
        old.commit_batch().unwrap();
        assert_eq!(journal_len(&new), before, "the new entry's journal");
        // Dropped without close: a crash, so the next open replays what is on the disk.
    }
    let s = store(&dir, Some(BOOT));
    let again = open(&s, "p", 2 * MIB);
    assert_eq!(state(&again, 0), CellState::Absent);
}

/// Asserts that a fold of an entry after its removal (its close, with cells it committed before)
/// leaves the new entry's snapshot as it was, and that after a crash the cells it held are
/// `absent`, not `present` over the new data file's hole.
#[test]
fn a_fold_of_a_removed_entry_does_not_replace_the_next_entrys_snapshot() {
    let dir = scratch("inproc-removed-fold");
    {
        let s = store(&dir, Some(BOOT));
        let old = open(&s, "p", 2 * MIB);
        publish(&old, 0, 7);
        publish(&old, 1, 8);
        old.commit_batch().unwrap();
        assert!(s.remove(&pack("p")).unwrap());
        let new = open(&s, "p", 2 * MIB);
        let snapshot = std::fs::read(new.path(FileKind::Snapshot)).unwrap();
        old.close().unwrap();
        assert_eq!(
            std::fs::read(new.path(FileKind::Snapshot)).unwrap(),
            snapshot,
            "the new entry's snapshot"
        );
    }
    let s = store(&dir, Some(BOOT));
    let again = open(&s, "p", 2 * MIB);
    assert_eq!(
        (state(&again, 0), state(&again, 1)),
        (CellState::Absent, CellState::Absent)
    );
}

/// Asserts that a punch of an entry after its removal leaves the new entry's journal as it was,
/// so the new entry's cell, committed, comes back `present` with its bytes after a crash. On
/// Linux, whose volumes punch inside a file (a store that cannot punch refuses a punch before any
/// effect, removed or not).
#[cfg(target_os = "linux")]
#[test]
fn a_punch_of_a_removed_entry_does_not_reach_the_next_entry_of_its_pack() {
    let dir = scratch("inproc-removed-punch");
    {
        let s = store(&dir, Some(BOOT));
        assert!(s.can_punch(), "a Linux scratch volume punches");
        let old = open(&s, "p", 2 * MIB);
        publish(&old, 0, 7);
        old.commit_batch().unwrap();
        assert!(s.remove(&pack("p")).unwrap());
        let new = open(&s, "p", 2 * MIB);
        publish(&new, 0, 9);
        new.commit_batch().unwrap();
        let before = journal_len(&new);
        assert!(old.evict_cell_cas(0, EvictStep::Begin));
        old.punch(&[run(0, 1)]).unwrap();
        assert_eq!(journal_len(&new), before, "the new entry's journal");
    }
    let s = store(&dir, Some(BOOT));
    let again = open(&s, "p", 2 * MIB);
    assert_eq!(state(&again, 0), CellState::Present);
    assert_eq!(again.read_cell(0).unwrap(), cell_bytes(&again, 0, 9));
}
