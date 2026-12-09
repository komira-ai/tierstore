//! A cell the journal or the snapshot says is `present` while its bytes are a hole of the data
//! file: what an entry whose data file was replaced beside its journal state leaves on the disk
//! (a data file made again at the pack's size, a removal cut between its unlinks, a removed
//! entry's late commit into the next entry's journal). The hole reads as zeros, so such a cell
//! comes back `recheck` at the open, re-hashed before it is served, never `present`; and a
//! removal unlinks the data file last, so it leaves no journal state beside a missing data file.
//!
//! Catches: an open that trusts a journal's or a snapshot's `present` cell over a hole; a
//! removal that unlinks the data file before the journal state that names its cells.

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_journal::FileKind;

#[cfg(target_os = "linux")]
use super::cell_bytes;
use super::{BOOT, MIB, open, pack, publish, scratch, state, store};

/// Asserts that once the data file was replaced by a hole of the pack's size beside the journal
/// that committed its cells (the files a crash leaves), every cell comes back `recheck`, the last
/// one shorter than a cell included, and none is `present`.
#[test]
fn cells_over_a_data_file_made_again_at_its_size_come_back_recheck() {
    let dir = scratch("inproc-holes-remade");
    let size = 2 * MIB + 5;
    let data = {
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", size);
        for c in 0..3 {
            publish(&e, c, c as u8 + 1);
        }
        e.commit_batch().unwrap();
        e.path(FileKind::Data)
        // Dropped without close: a crash, so the next open replays the journal.
    };
    std::fs::remove_file(&data).unwrap();
    std::fs::File::create(&data).unwrap().set_len(size).unwrap();
    let s = store(&dir, Some(BOOT));
    let again = open(&s, "p", size);
    assert_eq!(
        (0..3).map(|c| state(&again, c)).collect::<Vec<_>>(),
        vec![CellState::Recheck; 3]
    );
}

/// Asserts that a hole of 64 KiB (a whole number of blocks on any common volume) inside one cell of a closed entry (its cells in the
/// snapshot) brings that cell back `recheck` while the cells around it come back `present` with
/// their bytes. On Linux, whose scratch volumes punch inside a file.
#[cfg(target_os = "linux")]
#[test]
fn a_hole_inside_a_snapshotted_cell_brings_that_cell_alone_back_recheck() {
    let dir = scratch("inproc-holes-punched");
    let data = {
        let s = store(&dir, Some(BOOT));
        assert!(s.can_punch(), "a Linux scratch volume punches");
        let e = open(&s, "p", 3 * MIB);
        for c in 0..3 {
            publish(&e, c, c as u8 + 1);
        }
        e.commit_batch().unwrap();
        e.close().unwrap();
        e.path(FileKind::Data)
    };
    let file = std::fs::OpenOptions::new().write(true).open(&data).unwrap();
    rustix::fs::fallocate(
        &file,
        rustix::fs::FallocateFlags::PUNCH_HOLE | rustix::fs::FallocateFlags::KEEP_SIZE,
        MIB + 65536,
        65536,
    )
    .unwrap();
    drop(file);
    let s = store(&dir, Some(BOOT));
    let again = open(&s, "p", 3 * MIB);
    assert_eq!(
        (state(&again, 0), state(&again, 1), state(&again, 2)),
        (CellState::Present, CellState::Recheck, CellState::Present)
    );
    assert_eq!(again.read_cell(0).unwrap(), cell_bytes(&again, 0, 1));
    assert_eq!(again.read_cell(2).unwrap(), cell_bytes(&again, 2, 3));
}

/// Asserts that a removal whose unlink of the journal fails (a directory stands there) has
/// unlinked the snapshot before it and kept the data file, which is unlinked last: never journal
/// state beside a missing data file; and that the retry unlinks every file.
#[test]
fn a_removal_that_fails_at_the_journal_keeps_the_data_file_and_a_retry_unlinks_all() {
    let dir = scratch("inproc-holes-remove-fails");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", MIB);
    publish(&e, 0, 7);
    e.commit_batch().unwrap();
    e.close().unwrap();
    let journal = e.path(FileKind::Journal);
    std::fs::remove_file(&journal).unwrap();
    std::fs::create_dir(&journal).unwrap();
    std::fs::write(journal.join("x"), b"x").unwrap();
    assert!(matches!(
        s.remove(&pack("p")),
        Err(EntryError::Io {
            op: "unlink entry file",
            ..
        })
    ));
    assert_eq!(
        (
            e.path(FileKind::Data).exists(),
            journal.is_dir(),
            e.path(FileKind::Snapshot).exists()
        ),
        (true, true, false),
        "data file, journal, snapshot"
    );
    std::fs::remove_dir_all(&journal).unwrap();
    assert!(s.remove(&pack("p")).unwrap());
    for kind in FileKind::ALL {
        let path = e.path(kind);
        assert!(!path.exists(), "{} is unlinked", path.display());
    }
}
