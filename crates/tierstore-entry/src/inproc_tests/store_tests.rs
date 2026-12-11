//! The in-process store: layout, `flock`, restart in the same and in another boot (section 8
//! through `tierstore-journal`), close, removal, the let-go of the entries nothing uses and the
//! failures of an open.
//!
//! Section 14 rows: "Process crash, same boot: restored cells `present`, no recheck; different
//! boot or no boot_id: every restored cell `recheck`" (on the in-process store); "No eviction
//! before the grace window; an entry locked by a second process is never evicted" (the lock
//! half); "Eviction removes an unheld entry's path" (the in-process part).
//!
//! Catches: a lookup of a key's entries that misses one of another root or finds one of another
//! key; two openers of one data file, or an opener that changes the file before it wins the
//! lock; a restart that loses committed cells, restores uncommitted ones, or trusts cells of
//! another boot (or of an unknown boot) without a recheck; a close that leaves the journal to
//! replay; a removal that leaves a file behind, removes a held entry, or drops an entry whose
//! files could not all be unlinked; a let-go that keeps an unused entry locked, unlocks one still
//! in use, or keeps one whose close failed; a drop of the unused entries that folds a journal,
//! loses a committed cell or unlocks an entry still in use; an open failure that does not name
//! its step; cells restored from a journal or snapshot over a data file that is not the one they
//! were written for (removed and made again, or cut short), which read as zeros.

use std::sync::Arc;

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry, EntryError, EntrySpec, EntryStore, Settle, StateView};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};
use tierstore_format::ids::Generation;
use tierstore_journal::FileKind;
use tierstore_limits::{Manager, Resource};

use super::{
    BOOT, MIB, OTHER_BOOT, byte, cell_bytes, open, pack, publish, run, scratch, spec, state, store,
};
use crate::inproc::{InProcStore, PROBE_STEM};
use crate::layout::{file_hash, flock_err};
use crate::{PACKS_DIR, StoreError};

#[test]
fn an_entry_lives_at_packs_v2_aa_bb_hash_with_its_journal_and_snapshot_beside_it() {
    let dir = scratch("inproc-layout");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", 2 * MIB + 7);
    let hash = file_hash(&pack("p"));
    let base = dir.join(PACKS_DIR).join(&hash[0..2]).join(&hash[2..4]);
    assert_eq!(s.dir(), dir.join(PACKS_DIR));
    for kind in [FileKind::Data, FileKind::Journal, FileKind::Snapshot] {
        assert_eq!(e.path(kind), base.join(format!("{hash}{}", kind.suffix())));
        assert!(e.path(kind).is_file(), "{kind:?} exists after the open");
    }
    let data = std::fs::metadata(e.path(FileKind::Data)).unwrap();
    assert_eq!(data.len(), 2 * MIB + 7, "the data file has the pack's size");
    assert_eq!(e.counts().absent, 3);
    assert_eq!(
        e.fds().is_some(),
        cfg!(target_os = "linux"),
        "an in-process entry passes descriptors on Linux and none on macOS"
    );
    assert!(
        !s.dir().join(format!("{PROBE_STEM}.pack")).exists(),
        "the punch probe leaves no file"
    );
}

/// Asserts that an open of a pack whose data file another store's open file has locked (as the
/// other process of a hand-over has it) is refused as held by another process, with the pack and
/// words that say it may pass, by exact equality; nothing of it is made or charged in the second
/// store, and the refusal is not counted as one of the store's budget. Catches the lock surfaced
/// as an I/O failure (which a mount server answers as a pack it cannot open, never to be asked
/// again) and a charge left behind by the refused open.
#[test]
fn flock_held_by_another_process_is_its_own_refusal_not_unknown_pack() {
    let dir = scratch("inproc-flock-held");
    let first = store(&dir, Some(BOOT));
    let _e = open(&first, "p", MIB);
    let m = Manager::unlimited();
    let second = store(&dir, Some(BOOT)).with_limits(m.clone());
    let err = second.open(&spec("p", MIB)).err().unwrap();
    assert!(
        matches!(&err, EntryError::HeldByOtherProcess { pack: p } if *p == pack("p")),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        format!(
            "{:?}: not opened: another process holds its entry (its data file is locked); ask \
             again once it lets go",
            pack("p")
        )
    );
    assert!(second.packs().is_empty());
    assert_eq!(
        m.row(Resource::Descriptors).held,
        0,
        "nothing stays charged"
    );
    assert_eq!(
        second.open_counts().refused,
        0,
        "not a refusal of the budget"
    );
}

/// Asserts the error of each failure of a data file's `flock`: a lock another open file holds
/// (`EWOULDBLOCK`) is held by another process; any other failure is an I/O failure that names
/// the step and keeps its source. Catches every failure of the lock read as held elsewhere (a
/// bad descriptor would be asked again forever) or the lock held read as an I/O failure.
#[test]
fn each_flock_failure_has_its_own_error() {
    let held = flock_err(&pack("p"))(rustix::io::Errno::WOULDBLOCK);
    assert!(
        matches!(&held, EntryError::HeldByOtherProcess { pack: p } if *p == pack("p")),
        "{held:?}"
    );
    let bad = flock_err(&pack("p"))(rustix::io::Errno::BADF);
    assert!(
        matches!(&bad, EntryError::Io { pack: p, op: "flock", source }
            if *p == pack("p") && source.raw_os_error() == Some(rustix::io::Errno::BADF.raw_os_error())),
        "{bad:?}"
    );
}

#[test]
fn a_second_store_cannot_open_a_locked_entry_and_changes_nothing_of_it() {
    let dir = scratch("inproc-flock");
    let first = store(&dir, Some(BOOT));
    let e = open(&first, "p", 2 * MIB);
    publish(&e, 1, 9);
    let second = store(&dir, Some(BOOT));
    let err = second.open(&spec("p", 2 * MIB)).err().unwrap();
    assert!(
        matches!(err, EntryError::HeldByOtherProcess { .. }),
        "the second opener loses the lock: {err:?}"
    );
    assert!(second.packs().is_empty());
    assert_eq!(e.read_cell(1).unwrap(), cell_bytes(&e, 1, 9));
    assert_eq!(
        std::fs::metadata(e.path(FileKind::Data)).unwrap().len(),
        2 * MIB
    );
    // Once the first store and its entry are gone, the lock is free.
    drop(e);
    drop(first);
    second.open(&spec("p", 2 * MIB)).unwrap();
}

#[test]
fn a_pack_too_large_is_refused_before_any_file_is_made() {
    let dir = scratch("inproc-too-large");
    let s = store(&dir, Some(BOOT));
    let size = (u64::from(u32::MAX) + 1) << 20;
    let err = s.open(&spec("huge", size)).err().unwrap();
    assert!(matches!(err, EntryError::TooLarge { size: got, .. } if got == size));
    let entries: Vec<_> = std::fs::read_dir(s.dir()).unwrap().collect();
    assert!(entries.is_empty(), "no directory or file was made");
}

#[test]
fn the_entries_of_a_key_are_those_open_under_it_whatever_their_roots() {
    let dir = scratch("inproc-entries-of");
    let s = store(&dir, Some(BOOT));
    let key = PackKey("k".to_owned());
    let etag = PackId {
        key: key.clone(),
        root: PackRoot::Etag(Generation([2; 16])),
    };
    assert!(s.entries_of(&key).is_empty(), "nothing is open yet");
    // Keys that sort just before `k` and just after it, `k` a prefix of them, are not its.
    for other in ["j", "k0", "kk"] {
        open(&s, other, MIB);
    }
    let digest = open(&s, "k", MIB);
    s.open(&EntrySpec {
        pack: etag.clone(),
        size: 2 * MIB,
    })
    .unwrap();
    let packs: Vec<PackId> = s
        .entries_of(&key)
        .iter()
        .map(|e| e.pack().clone())
        .collect();
    assert_eq!(packs, [digest.pack().clone(), etag.clone()]);
    assert!(s.remove(&etag).unwrap());
    let packs: Vec<PackId> = s
        .entries_of(&key)
        .iter()
        .map(|e| e.pack().clone())
        .collect();
    assert_eq!(packs, [pack("k")], "a removed entry is not found");
}

#[test]
fn committed_cells_come_back_present_after_a_crash_in_the_same_boot_and_uncommitted_ones_absent() {
    let dir = scratch("inproc-same-boot");
    {
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", 3 * MIB + 10);
        publish(&e, 0, 1);
        publish(&e, 3, 4);
        let report = e.commit_batch().unwrap();
        assert_eq!(
            (report.data_syncs, report.cells_durable, report.records),
            (1, 2, 2)
        );
        publish(&e, 1, 2);
        e.touch(5_000, 0);
        // Dropped without close: a process crash.
    }
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", 3 * MIB + 10);
    let durable_present = tierstore_fetch_api::cell::CellByte::new(CellState::Present, true);
    assert_eq!(e.load(0), Some(durable_present));
    assert_eq!(e.load(3), Some(durable_present));
    assert_eq!(state(&e, 1), CellState::Absent, "never committed");
    assert_eq!(state(&e, 2), CellState::Absent);
    assert_eq!(e.read_cell(0).unwrap(), cell_bytes(&e, 0, 1));
    assert_eq!(e.read_cell(3).unwrap(), cell_bytes(&e, 3, 4));
}

#[test]
fn cells_of_another_boot_or_of_no_boot_id_come_back_recheck_and_a_recheck_settles_durably() {
    for (name, boot) in [("other", Some(OTHER_BOOT)), ("unknown", None)] {
        let dir = scratch(&format!("inproc-boot-{name}"));
        {
            let s = store(&dir, Some(BOOT));
            let e = open(&s, "p", 2 * MIB);
            publish(&e, 0, 1);
            publish(&e, 1, 2);
            e.commit_batch().unwrap();
            s.close().unwrap();
        }
        {
            let s = store(&dir, boot);
            let e = open(&s, "p", 2 * MIB);
            assert_eq!(state(&e, 0), CellState::Recheck, "{name}");
            assert_eq!(state(&e, 1), CellState::Recheck, "{name}");
            assert_eq!(e.counts().recheck, 2);
            // The server re-hashes a recheck cell and settles it.
            assert_eq!(e.read_cell(0).unwrap(), cell_bytes(&e, 0, 1));
            assert!(e.settle(0, Settle::RecheckOk));
            assert!(e.settle(1, Settle::RecheckFailed));
            assert_eq!(e.commit_batch().unwrap().records, 1, "{name}");
            s.close().unwrap();
        }
        // In the boot that settled it, the cell is trusted again; the failed one stays absent.
        let s = store(&dir, boot);
        let e = open(&s, "p", 2 * MIB);
        if boot.is_some() {
            assert_eq!(state(&e, 0), CellState::Present, "{name}");
        } else {
            assert_eq!(
                state(&e, 0),
                CellState::Recheck,
                "no boot id trusts nothing"
            );
        }
        assert_eq!(state(&e, 1), CellState::Absent, "{name}");
    }
}

#[test]
fn a_closed_entry_keeps_its_last_use_and_a_reopen_finds_it_present() {
    let dir = scratch("inproc-close");
    {
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", MIB);
        publish(&e, 0, 7);
        e.commit_batch().unwrap();
        e.touch(42_000, 0);
        s.close().unwrap();
    }
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", MIB);
    assert_eq!(e.last_use(), 42_000);
    assert_eq!(state(&e, 0), CellState::Present);
    assert_eq!(e.read_cell(0).unwrap(), cell_bytes(&e, 0, 7));
}

#[test]
fn opening_a_pack_again_gives_the_same_entry_and_another_size_is_refused() {
    let dir = scratch("inproc-reopen");
    let s = store(&dir, Some(BOOT));
    let a = s.open(&spec("p", MIB)).unwrap();
    let b = s.open(&spec("p", MIB)).unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    assert!(s.get(&pack("p")).is_some());
    assert!(s.get(&pack("q")).is_none());
    let err = s.open(&spec("p", 2 * MIB)).err().unwrap();
    assert!(matches!(
        err,
        EntryError::SizeMismatch {
            size: s2,
            existing: MIB,
            ..
        } if s2 == 2 * MIB
    ));
}

#[test]
fn a_data_file_of_another_length_is_sized_to_the_pack_at_open() {
    let dir = scratch("inproc-resize");
    {
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", 2 * MIB);
        // A power loss can lose an ftruncate that was never synced.
        std::fs::OpenOptions::new()
            .write(true)
            .open(e.path(FileKind::Data))
            .unwrap()
            .set_len(10)
            .unwrap();
        s.close().unwrap();
    }
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", 2 * MIB);
    assert_eq!(
        std::fs::metadata(e.path(FileKind::Data)).unwrap().len(),
        2 * MIB
    );
}

/// Asserts that the cells a journal or snapshot names are not trusted over a data file that is
/// not the one they were written for: with the data file removed (a sweep of an older release
/// unlinked it first, and another process opened the pack before the journal and snapshot were
/// unlinked: its open makes a new, empty data file) or cut to 10 bytes (a power loss), an entry committed and
/// then crashed (journal only) or closed (snapshot) opens with every cell absent, and none comes
/// back at the open after it. Trusted, the cells would be read from the new file's hole: zeros,
/// at full length and with no error.
#[test]
fn cells_are_not_restored_over_a_data_file_that_was_removed_or_cut_short() {
    for (name, closed, cut) in [
        ("crash-removed", false, None),
        ("close-removed", true, None),
        ("crash-cut", false, Some(10)),
        ("close-cut", true, Some(10)),
    ] {
        let dir = scratch(&format!("inproc-stale-{name}"));
        let paths: Vec<_> = {
            let s = store(&dir, Some(BOOT));
            let e = open(&s, "p", 2 * MIB);
            publish(&e, 0, 7);
            publish(&e, 1, 8);
            e.commit_batch().unwrap();
            let paths = FileKind::ALL.iter().map(|k| e.path(*k)).collect();
            if closed {
                s.close().unwrap();
            }
            // Otherwise dropped without close: a process crash.
            paths
        };
        match cut {
            None => std::fs::remove_file(&paths[0]).unwrap(),
            Some(len) => std::fs::OpenOptions::new()
                .write(true)
                .open(&paths[0])
                .unwrap()
                .set_len(len)
                .unwrap(),
        }
        {
            let s = store(&dir, Some(BOOT));
            let e = open(&s, "p", 2 * MIB);
            assert_eq!(state(&e, 0), CellState::Absent, "{name}");
            assert_eq!(state(&e, 1), CellState::Absent, "{name}");
            assert_eq!(e.counts().present, 0, "{name}");
            s.close().unwrap();
        }
        // Closed again, nothing of the old cells comes back.
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", 2 * MIB);
        assert_eq!(e.counts().present, 0, "{name}");
    }
}

/// Asserts that an open that cannot remove the stale journal state beside a new data file fails,
/// naming its step, and restores nothing: here a directory in the place of the snapshot.
#[test]
fn an_open_that_cannot_remove_stale_state_fails_and_names_its_step() {
    let dir = scratch("inproc-stale-fails");
    let paths: Vec<_> = {
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", MIB);
        publish(&e, 0, 7);
        e.commit_batch().unwrap();
        s.close().unwrap();
        FileKind::ALL.iter().map(|k| e.path(*k)).collect()
    };
    std::fs::remove_file(&paths[0]).unwrap();
    std::fs::remove_file(&paths[2]).unwrap();
    std::fs::create_dir(&paths[2]).unwrap();
    std::fs::write(paths[2].join("x"), b"x").unwrap();
    let s = store(&dir, Some(BOOT));
    let err = s.open(&spec("p", MIB)).err().unwrap();
    assert!(
        matches!(
            err,
            EntryError::Io {
                op: "remove the journal state of another data file",
                ..
            }
        ),
        "{err:?}"
    );
    assert!(s.packs().is_empty());
}

#[test]
fn removing_an_unheld_entry_unlinks_every_file_and_a_held_or_unknown_one_is_kept() {
    let dir = scratch("inproc-remove");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", MIB);
    publish(&e, 0, 3);
    e.commit_batch().unwrap();
    e.hold(HolderId(1));
    assert!(
        !s.remove(&pack("p")).unwrap(),
        "a held entry is not removed"
    );
    assert!(!s.remove(&pack("none")).unwrap());
    assert!(e.release(HolderId(1)));
    let paths: Vec<_> = FileKind::ALL.iter().map(|k| e.path(*k)).collect();
    assert!(s.remove(&pack("p")).unwrap());
    for p in &paths {
        assert!(!p.exists(), "{} is unlinked", p.display());
    }
    assert!(s.packs().is_empty());
    assert!(s.get(&pack("p")).is_none());
    drop(e);
    // The next open makes a new, empty entry.
    let again = open(&s, "p", MIB);
    assert_eq!(state(&again, 0), CellState::Absent);
}

#[test]
fn a_failed_unlink_keeps_the_entry_listed_and_a_retry_finishes_the_removal() {
    let dir = scratch("inproc-remove-fails");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", MIB);
    // A non-empty directory where the snapshot's temporary file would be cannot be unlinked.
    let blocker = e.path(FileKind::SnapshotTemp);
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();
    let err = s.remove(&pack("p")).err().unwrap();
    assert!(matches!(
        err,
        EntryError::Io {
            op: "unlink entry file",
            ..
        }
    ));
    assert_eq!(s.packs(), vec![pack("p")], "still listed");
    std::fs::remove_dir_all(&blocker).unwrap();
    assert!(s.remove(&pack("p")).unwrap());
    assert!(!e.path(FileKind::Data).exists());
}

#[test]
fn open_failures_name_their_step() {
    // The cache directory is a file: the store cannot make its entries' directory.
    let dir = scratch("inproc-open-fails");
    let file = dir.join("cache");
    std::fs::write(&file, b"").unwrap();
    let err = InProcStore::new(&file, Some(BOOT)).err().unwrap();
    assert!(matches!(err, StoreError::Dir { ref path, .. } if *path == file.join(PACKS_DIR)));

    // A file where the entry's `aa` directory would be.
    let s = store(&dir, Some(BOOT));
    let hash = file_hash(&pack("p"));
    std::fs::write(s.dir().join(&hash[0..2]), b"").unwrap();
    let err = s.open(&spec("p", MIB)).err().unwrap();
    assert!(matches!(
        err,
        EntryError::Io {
            op: "make entry directory",
            ..
        }
    ));
    std::fs::remove_file(s.dir().join(&hash[0..2])).unwrap();

    // A directory where the data file would be.
    let entry_dir = s.dir().join(&hash[0..2]).join(&hash[2..4]);
    std::fs::create_dir_all(entry_dir.join(format!("{hash}.pack"))).unwrap();
    let err = s.open(&spec("p", MIB)).err().unwrap();
    assert!(matches!(
        err,
        EntryError::Io {
            op: "open data file",
            ..
        }
    ));
    assert!(s.packs().is_empty());
}

#[test]
fn entries_and_packs_list_every_open_entry_in_pack_order() {
    let dir = scratch("inproc-entries");
    let s = store(&dir, Some(BOOT));
    let b = open(&s, "b", 2 * MIB);
    let a = open(&s, "a", MIB);
    publish(&b, 1, 1);
    b.hold(HolderId(4));
    a.touch(9_000, 0);
    assert_eq!(s.packs(), vec![pack("a"), pack("b")]);
    let infos = s.entries();
    assert_eq!(infos.len(), 2);
    assert_eq!(
        (infos[0].pack.clone(), infos[0].last_use),
        (pack("a"), 9_000)
    );
    assert_eq!(
        (infos[1].size, infos[1].holders, infos[1].counts.present),
        (2 * MIB, 1, 1)
    );
    // A claimed cell counts as used too.
    let won = b.claim(run(0, 1));
    assert_eq!(s.entries()[1].counts.used(), 2);
    b.abandon(won.into_iter().next().unwrap());
    assert_eq!(state(&b, 0), CellState::Absent);
    assert_eq!(byte(CellState::Absent), b.load(0).unwrap());
}

#[test]
fn a_close_that_fails_on_one_entry_still_closes_the_others_and_returns_the_error() {
    let dir = scratch("inproc-close-fails");
    {
        let s = store(&dir, Some(BOOT));
        let a = open(&s, "a", MIB);
        let b = open(&s, "b", MIB);
        b.touch(77_000, 0);
        // A non-empty directory where `a`'s new snapshot would be written: its fold fails.
        let blocker = a.path(FileKind::SnapshotTemp);
        std::fs::create_dir(&blocker).unwrap();
        std::fs::write(blocker.join("x"), b"x").unwrap();
        let err = s.close().err().unwrap();
        assert!(matches!(err, EntryError::Io { .. }), "{err:?}");
        std::fs::remove_dir_all(&blocker).unwrap();
    }
    // `b` was closed after `a` failed: only a fold records its last use.
    let s = store(&dir, Some(BOOT));
    assert_eq!(open(&s, "b", MIB).last_use(), 77_000);
}

/// Asserts that the let-go past a bound closes at most its cap of entries in one call, least
/// recently used first, so that a backlog is let go over calls; and that repeated calls bring
/// the open entries down to the bound, and then let none go.
#[test]
fn letting_go_past_a_bound_closes_at_most_its_cap_in_one_call() {
    let dir = scratch("inproc-let-go-cap");
    let s = store(&dir, Some(BOOT));
    for n in 0..10_u64 {
        open(&s, &format!("e{n}"), MIB).touch(1_000 + n, 0);
    }
    let counts: Vec<usize> = (0..4)
        .map(|_| s.let_go_unused_past(2, 3).unwrap())
        .collect();
    assert_eq!(counts, [3, 3, 2, 0]);
    assert_eq!(s.packs(), vec![pack("e8"), pack("e9")]);
}

/// Asserts that the let-go past a bound of open entries lets go of none at or under it, of the
/// least recently used past it (ties in the order of their packs), and never of an entry in use
/// however old: the entries in use are kept past a bound they alone exceed.
#[test]
fn letting_go_past_a_bound_lets_go_of_the_least_recently_used_and_keeps_those_in_use() {
    let dir = scratch("inproc-let-go-past");
    let s = store(&dir, Some(BOOT));
    for (name, at) in [("a", 3_000), ("b", 1_000), ("c", 2_000), ("d", 1_000)] {
        open(&s, name, MIB).touch(at, 0);
    }
    let in_use = open(&s, "e", MIB);
    assert_eq!(
        s.let_go_unused_past(5, usize::MAX).unwrap(),
        0,
        "none at the bound"
    );
    assert_eq!(s.let_go_unused_past(3, usize::MAX).unwrap(), 2);
    assert_eq!(s.packs(), vec![pack("a"), pack("c"), pack("e")]);
    assert_eq!(s.let_go_unused_past(2, usize::MAX).unwrap(), 1);
    assert_eq!(s.packs(), vec![pack("a"), pack("e")]);
    assert_eq!(s.let_go_unused_past(0, usize::MAX).unwrap(), 1);
    assert_eq!(
        s.packs(),
        vec![pack("e")],
        "the entry in use is kept past the bound"
    );
    drop(in_use);
    assert_eq!(s.let_go_unused_past(0, usize::MAX).unwrap(), 1);
    assert!(s.packs().is_empty());
}

#[test]
fn letting_go_unlocks_the_entries_nothing_uses_and_keeps_those_in_use_until_they_are_not() {
    let dir = scratch("inproc-let-go");
    let first = store(&dir, Some(BOOT));
    let unused = open(&first, "unused", MIB);
    publish(&unused, 0, 5);
    unused.commit_batch().unwrap();
    drop(unused);
    let in_use = open(&first, "in-use", MIB);
    let held = open(&first, "held", MIB);
    held.hold(HolderId(1));
    drop(held);
    assert_eq!(first.let_go_unused().unwrap(), 1);
    assert_eq!(first.packs(), vec![pack("held"), pack("in-use")]);
    assert!(first.get(&pack("unused")).is_none());
    let second = store(&dir, Some(BOOT));
    let opened = open(&second, "unused", MIB);
    assert_eq!(
        state(&opened, 0),
        CellState::Present,
        "the cell committed before the let-go comes back in the next opener"
    );
    assert_eq!(opened.read_cell(0).unwrap(), cell_bytes(&opened, 0, 5));
    for name in ["in-use", "held"] {
        let err = second.open(&spec(name, MIB)).err().unwrap();
        assert!(
            matches!(err, EntryError::HeldByOtherProcess { .. }),
            "{name} stays locked by the first: {err:?}"
        );
    }
    // Nothing changed: a second call lets nothing go.
    assert_eq!(first.let_go_unused().unwrap(), 0);
    drop(in_use);
    assert!(first.entry(&pack("held")).unwrap().release(HolderId(1)));
    assert_eq!(first.let_go_unused().unwrap(), 2);
    assert!(first.packs().is_empty());
    open(&second, "in-use", MIB);
    open(&second, "held", MIB);
}

#[test]
fn dropping_the_unused_entries_unlocks_them_without_a_fold_and_keeps_those_in_use() {
    let dir = scratch("inproc-drop-unused");
    let first = store(&dir, Some(BOOT));
    let unused = open(&first, "unused", 2 * MIB);
    publish(&unused, 0, 5);
    unused.commit_batch().unwrap();
    publish(&unused, 1, 6);
    unused.touch(88_000, 0);
    let snapshot = unused.path(FileKind::Snapshot);
    let before = std::fs::read(&snapshot).unwrap();
    drop(unused);
    let in_use = open(&first, "in-use", MIB);
    let held = open(&first, "held", MIB);
    held.hold(HolderId(1));
    drop(held);
    assert_eq!(first.drop_unused(), 1);
    assert_eq!(first.packs(), vec![pack("held"), pack("in-use")]);
    assert_eq!(
        std::fs::read(&snapshot).unwrap(),
        before,
        "no fold wrote a new snapshot"
    );
    let second = store(&dir, Some(BOOT));
    let opened = open(&second, "unused", 2 * MIB);
    assert_eq!(
        state(&opened, 0),
        CellState::Present,
        "the committed cell comes back from the journal's replay"
    );
    assert_eq!(opened.read_cell(0).unwrap(), cell_bytes(&opened, 0, 5));
    assert_eq!(
        state(&opened, 1),
        CellState::Absent,
        "a cell published and not committed does not"
    );
    assert_ne!(
        opened.last_use(),
        88_000,
        "the last use since the last fold is not recorded"
    );
    for name in ["in-use", "held"] {
        let err = second.open(&spec(name, MIB)).err().unwrap();
        assert!(
            matches!(err, EntryError::HeldByOtherProcess { .. }),
            "{name} stays locked by the first: {err:?}"
        );
    }
    assert_eq!(first.drop_unused(), 0, "a second call drops nothing");
    drop(in_use);
    assert!(first.entry(&pack("held")).unwrap().release(HolderId(1)));
    assert_eq!(first.drop_unused(), 2);
    assert!(first.packs().is_empty());
    open(&second, "in-use", MIB);
    open(&second, "held", MIB);
}

#[test]
fn a_close_that_fails_at_the_let_go_still_lets_every_entry_go_and_returns_the_error() {
    let dir = scratch("inproc-let-go-fails");
    let first = store(&dir, Some(BOOT));
    let a = open(&first, "a", MIB);
    let b = open(&first, "b", MIB);
    // A non-empty directory where `a`'s new snapshot would be written: its fold fails.
    let blocker = a.path(FileKind::SnapshotTemp);
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();
    drop((a, b));
    let err = first.let_go_unused().err().unwrap();
    assert!(matches!(err, EntryError::Io { .. }), "{err:?}");
    assert!(first.packs().is_empty(), "both entries were let go");
    std::fs::remove_dir_all(&blocker).unwrap();
    let second = store(&dir, Some(BOOT));
    open(&second, "a", MIB);
    open(&second, "b", MIB);
}
