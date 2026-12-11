//! The closed entries a removal keeps ([`InProcStore::keep_packs`]): those of the packs the
//! store's caller names, by the key each entry's snapshot holds, whether this store closed the
//! entry or an earlier process left it, and every closed entry while the caller cannot name the
//! packs yet. An entry whose snapshot cannot be read is removed as before.
//!
//! Catches: a removal that deletes the entry of a pack a running job is going to read (after a
//! restart or a hand-over its packs are closed until they are opened again), one that keeps an
//! entry whose pack is no longer named, and one that removes entries while the packs to keep are
//! not known yet.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tierstore_fetch_api::entry::Entry as _;
use tierstore_fetch_api::ids::PackKey;
use tierstore_journal::FileKind;

use super::{BOOT, MIB, open, publish, scratch, store};
use crate::inproc::{ClosedEntries, InProcStore, KeepPacks};

/// The path of the entry file of `kind` whose data file is `data`.
fn file_of(data: &Path, kind: FileKind) -> PathBuf {
    let mut name = data.with_extension("").into_os_string();
    name.push(kind.suffix());
    PathBuf::from(name)
}

/// The bytes the files of the entry whose data file is `data` take on the volume: their blocks.
fn on_disk(data: &Path) -> u64 {
    FileKind::ALL
        .iter()
        .map(|kind| std::fs::metadata(file_of(data, *kind)).map_or(0, |m| m.blocks() * 512))
        .sum()
}

/// Whether no file of the entry whose data file is `data` is left.
fn gone(data: &Path) -> bool {
    FileKind::ALL
        .iter()
        .all(|kind| !file_of(data, *kind).exists())
}

/// Whether the data, journal and snapshot of the entry whose data file is `data` are there.
fn whole(data: &Path) -> bool {
    [FileKind::Data, FileKind::Journal, FileKind::Snapshot]
        .iter()
        .all(|kind| file_of(data, *kind).exists())
}

/// Opens pack `name` of 2 MiB in `s`, publishes its first cell and commits it, and lets it go:
/// the path of its data file. The let-go's fold writes its snapshot, which names the pack.
fn closed(s: &InProcStore, name: &str) -> PathBuf {
    let e = open(s, name, 2 * MIB);
    publish(&e, 0, 7);
    e.commit_batch().unwrap();
    let data = e.path(FileKind::Data);
    drop(e);
    assert_eq!(s.let_go_unused().unwrap(), 1, "{name} let go");
    data
}

/// What names the packs of `names` to keep.
fn naming(names: &[&str]) -> KeepPacks {
    let named: BTreeSet<PackKey> = names.iter().map(|n| PackKey((*n).to_owned())).collect();
    Arc::new(move || Some(named.clone()))
}

/// Asserts that a removal keeps, whole and counted, the entry of a pack named, and removes the
/// others it passes for its excess (oldest first, as without a name); and that once the pack is
/// no longer named, the next removal takes its entry too.
#[test]
fn a_removal_keeps_the_entry_of_a_pack_named_and_removes_the_others() {
    let dir = scratch("inproc-kept-named");
    let s = store(&dir, Some(BOOT));
    let (a, b, c) = (closed(&s, "a"), closed(&s, "b"), closed(&s, "c"));
    let (ba, bb, bc) = (on_disk(&a), on_disk(&b), on_disk(&c));
    s.keep_packs(naming(&["b"]));
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries {
            entries: 2,
            bytes: ba + bc
        }
    );
    assert!(
        gone(&a) && gone(&c),
        "the entries no name keeps are removed"
    );
    assert!(whole(&b), "the entry of the pack named is kept whole");
    assert_eq!(s.closed_bytes(), bb, "and stays counted closed");
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries::default(),
        "kept again"
    );
    s.keep_packs(naming(&[]));
    assert_eq!(
        s.remove_closed(1),
        ClosedEntries {
            entries: 1,
            bytes: bb
        }
    );
    assert!(gone(&b), "no longer named, it is removed");
    assert_eq!(s.closed_bytes(), 0);
}

/// Asserts that while the caller cannot name the packs yet (its answer is none), a removal keeps
/// every closed entry, whatever its excess; that the caller is asked once for each removal with an
/// excess, and not for a removal of nothing; and that once it names the packs, the entries of the
/// others are removed.
#[test]
fn a_removal_keeps_every_entry_until_the_packs_to_keep_are_named() {
    let dir = scratch("inproc-kept-unknown");
    let s = store(&dir, Some(BOOT));
    let (a, b) = (closed(&s, "a"), closed(&s, "b"));
    let counted = s.closed_bytes();
    let asked = Arc::new(AtomicUsize::new(0));
    let asks = asked.clone();
    s.keep_packs(Arc::new(move || {
        asks.fetch_add(1, Ordering::SeqCst);
        None
    }));
    assert_eq!(s.remove_closed(0), ClosedEntries::default());
    assert_eq!(asked.load(Ordering::SeqCst), 0, "not asked for no excess");
    assert_eq!(s.remove_closed(u64::MAX), ClosedEntries::default());
    assert_eq!(asked.load(Ordering::SeqCst), 1, "asked once for a removal");
    assert!(whole(&a) && whole(&b), "every closed entry is kept");
    assert_eq!(s.closed_bytes(), counted, "and stays counted");
    s.keep_packs(naming(&["a"]));
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    assert!(whole(&a) && gone(&b));
}

/// Asserts that an entry an earlier process left, which the store knows only by the path of its
/// files, is kept by the key of its pack that its snapshot holds: of two entries left, the one
/// whose pack is named is kept and the other removed.
#[test]
fn an_entry_left_by_an_earlier_process_is_kept_by_the_key_its_snapshot_holds() {
    let dir = scratch("inproc-kept-left");
    let (named, other) = {
        let earlier = store(&dir, Some(BOOT));
        (closed(&earlier, "named"), closed(&earlier, "other"))
    };
    let s = store(&dir, Some(BOOT));
    assert_eq!(s.count_left().entries, 2);
    s.keep_packs(naming(&["named"]));
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    assert!(whole(&named), "the entry of the pack named is kept");
    assert!(gone(&other), "the other is removed");
}

/// Asserts that an entry whose snapshot is gone, or cannot be read as one, is removed though its
/// pack is named: its key cannot be read, and an open of it would start it empty anyway.
#[test]
fn an_entry_whose_snapshot_cannot_be_read_is_removed_though_its_pack_is_named() {
    let dir = scratch("inproc-kept-unreadable");
    let s = store(&dir, Some(BOOT));
    let (missing, torn, kept) = (
        closed(&s, "missing"),
        closed(&s, "torn"),
        closed(&s, "kept"),
    );
    std::fs::remove_file(file_of(&missing, FileKind::Snapshot)).unwrap();
    std::fs::write(file_of(&torn, FileKind::Snapshot), b"not a snapshot").unwrap();
    s.keep_packs(naming(&["missing", "torn", "kept"]));
    assert_eq!(s.remove_closed(u64::MAX).entries, 2);
    assert!(gone(&missing) && gone(&torn), "no key read, no entry kept");
    assert!(whole(&kept));
}

/// Asserts that the debug form of a store says whether it was given what to keep, and shows no
/// more of it.
#[test]
fn the_debug_form_of_a_store_says_whether_it_keeps_named_packs() {
    let dir = scratch("inproc-kept-debug");
    let s = store(&dir, Some(BOOT));
    assert!(format!("{s:?}").contains("Keep(false)"));
    s.keep_packs(naming(&[]));
    assert!(format!("{s:?}").contains("Keep(true)"));
}
