//! Cells committed in this boot whose bytes the entry found are not on the disk
//! (`EntryJournal::distrust`): they become cells to recheck, and stay so across a fold and a
//! replay in the same boot.
//!
//! Catches: a distrusted cell that a fold writes `present` again; a cell that was not trusted
//! (not committed, or outside the pack) reported as distrusted.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use support::*;
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::Entry;
use tierstore_journal::fake::{Crash, MemFs};

/// Asserts that of the cells given, only those committed in this boot are distrusted and
/// returned, and that after a fold and a crash they come back `recheck`, the cell not given
/// `present` and the cell never committed `absent`.
#[test]
fn distrusted_cells_come_back_recheck_after_a_fold() {
    let fs = MemFs::new();
    let (e, _) = open(&fs, Some(BOOT_A)).unwrap();
    publish(&e, &[0, 1, 2], 1).unwrap();
    e.commit_batch().unwrap();
    publish(&e, &[3], 1).unwrap();
    assert_eq!(e.journal().distrust(&[1, 2, 3, CELLS + 1]), vec![1, 2]);
    e.close().unwrap();

    let (again, _) = open(&fs.crash(Crash::Process), Some(BOOT_A)).unwrap();
    assert_eq!(
        (0..4).map(|c| state(&again, c)).collect::<Vec<_>>(),
        vec![
            Some(CellState::Present),
            Some(CellState::Recheck),
            Some(CellState::Recheck),
            Some(CellState::Absent),
        ]
    );
}
