//! A retired journal (`EntryJournal::retire`): the journal of an entry its store removed, whose
//! paths the pack's next entry may take. It commits, punches and folds nothing, and says so; what
//! it committed before it was retired is replayed as before.
//!
//! Catches: a commit, a punch or a fold of a removed entry that writes its records or its
//! snapshot by path into the files of the pack's next entry.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::sync::Arc;

use support::*;
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{CommitReport, Entry, EvictStep};
use tierstore_fetch_api::ids::CellRun;
use tierstore_journal::fake::{Crash, MemFs};
use tierstore_journal::{CommitPolicy, Committer, FileKind};

/// The journal and the snapshot of `fs`, as they are now.
fn files(fs: &MemFs) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    (
        fs.current(FileKind::Journal),
        fs.current(FileKind::Snapshot),
    )
}

/// Asserts that once retired, a commit of a published cell reports nothing done, a punch of a
/// committed cell and a fold write nothing, and the files are as they were at the retirement;
/// and that a replay restores the cell committed before it `present` and the one published after
/// it `absent`.
#[test]
fn a_retired_journal_writes_nothing_and_keeps_what_it_committed_before() {
    let fs = MemFs::new();
    let (e, _) = open(&fs, Some(BOOT_A)).unwrap();
    publish(&e, &[0, 2], 1).unwrap();
    e.commit_batch().unwrap();
    e.journal().retire();
    let at_retirement = files(&fs);

    publish(&e, &[1], 1).unwrap();
    assert_eq!(e.commit_batch().unwrap(), CommitReport::default());
    evict(&e, &[CellRun { first: 2, count: 1 }]).unwrap();
    e.close().unwrap();
    assert_eq!(files(&fs), at_retirement);

    let (again, _) = open(&fs.crash(Crash::Process), Some(BOOT_A)).unwrap();
    assert_eq!(
        (state(&again, 0), state(&again, 1), state(&again, 2)),
        (
            Some(CellState::Present),
            Some(CellState::Absent),
            Some(CellState::Present)
        )
    );
}

/// Asserts that a retired journal reports a punch as nothing done: no record, no sync, no byte
/// released.
#[test]
fn a_punch_of_a_retired_journal_reports_nothing_done() {
    let fs = MemFs::new();
    let (e, _) = open(&fs, Some(BOOT_A)).unwrap();
    publish(&e, &[0], 1).unwrap();
    e.commit_batch().unwrap();
    e.journal().retire();
    assert!(e.evict_cell_cas(0, EvictStep::Begin));
    let report = e.punch(&[CellRun { first: 0, count: 1 }]).unwrap();
    assert_eq!(
        (report.records, report.journal_syncs, report.bytes_punched),
        (0, 0, 0)
    );
}

/// Asserts that the committer commits the pack's live entry: an entry of the pack published
/// into, then retired (its store removed it), then a new entry of the pack published into, and
/// one round makes the new entry's cell durable and leaves the retired entry's files as they were.
#[test]
fn a_round_commits_the_new_entry_of_a_pack_whose_entry_was_retired() {
    let committer = Committer::new(CommitPolicy::default());
    let (old_fs, new_fs) = (MemFs::new(), MemFs::new());
    let (old, _) = open(&old_fs, Some(BOOT_A)).unwrap();
    let old = Arc::new(old);
    publish(&old, &[0], 1).unwrap();
    committer.published(&(Arc::clone(&old) as Arc<dyn Entry>), 1);
    old.journal().retire();
    let old_files = files(&old_fs);

    let (new, _) = open(&new_fs, Some(BOOT_A)).unwrap();
    let new = Arc::new(new);
    publish(&new, &[0], 2).unwrap();
    committer.published(&(Arc::clone(&new) as Arc<dyn Entry>), 1);
    let round = committer.commit_now();
    assert_eq!((round.entries, round.cells_durable), (1, 1));
    assert!(new.state().load(0).unwrap().durable());
    assert_eq!(files(&old_fs), old_files);
}
