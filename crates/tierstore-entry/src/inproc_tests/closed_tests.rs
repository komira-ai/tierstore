//! The closed entries of the in-process store: an entry a let-go or a drop closes keeps its files
//! on the volume, so the store counts it ([`InProcStore::closed_bytes`]) until its pack is opened
//! again or the entry is removed ([`InProcStore::remove_closed`], oldest first); the entries an
//! earlier process left are counted once ([`InProcStore::count_left`]), before those this store
//! closed. An entry another process has open is never removed, and stays counted.
//!
//! Catches: an entry let go that no count sees, so its bytes fill the volume while the evictor
//! and the admission find nothing to free; an entry counted twice, or still counted once open
//! again; a
//! removal that takes the newest first, removes an entry another process opened, or stops at an
//! entry it cannot remove; a removal or a let-go of an entry a holder holds groups of.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use rustix::fs::FlockOperation;

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry as _, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_journal::FileKind;

use super::{BOOT, MIB, open, publish, scratch, spec, state, store};
use crate::inproc::{ClosedEntries, InProcStore, cost};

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

/// Opens pack `name` of 2 MiB in `s`, publishes its first cell and commits it, and lets it go
/// (nothing else is open and unused): the path of its data file. The let-go's fold records the
/// committed cell in the snapshot, so a later open of the pack has it.
fn closed_one(s: &InProcStore, name: &str) -> PathBuf {
    let e = open(s, name, 2 * MIB);
    publish(&e, 0, 7);
    e.commit_batch().unwrap();
    let data = e.path(FileKind::Data);
    drop(e);
    assert_eq!(s.let_go_unused().unwrap(), 1, "{name} let go");
    data
}

/// Asserts that an entry a let-go closes is counted by the bytes its files take, in the store's
/// count and in the one the evictor and the admission read through [`EntryStore`]; that an open
/// of its pack takes it out of the count (it is an open entry again, counted by its cells, which
/// it kept); and that a second let-go counts it once.
#[test]
fn a_let_go_counts_the_entry_closed_and_its_open_takes_it_back() {
    let dir = scratch("inproc-closed-let-go");
    let s = store(&dir, Some(BOOT));
    assert_eq!(s.closed_bytes(), 0);
    let data = closed_one(&s, "a");
    let bytes = on_disk(&data);
    assert!(bytes >= MIB, "the published cell takes its blocks: {bytes}");
    assert_eq!(s.closed_bytes(), bytes);
    assert_eq!(EntryStore::closed_bytes(&s), bytes);
    assert!(s.entries().is_empty(), "a closed entry is not an open one");
    let again = open(&s, "a", 2 * MIB);
    assert_eq!(
        s.closed_bytes(),
        0,
        "open again, it is counted by its cells"
    );
    assert_eq!(state(&again, 0), CellState::Present);
    drop(again);
    assert_eq!(s.let_go_unused().unwrap(), 1);
    assert_eq!(s.closed_bytes(), on_disk(&data), "counted once");
}

/// Asserts that the drop of the unused entries (the hand-over's, which folds no journal) counts
/// each entry it drops closed, and leaves an entry in use open and uncounted.
#[test]
fn a_drop_of_the_unused_entries_counts_them_closed() {
    let dir = scratch("inproc-closed-drop");
    let s = store(&dir, Some(BOOT));
    let kept = open(&s, "kept", MIB);
    let e = open(&s, "dropped", 2 * MIB);
    publish(&e, 0, 3);
    let data = e.path(FileKind::Data);
    drop(e);
    assert_eq!(s.drop_unused(), 1);
    assert_eq!(s.closed_bytes(), on_disk(&data));
    assert_eq!(s.packs(), vec![kept.pack().clone()]);
}

/// What a look at the files of the entry whose data file is `data` found when it was made: whether
/// no descriptor held the data file's lock, and what a count of the entries left made then counted.
type AtLook = (bool, ClosedEntries);

/// Publishes a cell of pack `name` and drops the entry, then has `close` (a drop or a let-go of the
/// unused entries) close it, looking, as the store looks at its files, at whether the data file is
/// locked and at what a count of the entries left counts: the data file, and what was seen.
fn close_and_look(
    s: &Arc<InProcStore>,
    name: &str,
    close: impl FnOnce(&InProcStore) -> usize,
) -> (PathBuf, Vec<AtLook>) {
    let e = open(s, name, 2 * MIB);
    publish(&e, 0, 3);
    let data = e.path(FileKind::Data);
    drop(e);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (weak, saw, of) = (Arc::downgrade(s), Arc::clone(&seen), data.clone());
    cost::at_look(move |stem| {
        assert_eq!(
            stem,
            of.with_extension(""),
            "the entry's files are looked at"
        );
        let unlocked = {
            let file = std::fs::File::open(&of).unwrap();
            rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive).is_ok()
        };
        let left = weak.upgrade().unwrap().count_left();
        saw.lock().unwrap().push((unlocked, left));
    });
    assert_eq!(close(s), 1, "{name} closed");
    let seen = seen.lock().unwrap().clone();
    (data, seen)
}

/// Asserts that a drop and a let-go of the unused entries look at an entry's files once no
/// descriptor of the entry is open (another open file takes its data file's lock then): a volume
/// may count the blocks of data written and not flushed only once the file's last descriptor is
/// closed (APFS does: a look before counted fewer bytes there than a cell published and not
/// committed takes), so the count is of the files as they stay; and that a count of the entries left
/// made then, the entry dropped and not counted closed yet, takes it for the store's own and counts
/// nothing, so the entry is counted once, closed, by the bytes its files take.
#[test]
fn a_closed_entry_is_counted_once_its_descriptors_are_closed_and_never_as_left() {
    let dir = scratch("inproc-closed-after-close");
    let s = Arc::new(store(&dir, Some(BOOT)));
    let (dropped, seen) = close_and_look(&s, "dropped", InProcStore::drop_unused);
    assert_eq!(seen, vec![(true, ClosedEntries::default())], "dropped");
    assert_eq!(s.closed_bytes(), on_disk(&dropped));
    let (let_go, seen) = close_and_look(&s, "let-go", |s| s.let_go_unused().unwrap());
    assert_eq!(seen, vec![(true, ClosedEntries::default())], "let go");
    assert_eq!(s.closed_bytes(), on_disk(&dropped) + on_disk(&let_go));
    assert_eq!(
        s.count_left(),
        ClosedEntries::default(),
        "counted once, closed"
    );
}

/// Asserts that a removal of closed entries takes the oldest first (the first closed), each with
/// its data file, journal and snapshot, until it has freed the bytes asked for: nothing for none,
/// one entry for one byte, the rest for more than one entry's bytes; that a removal with nothing
/// left removes nothing; and that the next open of a removed pack makes it anew, with no cell.
#[test]
fn closed_entries_are_removed_oldest_first_until_the_excess_is_freed() {
    let dir = scratch("inproc-closed-remove");
    let s = store(&dir, Some(BOOT));
    let a = closed_one(&s, "a");
    let b = closed_one(&s, "b");
    let c = closed_one(&s, "c");
    let (ba, bb, bc) = (on_disk(&a), on_disk(&b), on_disk(&c));
    assert_eq!(s.closed_bytes(), ba + bb + bc);
    assert_eq!(s.remove_closed(0), ClosedEntries::default());
    assert_eq!(
        s.remove_closed(1),
        ClosedEntries {
            entries: 1,
            bytes: ba
        }
    );
    assert!(gone(&a), "the oldest entry's files are removed");
    assert!(b.exists() && c.exists());
    assert_eq!(s.closed_bytes(), bb + bc);
    assert_eq!(
        s.remove_closed(bb + 1),
        ClosedEntries {
            entries: 2,
            bytes: bb + bc
        }
    );
    assert!(gone(&b) && gone(&c));
    assert_eq!(s.closed_bytes(), 0);
    assert_eq!(s.remove_closed(u64::MAX), ClosedEntries::default());
    let fresh = open(&s, "a", 2 * MIB);
    assert_eq!(state(&fresh, 0), CellState::Absent);
}

/// Asserts that a closed entry another process has open (its data file locked) is passed over and
/// kept, and stays counted, since its files take the volume still; the removal goes on to the
/// next; once the other process lets go of it, the next removal takes it.
#[test]
fn a_closed_entry_another_process_has_open_is_kept_and_counted() {
    let dir = scratch("inproc-closed-other");
    let s = store(&dir, Some(BOOT));
    let a = closed_one(&s, "a");
    let b = closed_one(&s, "b");
    let (ba, bb) = (on_disk(&a), on_disk(&b));
    let other = store(&dir, Some(BOOT));
    let held = other.open(&spec("a", 2 * MIB)).unwrap();
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries {
            entries: 1,
            bytes: bb
        }
    );
    assert!(a.exists(), "the other process's entry is kept");
    assert!(gone(&b));
    assert_eq!(s.closed_bytes(), ba);
    drop(held);
    drop(other);
    assert_eq!(
        s.remove_closed(1),
        ClosedEntries {
            entries: 1,
            bytes: ba
        }
    );
    assert!(gone(&a));
}

/// Asserts that a closed entry whose files cannot all be removed (a directory stands where its
/// journal is) or whose data file cannot be opened (a link to itself stands there) is kept and
/// counted, and the removal goes on to the next, the data file of the one in the way kept (it is
/// unlinked last, after the journal state); and that an entry whose data file is already gone
/// leaves the count, its other files removed. Neither failure depends on the account's rights.
#[test]
fn a_closed_entry_that_cannot_be_removed_is_kept_and_one_already_gone_leaves_the_count() {
    let dir = scratch("inproc-closed-stuck");
    let s = store(&dir, Some(BOOT));
    let fixed = closed_one(&s, "fixed");
    let sealed = closed_one(&s, "sealed");
    let vanished = closed_one(&s, "vanished");
    let last = closed_one(&s, "last");
    let (bf, bs, bv, bl) = (
        on_disk(&fixed),
        on_disk(&sealed),
        on_disk(&vanished),
        on_disk(&last),
    );
    let journal = file_of(&fixed, FileKind::Journal);
    std::fs::remove_file(&journal).unwrap();
    std::fs::create_dir(&journal).unwrap();
    std::fs::write(journal.join("in-the-way"), b"x").unwrap();
    std::fs::remove_file(&sealed).unwrap();
    std::os::unix::fs::symlink(&sealed, &sealed).unwrap();
    std::fs::remove_file(&vanished).unwrap();
    let removed = s.remove_closed(bf + bs + bv + 1);
    assert_eq!(
        removed,
        ClosedEntries {
            entries: 2,
            bytes: bv + bl
        }
    );
    assert!(gone(&vanished) && gone(&last));
    assert!(journal.is_dir(), "the entry in the way is kept");
    assert!(
        fixed.exists() && !file_of(&fixed, FileKind::Snapshot).exists(),
        "its data file is unlinked last, so it is kept, and its snapshot is not"
    );
    assert!(
        sealed.symlink_metadata().is_ok(),
        "the entry not opened is kept"
    );
    assert_eq!(s.closed_bytes(), bf + bs);
    std::fs::remove_dir_all(&journal).unwrap();
    std::fs::remove_file(&sealed).unwrap();
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries {
            entries: 2,
            bytes: bf + bs
        }
    );
    assert!(gone(&fixed) && gone(&sealed));
}

/// Asserts that the entries an earlier process left (no process has them open) are counted once,
/// by the bytes of their files, and removed before the entries this store closed, oldest written
/// first; that an entry open in this store or in another process, a file that names no entry and
/// a directory that cannot be read (a link to itself) are not counted; and that a counted entry
/// opened again leaves the count.
#[test]
fn the_entries_an_earlier_process_left_are_counted_once_and_removed_first() {
    let dir = scratch("inproc-closed-left");
    let (newer, older) = {
        let earlier = store(&dir, Some(BOOT));
        (closed_one(&earlier, "newer"), closed_one(&earlier, "older"))
    };
    for (data, seconds) in [(&newer, 20), (&older, 10)] {
        let file = std::fs::File::options().write(true).open(data).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    let s = store(&dir, Some(BOOT));
    let own = closed_one(&s, "own");
    let in_use = open(&s, "in-use", MIB);
    let other = store(&dir, Some(BOOT));
    let _held = other.open(&spec("held", MIB)).unwrap();
    let packs = dir.path().join("packs-v2");
    let stray = packs.join("aa/bb/not-an-entry.pack");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    std::fs::write(&stray, b"stray").unwrap();
    let unreadable = packs.join("zz");
    std::os::unix::fs::symlink(&unreadable, &unreadable).unwrap();
    let counted = s.count_left();
    let (bn, bo, bw) = (on_disk(&newer), on_disk(&older), on_disk(&own));
    assert_eq!(
        counted,
        ClosedEntries {
            entries: 2,
            bytes: bn + bo
        }
    );
    assert_eq!(s.closed_bytes(), bn + bo + bw);
    assert_eq!(s.count_left(), ClosedEntries::default(), "nothing twice");
    assert_eq!(s.closed_bytes(), bn + bo + bw);
    assert_eq!(
        s.remove_closed(1),
        ClosedEntries {
            entries: 1,
            bytes: bo
        },
        "the oldest written of those left first"
    );
    assert!(gone(&older) && newer.exists() && own.exists());
    open(&s, "newer", 2 * MIB);
    assert_eq!(s.closed_bytes(), bw, "open again, it leaves the count");
    assert!(stray.exists());
    assert!(in_use.path(FileKind::Data).exists());
}

/// Removes every file of the entry whose data file is `data`, as another process's evictor does.
fn remove_entry(data: &Path) {
    for kind in FileKind::ALL {
        let _ = std::fs::remove_file(file_of(data, kind));
    }
}

/// Asserts that a count again of the entries an earlier process left looks again at those it
/// counted before: an entry another process opened since (its data file locked: the instance an
/// update takes over from serves it again) leaves the count, so does one removed since (that
/// instance's evictor removed it), and one whose files changed since is counted by the bytes they
/// take now; an entry neither touched is counted as before, and none of these is a new count.
/// Catches a count, made while the instance taken over from still runs, that keeps the bytes of
/// entries it can no longer free, or keeps what their files took before they changed, until the
/// process ends.
///
/// The change is the entry opened again at a shorter length (an open at a length other than its
/// data file's drops the journal state beside the file and sets the file to that length, and a
/// file holds no block past its end), not a second cell written into it: how many blocks a
/// written cell adds is the filesystem's choice (on macOS an entry with two cells written was seen
/// to take no more blocks than one with one), while a cut to a shorter length frees blocks on
/// every filesystem.
#[test]
fn a_count_again_looks_again_at_the_entries_left_it_counted() {
    let dir = scratch("inproc-closed-recount");
    let earlier = store(&dir, Some(BOOT));
    let [reopened, removed, remade, kept] =
        ["reopened", "removed", "remade", "kept"].map(|name| closed_one(&earlier, name));
    let s = store(&dir, Some(BOOT));
    let first = s.count_left();
    let before: u64 = [&reopened, &removed, &remade, &kept]
        .iter()
        .map(|data| on_disk(data))
        .sum();
    assert_eq!(
        first,
        ClosedEntries {
            entries: 4,
            bytes: before
        }
    );
    assert_eq!(s.closed_bytes(), before);

    let in_use = open(&earlier, "reopened", 2 * MIB);
    remove_entry(&removed);
    let remade_before = on_disk(&remade);
    let e = open(&earlier, "remade", MIB / 16);
    publish(&e, 0, 9);
    e.commit_batch().unwrap();
    drop(e);
    assert_eq!(
        earlier.let_go_unused().unwrap(),
        1,
        "the remade entry let go"
    );
    let remade_now = on_disk(&remade);
    assert!(
        remade_now < remade_before,
        "the shorter file takes fewer blocks: {remade_now} after {remade_before}"
    );

    assert_eq!(s.count_left(), ClosedEntries::default(), "nothing new");
    // Measured before the removal below, which takes the files away.
    let counted = remade_now + on_disk(&kept);
    assert_eq!(s.closed_bytes(), counted);
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries {
            entries: 2,
            bytes: counted
        },
        "the two counted are the two it can remove"
    );
    assert!(reopened.exists(), "the entry open in the other store stays");
    drop(in_use);
}

/// Asserts that a closed entry whose pack a holder holds by name ([`EntryStore::hold_groups`] of a
/// pack that is not open) is passed over by a removal of closed entries, kept and still counted,
/// while the removal goes on to the next; that the hold opens nothing; and that once the holder
/// ends, the next removal takes it. `remove_closed` is what each of its callers runs (the pass of
/// the evictor, the take of the evictor lock and the room of the entries no process has open), so
/// none of them removes a held entry. Catches a removal that deletes the files of a pack a running
/// job will read because no process has it open (after a restart or a hand-over).
#[test]
fn a_closed_entry_held_by_name_is_kept_until_its_holder_ends() {
    let dir = scratch("inproc-closed-held");
    let s = store(&dir, Some(BOOT));
    let a = closed_one(&s, "a");
    let b = closed_one(&s, "b");
    let (ba, bb) = (on_disk(&a), on_disk(&b));
    assert_eq!(
        s.hold_groups(HolderId(1), &spec("a", 2 * MIB), &[0])
            .unwrap(),
        1
    );
    assert!(
        s.get(&spec("a", 2 * MIB).pack).is_none(),
        "the hold opens nothing"
    );
    assert_eq!(
        s.remove_closed(u64::MAX),
        ClosedEntries {
            entries: 1,
            bytes: bb
        }
    );
    assert!(a.exists(), "the held entry is kept");
    assert!(gone(&b));
    assert_eq!(s.closed_bytes(), ba, "and counted");
    assert_eq!(s.drop_holder(HolderId(1)), 1);
    assert_eq!(
        s.remove_closed(1),
        ClosedEntries {
            entries: 1,
            bytes: ba
        }
    );
    assert!(gone(&a));
}

/// Asserts that an entry whose groups a holder holds is in use: neither a let-go nor a drop of the
/// unused entries closes it, until its holder ends; and that a hold of the pack once it is closed
/// is kept by name and given back to its entry when the pack is opened again, with the cells the
/// entry kept. Catches a let-go that closes a held entry, whose hold would then be lost.
#[test]
fn an_entry_whose_groups_are_held_is_not_closed_and_its_hold_comes_back_with_it() {
    let dir = scratch("inproc-closed-hold-open");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "a", 2 * MIB);
    publish(&e, 0, 7);
    e.commit_batch().unwrap();
    drop(e);
    let a = spec("a", 2 * MIB);
    assert_eq!(s.hold_groups(HolderId(1), &a, &[0]).unwrap(), 1);
    assert_eq!(s.let_go_unused().unwrap(), 0, "a held entry is in use");
    assert_eq!(s.drop_unused(), 0, "nor is it dropped");
    assert_eq!(s.drop_holder(HolderId(1)), 1);
    assert_eq!(
        s.let_go_unused().unwrap(),
        1,
        "let go once its holder ended"
    );
    assert_eq!(s.hold_groups(HolderId(2), &a, &[0]).unwrap(), 1);
    let again = open(&s, "a", 2 * MIB);
    assert!(again.group_held(0), "the hold by name is the entry's");
    assert_eq!(again.holders(), 1);
    assert_eq!(
        state(&again, 0),
        CellState::Present,
        "with the cells it kept"
    );
    drop(again);
    assert_eq!(s.let_go_unused().unwrap(), 0, "still held");
    assert_eq!(s.drop_holder(HolderId(2)), 1);
    assert_eq!(s.let_go_unused().unwrap(), 1);
}
