//! The let-go's closes out of the map of entries: while a let-go folds an entry's journal, the
//! map is free, an open of any other pack does not wait, an open of the pack being closed waits
//! until its data file is unlocked and its journal folded and then finds its cells, an entry the
//! let-go chose but has not reached yet is taken back by its open (or skipped once removed), and
//! the store's close, a let-go of every unused entry and a drop of them wait for the closes in
//! flight.
//!
//! Each fold is held by the store's test hooks until the test lets it go on, and every wait is
//! seen as an explicit step of the hooks: no test reads a clock or races a fold.
//!
//! Catches: a let-go that folds under the map of entries, so every open of the read path waits
//! for it; an open of a pack still closing that fails on its locked data file or replays a
//! journal mid-fold; a let-go that closes an entry its open took back or one removed; a store's
//! close, a let-go or a drop of the unused entries that returns before the closes of another
//! let-go, leaving a data file locked for the process an update hands the node to.

use std::sync::{Arc, mpsc};
use std::thread;

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_journal::FileKind;
use tierstore_testkit::dir::TestDir;

use super::{BOOT, MIB, cell_bytes, open, pack, publish, scratch, spec, state, store};
use crate::inproc::InProcStore;
use crate::inproc::fold_hooks::Step;

/// What a test sees: a step of the hooks, or the end of a call it ran on another thread.
#[derive(Debug)]
enum Seen {
    Hook(Step),
    Opened(Result<(), EntryError>),
    Closed(Result<(), EntryError>),
    LetGo(Result<usize, EntryError>),
    Dropped(usize),
}

/// A store whose every fold is held until a `()` on `go` (none once `go` is dropped), and
/// whose hooks' steps come on `seen`.
struct Watched {
    dir: TestDir,
    store: Arc<InProcStore>,
    tell: mpsc::Sender<Seen>,
    seen: mpsc::Receiver<Seen>,
    go: mpsc::Sender<()>,
}

impl Watched {
    fn new(name: &str) -> Self {
        let dir = scratch(name);
        let store = Arc::new(store(&dir, Some(BOOT)));
        let (tell, seen) = mpsc::channel();
        let (go, held) = mpsc::channel();
        let hook = tell.clone();
        store.hooks().watch(move |step| {
            let _ = hook.send(Seen::Hook(step));
        });
        store.hooks().hold_folds(held);
        assert!(
            format!("{store:?}").contains("hooks: FoldHooks"),
            "the store's Debug names its hooks"
        );
        Self {
            dir,
            store,
            tell,
            seen,
            go,
        }
    }

    /// Starts a let-go of every unused entry on another thread.
    fn let_go(&self) -> thread::JoinHandle<Result<usize, EntryError>> {
        let s = self.store.clone();
        thread::spawn(move || s.let_go_unused())
    }

    /// The next thing seen.
    fn next(&self) -> Seen {
        self.seen.recv().unwrap()
    }

    /// Asserts that the let-go has started the fold of `name` and holds it, and that the map of
    /// entries is free meanwhile.
    fn folding(&self, name: &str) {
        match self.next() {
            Seen::Hook(Step::Folding(p)) => assert_eq!(p, pack(name)),
            other => panic!("the fold of {name} starts, not {other:?}"),
        }
        assert!(
            self.store.map_is_free(),
            "the fold of {name} runs out of the map of entries, which every open waits for"
        );
    }

    /// Asserts that the next step is a wait for the let-go's closes, then lets the held fold go
    /// on, joins the let-go `pass` (which closed one entry) and returns what comes next that is
    /// not another such wait: the end of the call that waited.
    fn awaits_closes(&self, pass: thread::JoinHandle<Result<usize, EntryError>>) -> Seen {
        match self.next() {
            Seen::Hook(Step::AwaitsCloses) => {}
            other => panic!("the call waits for the let-go's closes, not {other:?}"),
        }
        self.go.send(()).unwrap();
        assert_eq!(pass.join().unwrap().unwrap(), 1);
        loop {
            match self.next() {
                Seen::Hook(Step::AwaitsCloses) => {}
                other => break other,
            }
        }
    }

    /// Asserts that another store of the same directory opens `name`: its data file is unlocked.
    fn unlocked(&self, name: &str) {
        store(&self.dir, Some(BOOT)).open(&spec(name, MIB)).unwrap();
    }

    /// Whether nothing more was seen so far.
    fn quiet(&self) -> bool {
        self.seen.try_recv().is_err()
    }
}

/// Asserts that while a let-go folds an entry's journal (the fold held), the map of entries is
/// free: an open of a pack not open yet, an open and a get of a pack open, and the list of packs
/// all return, and none waits; once the fold goes on, the let-go counts the entry it closed.
/// Before, the let-go folded under the map, and each of these waited for every fold of the pass.
#[test]
fn an_open_of_another_pack_does_not_wait_for_a_let_go_fold() {
    let w = Watched::new("inproc-let-go-other-pack");
    let s = &w.store;
    let in_use = open(s, "in-use", MIB);
    drop(open(s, "old", MIB));
    let pass = w.let_go();
    w.folding("old");
    s.open(&spec("fresh", MIB)).unwrap();
    let again = s.open(&spec("in-use", MIB)).unwrap();
    assert!(
        std::ptr::addr_eq(Arc::as_ptr(&again), Arc::as_ptr(&in_use)),
        "the open entry itself"
    );
    assert!(s.get(&pack("in-use")).is_some());
    assert_eq!(s.packs(), vec![pack("fresh"), pack("in-use")]);
    assert!(w.quiet(), "no open waited");
    w.go.send(()).unwrap();
    assert_eq!(pass.join().unwrap().unwrap(), 1);
    assert!(w.quiet(), "one fold");
}

/// Asserts that an open of a pack whose entry a let-go is closing waits for the close (seen as a
/// step), never meets the data file the closing entry still locks or the journal mid-fold, and,
/// once the close is done, opens the pack again from the folded snapshot: the committed cell is
/// `present` with its bytes, the cell published and not committed is `absent`, the last use the
/// fold recorded is back, and the new entry holds the data file's lock. Taken out of the map and
/// closed with nothing to wait on, the open failed on the lock (`flock`).
#[test]
fn an_open_of_a_pack_being_let_go_waits_for_its_close_and_finds_its_cells() {
    let w = Watched::new("inproc-let-go-reopen");
    let s = &w.store;
    let e = open(s, "a", 2 * MIB);
    publish(&e, 0, 5);
    e.commit_batch().unwrap();
    publish(&e, 1, 6);
    e.touch(55_000, 0);
    drop(e);
    let pass = w.let_go();
    w.folding("a");
    let opener = {
        let (s, tell) = (s.clone(), w.tell.clone());
        thread::spawn(move || {
            let opened = s.open(&spec("a", 2 * MIB)).map(drop);
            tell.send(Seen::Opened(opened)).unwrap();
        })
    };
    match w.next() {
        Seen::Hook(Step::OpenWaits(p)) => assert_eq!(p, pack("a")),
        other => panic!("the open of the pack being closed waits for its close, not {other:?}"),
    }
    w.go.send(()).unwrap();
    assert_eq!(pass.join().unwrap().unwrap(), 1);
    loop {
        match w.next() {
            Seen::Hook(Step::OpenWaits(_)) => {}
            Seen::Opened(opened) => break opened.unwrap(),
            other => panic!("the open ends, not {other:?}"),
        }
    }
    opener.join().unwrap();
    assert_eq!(s.packs(), vec![pack("a")]);
    let a = s.entry(&pack("a")).unwrap();
    assert_eq!(state(&a, 0), CellState::Present);
    assert_eq!(a.read_cell(0).unwrap(), cell_bytes(&a, 0, 5));
    assert_eq!(state(&a, 1), CellState::Absent);
    assert_eq!(a.last_use(), 55_000, "the folded snapshot's last use");
    let other = store(&w.dir, Some(BOOT));
    let err = other.open(&spec("a", 2 * MIB)).err().unwrap();
    assert!(
        matches!(err, EntryError::HeldByOtherProcess { .. }),
        "the entry opened again holds the lock: {err:?}"
    );
}

/// Asserts that an entry a let-go chose and has not reached yet stays open while the let-go folds
/// another: its open returns it at once, without a wait, and the let-go then keeps it as an entry
/// in use and counts only the one it closed.
#[test]
fn an_open_takes_back_an_entry_the_let_go_has_not_reached_yet() {
    let w = Watched::new("inproc-let-go-take-back");
    let s = &w.store;
    open(s, "a", MIB).touch(1_000, 0);
    open(s, "b", MIB).touch(2_000, 0);
    let pass = w.let_go();
    w.folding("a");
    let b = s.open(&spec("b", MIB)).unwrap();
    assert_eq!(b.last_use(), 2_000, "the entry still open");
    assert!(w.quiet(), "no open waited");
    w.go.send(()).unwrap();
    drop(w.go);
    assert_eq!(pass.join().unwrap().unwrap(), 1);
    assert!(w.seen.try_recv().is_err(), "b was not folded");
    assert_eq!(s.packs(), vec![pack("b")]);
}

/// Asserts that the store's close, while a let-go folds an entry, waits for that close (seen as a
/// step) and returns only after it, so the process exits with every journal folded.
#[test]
fn the_stores_close_waits_for_the_closes_of_a_let_go() {
    let w = Watched::new("inproc-let-go-close");
    let s = &w.store;
    drop(open(s, "a", MIB));
    let kept = open(s, "b", MIB);
    let pass = w.let_go();
    w.folding("a");
    let closer = {
        let (s, tell) = (s.clone(), w.tell.clone());
        thread::spawn(move || tell.send(Seen::Closed(s.close())).unwrap())
    };
    match w.awaits_closes(pass) {
        Seen::Closed(closed) => closed.unwrap(),
        other => panic!("the store's close ends, not {other:?}"),
    }
    closer.join().unwrap();
    assert_eq!(s.packs(), vec![pack("b")]);
    drop(kept);
}

/// Asserts that a drop of the unused entries (the hand-over's) while a let-go of the evictor folds
/// an entry waits for that close (seen as a step) and returns only after it: the data file of the
/// entry the let-go took is unlocked by then, for the process the node is handed to.
#[test]
fn a_drop_of_the_unused_entries_waits_for_the_closes_of_a_let_go() {
    let w = Watched::new("inproc-let-go-drop");
    let s = &w.store;
    drop(open(s, "a", MIB));
    let kept = open(s, "b", MIB);
    let pass = w.let_go();
    w.folding("a");
    let dropper = {
        let (s, tell) = (s.clone(), w.tell.clone());
        thread::spawn(move || tell.send(Seen::Dropped(s.drop_unused())).unwrap())
    };
    match w.awaits_closes(pass) {
        Seen::Dropped(count) => assert_eq!(count, 0, "b is in use"),
        other => panic!("the drop ends, not {other:?}"),
    }
    dropper.join().unwrap();
    w.unlocked("a");
    drop(kept);
}

/// Asserts that a let-go of every unused entry while another let-go folds an entry waits for that
/// close (seen as a step), though it took none itself, and returns only after it: the data file is
/// unlocked by then.
#[test]
fn a_let_go_of_every_unused_entry_waits_for_the_closes_of_another() {
    let w = Watched::new("inproc-let-go-twice");
    let s = &w.store;
    drop(open(s, "a", MIB));
    let kept = open(s, "b", MIB);
    let pass = w.let_go();
    w.folding("a");
    let second = {
        let (s, tell) = (s.clone(), w.tell.clone());
        thread::spawn(move || tell.send(Seen::LetGo(s.let_go_unused())).unwrap())
    };
    match w.awaits_closes(pass) {
        Seen::LetGo(count) => assert_eq!(count.unwrap(), 0, "the first let-go took a"),
        other => panic!("the second let-go ends, not {other:?}"),
    }
    second.join().unwrap();
    w.unlocked("a");
    drop(kept);
}

/// Asserts that an entry a let-go chose and has not reached yet, removed meanwhile (its files
/// unlinked), is skipped: the let-go folds nothing of it, counts only the entry it closed, and
/// writes no file of the removed entry again.
#[test]
fn a_let_go_skips_an_entry_removed_before_it_reached_it() {
    let w = Watched::new("inproc-let-go-removed");
    let s = &w.store;
    open(s, "a", MIB).touch(1_000, 0);
    let b = open(s, "b", MIB);
    b.touch(2_000, 0);
    let files: Vec<_> = FileKind::ALL.into_iter().map(|k| b.path(k)).collect();
    drop(b);
    let pass = w.let_go();
    w.folding("a");
    assert!(s.remove(&pack("b")).unwrap());
    w.go.send(()).unwrap();
    drop(w.go);
    assert_eq!(pass.join().unwrap().unwrap(), 1);
    assert!(w.seen.try_recv().is_err(), "b was not folded");
    assert!(s.packs().is_empty());
    for file in files {
        assert!(!file.exists(), "{} stays unlinked", file.display());
    }
}
