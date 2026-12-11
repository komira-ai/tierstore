//! The closed entries a removal keeps because a hold names their packs: a hold of whole packs by
//! key ([`InProcStore::hold_packs`], what a live placement of the tree store holds), matched by the
//! pack each entry's snapshot holds, read once for as long as the entry is counted, whether this
//! store closed the entry or an earlier process left it; its end on the clock of holds; and every
//! closed entry while the holds are not known ([`InProcStore::await_holds`]). An entry whose
//! snapshot cannot be read is removed as before.
//!
//! Catches: a removal that deletes the entry of a pack a running job is going to read (after a
//! restart or a hand-over its packs are closed until they are opened again), one that keeps an
//! entry whose hold has ended, one that removes entries while the holds are not known yet, and one
//! that reads the snapshot of a kept entry again at every pass.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry as _, EntryStore as _};
use tierstore_fetch_api::ids::{HolderId, PackKey};
use tierstore_journal::FileKind;

use super::{BOOT, MIB, open, publish, scratch, spec, store};
use crate::inproc::fold_hooks::Step;
use crate::inproc::{ClosedEntries, InProcStore};

/// The holders of these tests.
const H1: HolderId = HolderId(1);
const H2: HolderId = HolderId(2);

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

/// The keys of the packs `names`.
fn keys(names: &[&str]) -> BTreeSet<PackKey> {
    names.iter().map(|n| PackKey((*n).to_owned())).collect()
}

/// Asserts that a removal keeps, whole and counted, the entry of a pack held whole, and removes
/// the others it passes for its excess (oldest first, as with no hold); that a second holder of the
/// same pack keeps it when the first ends; and that once its last holder ends (`drop_holder`, which
/// counts the pack), the next removal takes its entry too.
#[test]
fn a_removal_keeps_the_entry_of_a_pack_held_whole_until_its_last_holder_ends() {
    let dir = scratch("inproc-kept-held");
    let s = store(&dir, Some(BOOT));
    let (a, b, c) = (closed(&s, "a"), closed(&s, "b"), closed(&s, "c"));
    let (ba, bb, bc) = (on_disk(&a), on_disk(&b), on_disk(&c));
    s.hold_packs(H1, keys(&["b"]), None);
    s.hold_packs(H2, keys(&["b", "x"]), None);
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries {
            entries: 2,
            bytes: ba + bc
        }
    );
    assert!(
        gone(&a) && gone(&c),
        "the entries no hold keeps are removed"
    );
    assert!(whole(&b), "the entry of the pack held is kept whole");
    assert_eq!(s.closed_bytes(), bb, "and stays counted closed");
    assert_eq!(s.drop_holder(H1), 1, "one pack held whole");
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries::default(),
        "the second holder keeps it"
    );
    assert_eq!(s.drop_holder(H2), 2);
    assert_eq!(s.drop_holder(H2), 0, "ended already");
    assert_eq!(
        s.remove_closed(1),
        ClosedEntries {
            entries: 1,
            bytes: bb
        }
    );
    assert!(gone(&b), "no longer held, it is removed");
    assert_eq!(s.closed_bytes(), 0);
}

/// Asserts that a hold of whole packs replaces what its holder held before, and that a hold of no
/// pack ends it: the entry of the pack the hold moved off is removed, that of the pack it moved to
/// kept, and with no pack held neither is kept.
#[test]
fn a_hold_of_whole_packs_replaces_the_holders_last_and_ends_with_no_pack() {
    let dir = scratch("inproc-kept-replace");
    let s = store(&dir, Some(BOOT));
    let (a, b) = (closed(&s, "a"), closed(&s, "b"));
    s.hold_packs(H1, keys(&["a"]), None);
    s.hold_packs(H1, keys(&["b"]), None);
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    assert!(gone(&a) && whole(&b), "held: b alone");
    s.hold_packs(H1, BTreeSet::new(), None);
    assert_eq!(s.drop_holder(H1), 0, "a hold of no pack held none");
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    assert!(gone(&b));
}

/// Asserts that a hold of whole packs with an end keeps its pack until the clock of holds reaches
/// the end, and not after; that one taken before the holds are known keeps it whatever its end (no
/// clock is known yet to read it on); that a new end moves it, none keeping it until the holder
/// ends; and that a new end for a holder that holds no pack whole is nothing.
#[test]
fn a_hold_of_whole_packs_ends_at_its_end_on_the_clock_of_holds() {
    let dir = scratch("inproc-kept-until");
    let s = store(&dir, Some(BOOT));
    let a = closed(&s, "a");
    let clock = Arc::new(ManualClock::new());
    s.hold_packs(H1, keys(&["a"]), Some(1_000));
    s.hold_packs_until(H2, Some(0));
    assert_eq!(s.remove_closed(u64::MAX).entries, 0, "no clock yet");
    s.holds_known(clock.clone());
    clock.advance(999);
    assert_eq!(s.remove_closed(u64::MAX).entries, 0, "before its end");
    s.hold_packs_until(H1, None);
    clock.advance(10_000);
    assert_eq!(s.remove_closed(u64::MAX).entries, 0, "no end");
    s.hold_packs_until(H1, Some(5_000));
    assert_eq!(s.remove_closed(u64::MAX).entries, 1, "past its new end");
    assert!(gone(&a));
}

/// Asserts that while the holds are not known, a removal keeps every closed entry, whatever its
/// excess, those no hold names included; and that once they are known, the entries no hold keeps
/// are removed. A removal of nothing removes nothing.
#[test]
fn a_removal_keeps_every_entry_until_the_holds_are_known() {
    let dir = scratch("inproc-kept-unknown");
    let s = store(&dir, Some(BOOT));
    let (a, b) = (closed(&s, "a"), closed(&s, "b"));
    let counted = s.closed_bytes();
    s.await_holds();
    assert_eq!(s.remove_closed(0), ClosedEntries::default());
    assert_eq!(s.remove_closed(u64::MAX), ClosedEntries::default());
    s.hold_packs(H1, keys(&["a"]), None);
    assert_eq!(s.remove_closed(u64::MAX), ClosedEntries::default());
    assert!(whole(&a) && whole(&b), "every closed entry is kept");
    assert_eq!(s.closed_bytes(), counted, "and stays counted");
    s.holds_known(Arc::new(ManualClock::new()));
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    assert!(whole(&a) && gone(&b));
}

/// Asserts that an entry an earlier process left, which the store knows only by the path of its
/// files, is kept by the pack its snapshot holds: of two entries left, the one whose pack is held
/// is kept and the other removed.
#[test]
fn an_entry_left_by_an_earlier_process_is_kept_by_the_pack_its_snapshot_holds() {
    let dir = scratch("inproc-kept-left");
    let (held, other) = {
        let earlier = store(&dir, Some(BOOT));
        (closed(&earlier, "held"), closed(&earlier, "other"))
    };
    let s = store(&dir, Some(BOOT));
    assert_eq!(s.count_left().entries, 2);
    s.hold_packs(H1, keys(&["held"]), None);
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    assert!(whole(&held), "the entry of the pack held is kept");
    assert!(gone(&other), "the other is removed");
}

/// Asserts that an entry whose snapshot is gone, or cannot be read as one, is removed though its
/// pack is held: its pack cannot be read, and an open of it would start it empty anyway.
#[test]
fn an_entry_whose_snapshot_cannot_be_read_is_removed_though_its_pack_is_held() {
    let dir = scratch("inproc-kept-unreadable");
    let s = store(&dir, Some(BOOT));
    let (missing, torn, kept) = (
        closed(&s, "missing"),
        closed(&s, "torn"),
        closed(&s, "kept"),
    );
    std::fs::remove_file(file_of(&missing, FileKind::Snapshot)).unwrap();
    std::fs::write(file_of(&torn, FileKind::Snapshot), b"not a snapshot").unwrap();
    s.hold_packs(H1, keys(&["missing", "torn", "kept"]), None);
    assert_eq!(s.remove_closed(u64::MAX).entries, 2);
    assert!(gone(&missing) && gone(&torn), "no pack read, no entry kept");
    assert!(whole(&kept));
}

/// Asserts that the pack of a kept entry is read from its snapshot once: a removal that kept it
/// read it, so a later one keeps it with its snapshot torn meanwhile, and reads no snapshot (the
/// hooks see no read); and that a removal with no hold reads none at all.
#[test]
fn the_pack_of_a_kept_entry_is_read_once_while_it_is_counted() {
    let dir = scratch("inproc-kept-once");
    let s = store(&dir, Some(BOOT));
    let (a, b) = (closed(&s, "a"), closed(&s, "b"));
    let reads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = reads.clone();
    s.hooks().watch(move |step| {
        if let Step::ReadsPack(stem) = step {
            seen.lock().unwrap().push(stem);
        }
    });
    s.hold_packs(H1, keys(&["a"]), None);
    assert_eq!(s.remove_closed(1).entries, 1);
    assert!(whole(&a) && gone(&b));
    assert_eq!(reads.lock().unwrap().len(), 2, "a and b read once each");
    std::fs::write(file_of(&a, FileKind::Snapshot), b"not a snapshot").unwrap();
    assert_eq!(
        s.remove_closed(u64::MAX).entries,
        0,
        "kept by the pack read before"
    );
    assert_eq!(reads.lock().unwrap().len(), 2, "and not read again");
    s.drop_holder(H1);
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    let c = closed(&s, "c");
    assert_eq!(s.remove_closed(u64::MAX).entries, 1);
    assert!(gone(&c));
    assert_eq!(reads.lock().unwrap().len(), 2, "no hold: nothing read");
}

/// Asserts that an entry whose pack is opened while a removal reads its snapshot (out of the map
/// of entries) is passed over: the open took it out of the count, and its entry stays open and
/// whole; and that a removal during whose read the holds stop being known removes nothing more.
#[test]
fn a_removal_passes_over_what_changed_while_it_read_a_snapshot() {
    let dir = scratch("inproc-kept-meanwhile");
    let s = Arc::new(store(&dir, Some(BOOT)));
    let (a, b) = (closed(&s, "a"), closed(&s, "b"));
    s.hold_packs(H1, keys(&["x"]), None);
    let weak = Arc::downgrade(&s);
    let once = Arc::new(AtomicBool::new(false));
    let first = once.clone();
    s.hooks().watch(move |step| {
        if matches!(step, Step::ReadsPack(_)) && !first.swap(true, Ordering::SeqCst) {
            let s = weak.upgrade().unwrap();
            s.open(&spec("a", 2 * MIB)).unwrap();
        }
    });
    assert_eq!(s.remove_closed(on_disk(&b)).entries, 1);
    assert!(whole(&a) && gone(&b), "a, opened meanwhile, is passed over");
    assert!(s.get(&spec("a", 2 * MIB).pack).is_some());
    let dir2 = scratch("inproc-kept-meanwhile-unknown");
    let s2 = store(&dir2, Some(BOOT));
    let c = closed(&s2, "c");
    s2.hold_packs(H1, keys(&["x"]), None);
    let s2 = Arc::new(s2);
    let weak = Arc::downgrade(&s2);
    s2.hooks().watch(move |step| {
        if matches!(step, Step::ReadsPack(_)) {
            weak.upgrade().unwrap().await_holds();
        }
    });
    assert_eq!(s2.remove_closed(u64::MAX), ClosedEntries::default());
    assert!(
        whole(&c),
        "the holds were not known when it would have been removed"
    );
}

/// Asserts that the debug form of a store shows its holds of packs not open and whether they are
/// known.
#[test]
fn the_debug_form_of_a_store_shows_its_holds_of_packs_not_open() {
    let dir = scratch("inproc-kept-debug");
    let s = store(&dir, Some(BOOT));
    assert!(format!("{s:?}").contains("unknown: false"));
    s.hold_packs(H1, keys(&["a"]), Some(5));
    s.await_holds();
    let shown = format!("{s:?}");
    assert!(shown.contains("unknown: true"), "{shown}");
    assert!(shown.contains("until: Some(5)"), "{shown}");
}
