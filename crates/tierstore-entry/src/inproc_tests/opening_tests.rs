//! The opens of the in-process store make their entries' files out of the map of entries: while an
//! open is in its file work (held there by the store's test hooks), the map is free, the opens of
//! other packs make their files at once, a second open of the same pack waits for the first and
//! gets its entry, and a removal, a removal of closed entries, a count of the entries left, a hold,
//! a holder's drop and a let-go each go on without it and leave the pack's entry whole; an open
//! over the budget and a store's close wait for it.
//!
//! Every wait is an explicit step of the hooks or the end of a call on another thread: no test
//! reads a clock or races an open.
//!
//! Catches: an open that makes its entry's files under the map of entries, so every other open of
//! the node, and every attach, hold and drop, waits for its syncs; two opens of one pack that
//! both make its entry, or a second that fails on the first's locked data file; an open whose files
//! a removal of closed entries unlinks, or whose closed record a count forgets, while it makes
//! them; a hold taken or ended while the pack opens that the entry gets wrong.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_fetch_api::ids::{HolderId, PackId};
use tierstore_fetch_api::page::CounterRegion;
use tierstore_journal::FileKind;
use tierstore_limits::Manager;
use tierstore_limits::Resource::Descriptors;
use tierstore_testkit::dir::TestDir;

use super::charge_tests::charged;
use super::{BOOT, MIB, cell_bytes, open, pack, publish, scratch, spec, state, store};
use crate::inproc::fold_hooks::{Gate, Step};
use crate::inproc::{ClosedEntries, FDS_PER_ENTRY, InProcStore, cost};

/// A store whose opens of the packs a test names are held in their file work until the test opens
/// [`Held::gate`], and whose opens' steps come on [`Held::seen`].
struct Held {
    /// The store's directory, removed when the test ends.
    _dir: TestDir,
    store: Arc<InProcStore>,
    gate: Arc<Gate>,
    seen: mpsc::Receiver<Step>,
}

impl Held {
    /// The store of a new scratch directory `name`, the opens of `names` held.
    fn new(name: &str, names: &[&str]) -> Self {
        let dir = scratch(name);
        let store = Arc::new(store(&dir, Some(BOOT)));
        Self::of(dir, store, names)
    }

    /// `store`, of `dir`, its opens of `names` held from now on.
    fn of(dir: TestDir, store: Arc<InProcStore>, names: &[&str]) -> Self {
        let (tell, seen) = mpsc::channel();
        store.hooks().watch_opens(move |step| {
            let _ = tell.send(step);
        });
        let gate = Arc::new(Gate::default());
        store
            .hooks()
            .hold_opens(names.iter().map(|name| pack(name)), Arc::clone(&gate));
        Self {
            _dir: dir,
            store,
            gate,
            seen,
        }
    }

    /// Starts an open of `name` of `size` bytes on another thread.
    fn open(
        &self,
        name: &str,
        size: u64,
    ) -> thread::JoinHandle<Result<Arc<dyn Entry>, EntryError>> {
        let (s, spec) = (Arc::clone(&self.store), spec(name, size));
        thread::spawn(move || s.open(&spec))
    }

    /// The next step of an open.
    fn next(&self) -> Step {
        self.seen.recv().unwrap()
    }

    /// Asserts that the next step is the start of the file work of an open of `name`, and that
    /// the map of entries is free while it is held there.
    fn in_file_work(&self, name: &str) {
        assert_eq!(self.next(), Step::Opens(pack(name)));
        assert!(
            self.store.map_is_free(),
            "the open of {name} makes its files out of the map of entries"
        );
    }

    /// The steps seen so far and not taken.
    fn rest(&self) -> Vec<Step> {
        self.seen.try_iter().collect()
    }
}

/// Whether `a` and `b` are the same entry.
fn same(a: &Arc<dyn Entry>, b: &Arc<dyn Entry>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// Asserts that while the open of one pack is held in its file work, the map of entries is free
/// and the opens of three other packs all start their file work too, held at the same time: so
/// they run at once, not one after another. Meanwhile the store answers a get, its list of packs
/// and its count of open entries, which counts the four opens in flight. Once the gate opens,
/// each open gets its entry and the four are in the map. Before, the first open held the map
/// across its file work, and every other open waited for it.
#[test]
fn the_opens_of_different_packs_make_their_files_at_once_out_of_the_map() {
    let names = ["p0", "p1", "p2", "p3"];
    let h = Held::new("inproc-opening-parallel", &names);
    let first = h.open("p0", MIB);
    h.in_file_work("p0");
    let others: Vec<_> = names[1..].iter().map(|name| h.open(name, MIB)).collect();
    let started: BTreeSet<PackId> = (1..names.len())
        .map(|_| match h.next() {
            Step::Opens(p) => p,
            other => panic!("another open starts its file work, not {other:?}"),
        })
        .collect();
    assert_eq!(
        started,
        names[1..]
            .iter()
            .map(|name| pack(name))
            .collect::<BTreeSet<_>>(),
        "every other open is in its file work while the first is in its own"
    );
    assert!(h.store.map_is_free());
    assert!(h.store.get(&pack("p0")).is_none(), "not open until made");
    assert!(h.store.packs().is_empty());
    assert_eq!(
        h.store.open_counts().open,
        names.len(),
        "the opens in flight count"
    );
    h.gate.open();
    first.join().unwrap().unwrap();
    for other in others {
        other.join().unwrap().unwrap();
    }
    let packs: Vec<PackId> = names.iter().map(|name| pack(name)).collect();
    assert_eq!(h.store.packs(), packs);
    assert_eq!(h.store.open_counts().open, names.len());
    assert!(h.rest().is_empty(), "each pack's files made once");
}

/// Asserts that a second open of a pack whose first open is in its file work waits for it (seen
/// as a step), makes no files of its own, and gets the entry the first made; that an open of the
/// pack at another size, once the first is done, is refused with the first's size; and that the
/// files were made once. Without the wait the second open made the entry again and failed on the
/// first's locked data file.
#[test]
fn a_second_open_of_a_pack_waits_for_the_first_and_gets_its_entry() {
    let h = Held::new("inproc-opening-same", &["a"]);
    let first = h.open("a", MIB);
    h.in_file_work("a");
    let second = h.open("a", MIB);
    assert_eq!(h.next(), Step::AwaitsOpen(pack("a")));
    let other_size = h.open("a", 2 * MIB);
    h.gate.open();
    let first = first.join().unwrap().unwrap();
    let second = second.join().unwrap().unwrap();
    assert!(same(&first, &second), "the entry the first open made");
    match other_size.join().unwrap() {
        Err(EntryError::SizeMismatch { size, existing, .. }) => {
            assert_eq!((size, existing), (2 * MIB, MIB))
        }
        other => panic!("the open at another size is refused, not {:?}", other.err()),
    }
    let opens = h
        .rest()
        .into_iter()
        .filter(|step| matches!(step, Step::Opens(_)))
        .count();
    assert_eq!(opens, 0, "no open but the first made the files");
    assert_eq!(h.store.packs(), vec![pack("a")]);
}

/// Asserts that when the open a second open waits for fails (its data file is locked by another
/// store of the directory), the second wakes and opens the pack itself (its own file work seen,
/// once the other store let go of the file), the mark of the failed open gone: the first gets the
/// lock's error and the second the entry.
#[test]
fn an_open_that_waited_for_a_failed_open_opens_the_pack_itself() {
    let dir = scratch("inproc-opening-failed-open");
    let s = Arc::new(store(&dir, Some(BOOT)));
    let other = store(&dir, Some(BOOT));
    let held_by_other = other.open(&spec("a", MIB)).unwrap();
    // The other store lets go of the pack when the second file work of it starts.
    let release = Mutex::new(Some((other, held_by_other)));
    let (tell, seen) = mpsc::channel();
    let starts = Mutex::new(0u32);
    let gate = Arc::new(Gate::default());
    s.hooks().watch_opens(move |step| {
        if step == Step::Opens(pack("a")) {
            let mut n = starts.lock().unwrap();
            *n += 1;
            if *n == 2 {
                drop(release.lock().unwrap().take());
            }
        }
        let _ = tell.send(step);
    });
    s.hooks().hold_opens([pack("a")], Arc::clone(&gate));
    let first = {
        let s = Arc::clone(&s);
        thread::spawn(move || s.open(&spec("a", MIB)))
    };
    assert_eq!(seen.recv().unwrap(), Step::Opens(pack("a")));
    assert!(s.map_is_free());
    let second = {
        let s = Arc::clone(&s);
        thread::spawn(move || s.open(&spec("a", MIB)))
    };
    assert_eq!(seen.recv().unwrap(), Step::AwaitsOpen(pack("a")));
    gate.open();
    match first.join().unwrap() {
        Err(EntryError::HeldByOtherProcess { pack: p }) => assert_eq!(p, pack("a")),
        other => panic!(
            "the first open fails on the other store's lock, not {:?}",
            other.err()
        ),
    }
    second.join().unwrap().unwrap();
    assert!(
        seen.try_iter().any(|step| step == Step::Opens(pack("a"))),
        "the second open made the files itself"
    );
    assert_eq!(s.packs(), vec![pack("a")]);
    assert_eq!(s.open_counts().open, 1, "the failed open's mark is gone");
}

/// Opens pack `name` of 2 MiB in `s`, publishes its first cell and commits it, and lets it go
/// (nothing else is open and unused): its entry is closed and counted, its cell in its snapshot.
fn closed_one(s: &InProcStore, name: &str) {
    let e = open(s, name, 2 * MIB);
    publish(&e, 0, 7);
    e.commit_batch().unwrap();
    drop(e);
    assert_eq!(s.let_go_unused().unwrap(), 1, "{name} let go");
}

/// Asserts that while the open of a closed pack is held in its file work: a removal of the pack
/// answers `false` at once (it is not open); a removal of closed entries removes another closed
/// entry and keeps the pack's files; a let-go and a drop of the unused entries find nothing; an
/// attach and a get find no entry; a hold of groups of the pack at another size than the open's is
/// refused (before any hold by name could), and one at its size is kept by name; a holder that held
/// the pack by name and is dropped meanwhile holds nothing of the entry. Once the open is done: the
/// entry has its committed cell (its files were kept), the hold of the holder still there and not
/// the dropped one's, its closed record is forgotten (so the closed bytes are none) and one entry
/// is open. Before, each of these calls waited for the open's file work.
#[test]
fn calls_while_a_pack_opens_go_on_and_leave_its_entry_whole() {
    let dir = scratch("inproc-opening-races");
    let s = Arc::new(store(&dir, Some(BOOT)));
    closed_one(&s, "a");
    closed_one(&s, "b");
    let h = Held::of(dir, s, &["a"]);
    let s = &h.store;
    let opening = h.open("a", 2 * MIB);
    h.in_file_work("a");

    assert!(!s.remove(&pack("a")).unwrap(), "not open: nothing removed");
    assert_eq!(
        s.remove_closed(u64::MAX).entries,
        1,
        "b removed, the pack being opened kept"
    );
    assert_eq!(s.let_go_unused().unwrap(), 0);
    assert_eq!(s.drop_unused(), 0);
    assert!(s.get(&pack("a")).is_none());
    let region = CounterRegion {
        offset: 0,
        groups: 1,
    };
    assert!(matches!(
        s.attach(&pack("a"), HolderId(1), region),
        Err(EntryError::UnknownPack { .. })
    ));
    // Refused by the open's size alone: no hold of the pack by name exists yet.
    match s.hold_groups(HolderId(2), &spec("a", MIB), &[0]) {
        Err(EntryError::SizeMismatch { size, existing, .. }) => {
            assert_eq!((size, existing), (MIB, 2 * MIB));
        }
        other => panic!("a hold at another size than the open's is refused, not {other:?}"),
    }
    assert_eq!(
        s.hold_groups(HolderId(1), &spec("a", 2 * MIB), &[0])
            .unwrap(),
        1
    );
    assert_eq!(
        s.hold_groups(HolderId(3), &spec("a", 2 * MIB), &[0])
            .unwrap(),
        0
    );
    assert_eq!(s.drop_holder(HolderId(3)), 1, "its hold by name ended");
    assert!(s.map_is_free());

    h.gate.open();
    opening.join().unwrap().unwrap();
    let a = s.entry(&pack("a")).unwrap();
    assert_eq!(state(&a, 0), CellState::Present, "its files were kept");
    assert_eq!(a.read_cell(0).unwrap(), cell_bytes(&a, 0, 7));
    assert!(
        a.holds_groups(HolderId(1)),
        "the hold taken while it opened"
    );
    assert!(
        !a.holds_groups(HolderId(3)),
        "the holder dropped while it opened"
    );
    assert_eq!(s.closed_bytes(), 0, "its closed record forgotten once");
    assert_eq!(s.open_counts().open, 1);
    assert!(a.path(FileKind::Data).exists());
}

/// Asserts that a count of the entries left, while one of them is being opened, neither counts it
/// again nor forgets its record (the open forgets it once it has made the entry): the closed bytes
/// keep it until the open is done, and are none after. A count that forgot it would leave the
/// bytes of its files uncounted if the open then failed.
#[test]
fn a_count_of_the_entries_left_keeps_the_record_of_one_being_opened() {
    let dir = scratch("inproc-opening-left");
    let earlier = store(&dir, Some(BOOT));
    closed_one(&earlier, "a");
    drop(earlier);
    let s = Arc::new(store(&dir, Some(BOOT)));
    let counted = s.count_left();
    assert_eq!(counted.entries, 1);
    let h = Held::of(dir, s, &["a"]);
    let opening = h.open("a", 2 * MIB);
    h.in_file_work("a");
    assert_eq!(
        h.store.count_left(),
        ClosedEntries::default(),
        "nothing new"
    );
    assert_eq!(h.store.closed_bytes(), counted.bytes, "its record kept");
    h.gate.open();
    opening.join().unwrap().unwrap();
    assert_eq!(h.store.closed_bytes(), 0);
    assert_eq!(
        state(&h.store.entry(&pack("a")).unwrap(), 0),
        CellState::Present
    );
}

/// The store of a new scratch directory `name` whose manager's budget of descriptors holds one
/// entry, and another store of the same directory, which has pack `a` open (its data file
/// locked), so an open of `a` in the first fails.
fn one_entry_and_a_held_elsewhere(name: &str) -> (TestDir, Arc<InProcStore>, InProcStore) {
    let dir = scratch(name);
    let m = Manager::builder()
        .budget(Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let s = Arc::new(charged(&dir, &m));
    let other = store(&dir, Some(BOOT));
    other.open(&spec("a", MIB)).unwrap();
    (dir, s, other)
}

/// Asserts that an open whose entry's charge does not fit the budget, held by an open in flight
/// (in its file work), and finding no entry to let go of, waits for that open (seen as a step)
/// rather than being refused; once that open fails (another store has its data file locked) and
/// gives its charge back, the waiting open gets its entry. Catches a refusal at the budget while
/// an open in flight holds the charge it gives back on failure.
#[test]
fn an_open_over_the_budget_waits_for_an_open_in_flight_that_gives_its_charge_back() {
    let (dir, s, other) = one_entry_and_a_held_elsewhere("inproc-opening-budget");
    let h = Held::of(dir, s, &["a"]);
    let first = h.open("a", MIB);
    h.in_file_work("a");
    let second = h.open("b", MIB);
    assert_eq!(h.next(), Step::AwaitsOpen(pack("b")));
    assert!(h.store.get(&pack("b")).is_none(), "not refused, not opened");
    h.gate.open();
    match first.join().unwrap() {
        Err(EntryError::HeldByOtherProcess { pack: p }) => assert_eq!(p, pack("a")),
        other => panic!("the first open fails, not {:?}", other.err()),
    }
    second.join().unwrap().unwrap();
    assert_eq!(h.store.packs(), vec![pack("b")]);
    assert_eq!(h.store.open_counts().refused, 0);
    drop(other);
}

/// Asserts that a store's close, while an open is in its file work, waits for it (seen as a
/// step) and then closes the entry it made too: the close folds that entry's journal. Catches a
/// close that leaves an entry made by an open in flight unfolded.
#[test]
fn a_close_waits_for_an_open_in_flight_and_closes_its_entry() {
    let h = Held::new("inproc-opening-close", &["a"]);
    let opening = h.open("a", MIB);
    h.in_file_work("a");
    let closing = {
        let s = Arc::clone(&h.store);
        thread::spawn(move || {
            let before = cost::costs();
            s.close().map(|()| cost::costs().since(before).folds)
        })
    };
    assert_eq!(h.next(), Step::CloseAwaitsOpens);
    h.gate.open();
    opening.join().unwrap().unwrap();
    assert_eq!(
        closing.join().unwrap().unwrap(),
        1,
        "the entry made is folded"
    );
}

/// Asserts that when the file work of an open panics while an open of another pack waits for it
/// (seen as a step) because the budget holds one entry and the panicking open holds it, the
/// waiting open is admitted and gets its entry: the panicking open gives its reservation back
/// before its mark ends and wakes the opens that wait. The panicking thread is held at the step of
/// the failed open's end, after the waiting opens are woken, until the waiting open has returned:
/// so whatever the panicking thread still drops after that step is still held while the waiting
/// open looks at the budget. Catches a mark that
/// wakes the waiting opens while the reservation of the open that panicked still holds the budget,
/// so the waiting open is refused although the charge is about to be freed.
#[test]
fn an_open_that_waits_for_an_open_whose_file_work_panics_is_admitted() {
    let dir = scratch("inproc-opening-panic");
    let m = Manager::builder()
        .budget(Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let s = Arc::new(charged(&dir, &m));
    let (tell, seen) = mpsc::channel();
    let (returned, waited) = mpsc::channel::<()>();
    let waited = Mutex::new(waited);
    s.hooks().watch_opens(move |step| {
        let ended = step == Step::FailedOpenEnds(pack("a"));
        let _ = tell.send(step);
        if ended {
            // An error is a dropped sender: the waiting open's thread is gone.
            let _ = waited.lock().unwrap().recv();
        }
    });
    let gate = Arc::new(Gate::default());
    s.hooks().hold_opens([pack("a")], Arc::clone(&gate));
    s.hooks().panic_opens([pack("a")]);
    let panicking = {
        let s = Arc::clone(&s);
        thread::spawn(move || s.open(&spec("a", MIB)))
    };
    assert_eq!(seen.recv().unwrap(), Step::Opens(pack("a")));
    let waiting = {
        let s = Arc::clone(&s);
        thread::spawn(move || {
            let opened = s.open(&spec("b", MIB));
            returned.send(()).unwrap();
            opened
        })
    };
    assert_eq!(seen.recv().unwrap(), Step::AwaitsOpen(pack("b")));
    gate.open();
    assert!(
        panicking.join().is_err(),
        "the file work of the open of a panics"
    );
    match waiting.join().unwrap() {
        Ok(entry) => assert_eq!(entry.pack(), &pack("b")),
        Err(error) => panic!("the waiting open is admitted, not refused: {error:?}"),
    }
    // The woken open may tell its step before the panicking one tells its own: the two are on
    // different threads, so only which steps came is asserted, not their order. A spurious wake
    // of the waiting open before the panic is one more wait, not a step counted here.
    let mut rest: Vec<String> = seen
        .try_iter()
        .filter(|step| *step != Step::AwaitsOpen(pack("b")))
        .map(|step| format!("{step:?}"))
        .collect();
    rest.sort();
    let mut expected = vec![
        format!("{:?}", Step::FailedOpenEnds(pack("a"))),
        format!("{:?}", Step::Opens(pack("b"))),
    ];
    expected.sort();
    assert_eq!(
        rest, expected,
        "the panicking open's mark ended and the waiting open made its files, once each"
    );
    assert_eq!(s.packs(), vec![pack("b")]);
    assert_eq!(s.open_counts().refused, 0);
    assert_eq!(s.open_counts().open, 1, "the panicking open's mark is gone");
}
