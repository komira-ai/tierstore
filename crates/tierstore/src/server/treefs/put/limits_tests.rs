//! The directories the kernel was told of as items of the resource manager: the order they go in is
//! the order of their namings, the manager keeps its numbers of them beside the node's row, the
//! kind's answers never find the lock `state` held, a hand-over and a directory taken back are
//! charged whatever the budget, no request asks each directory whether it may go, and room made
//! at the bound asks at most `MOST_LOOKED_AT` of them.

use std::sync::atomic::Ordering;
use std::time::Duration;

use tierstore_limits::LetGo;

use super::super::super::carry::{Handed, HeldDir};
use super::super::super::testing::SpaceRig;
use super::super::dirs::MOST_LOOKED_AT;
use super::super::dirs_tests::{held, shown, told, walk};
use crate::server::treefs::testing::until;

/// A rig named `name` whose table of directories is bounded at `most`.
fn rig(name: &str, most: usize) -> SpaceRig {
    let rig = SpaceRig::new(name);
    rig.space.bound_dirs(most);
    rig
}

/// Looks up `cas/b/{name}` for each name: their numbers.
fn walk_all<const N: usize>(rig: &SpaceRig, names: [&str; N]) -> [u64; N] {
    names.map(|name| walk(&rig.space, &format!("cas/b/{name}")))
}

/// Stages a file in the directory `dir`, so that it holds a name.
fn stage(rig: &SpaceRig, dir: u64, name: &str) {
    let (_, fh) = rig.space.create(dir, name).unwrap();
    rig.space.release(fh);
}

/// Asserts that a new directory at the bound lets go of the directory named least recently, by the
/// stamp of its lease and not by when it was told of: `x0`, told of first but named again since, is
/// kept while `x1` goes, and then `x2`; `cas` and `cas/b`, named at each walk, may not go and
/// stay. Catches a let-go order taken from the registration (`x0` would go) or from the
/// cursor of an earlier room-making (the new `x3` would go before `x2`).
#[test]
fn a_dir_let_go_order_is_least_recently_named_via_the_stamp() {
    let rig = rig("put-dirs-stamp", 5);
    let space = &rig.space;
    let [x0, x1, x2] = walk_all(&rig, ["x0", "x1", "x2"]);
    assert_eq!(held(space), 5);
    assert_eq!(walk(space, "cas/b/x0"), x0);
    let [x3] = walk_all(&rig, ["x3"]);
    assert_eq!(
        [x0, x1, x2, x3].map(|ino| told(space, ino)),
        [true, false, true, true]
    );
    let [x4] = walk_all(&rig, ["x4"]);
    let order = [x0, x2, x3, x4].map(|ino| told(space, ino));
    assert_eq!(order, [true, false, true, true]);
    assert_eq!(held(space), 5);
    assert_eq!(shown(&rig), (5, 5, 0));
    assert_eq!(locked_let_go_full(&rig), 2);
}

/// The directories let go of at the bound since the start.
fn locked_let_go_full(rig: &SpaceRig) -> u64 {
    crate::server::treefs::locked(&rig.space.state).dirs_let_go_full
}

/// Asserts the manager's numbers of the put directories after a sweep above the high mark: what is
/// held, what is in use (the directories that hold a name, the census's count), what is not, the
/// highest in use seen and no refusal; and that the node still shows its row of them, at the same
/// count. Then a new directory at the bound with none that may go is refused once, which both
/// count, and the census of that refusal raises what is in use and its peak to the directories
/// that hold a name. Catches numbers that are not exported or not kept, and a refusal counted on
/// each try.
#[test]
fn put_dirs_resource_rows_report_held_in_use_unused_peak() {
    let rig = rig("put-dirs-rows", 10);
    let space = &rig.space;
    let [x0, ..] = walk_all(&rig, ["x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7"]);
    stage(&rig, x0, "f.part");
    let row = space.dirs_row();
    assert_eq!(
        (row.budget, row.held, row.in_use, row.refusals),
        (10, 10, 0, 0)
    );
    space.sweep();
    let row = space.dirs_row();
    assert_eq!((row.held, row.in_use, row.unused), (8, 1, 7));
    assert_eq!(
        (row.in_use_peak, row.refusals, row.sweep_stuck),
        (1, 0, false)
    );
    assert_eq!(shown(&rig), (8, 10, 0));
    let kept = (3..8).map(|i| walk(space, &format!("cas/b/x{i}")));
    let kept: Vec<u64> = kept.chain(walk_all(&rig, ["y0", "y1"])).collect();
    for dir in kept {
        stage(&rig, dir, "f.part");
    }
    let refused = space.lookup(walk(space, "cas/b"), "z");
    assert_eq!(refused, Ok(None));
    let row = space.dirs_row();
    assert_eq!(
        (row.held, row.in_use, row.in_use_peak, row.refusals),
        (10, 8, 8, 1)
    );
    assert_eq!(shown(&rig), (10, 10, 1));
}

/// Asserts that the kind's answers (whether a directory may go, and the let-go itself) never find
/// the lock `state` held: at the bound a lookup, a `mkdir` and a request by the number of a
/// directory let go of each make room with the lock dropped, and the answers take it themselves.
/// Catches room made with the lock held, which deadlocks on the lock the kind takes again.
#[test]
fn tell_dir_never_calls_the_manager_blocking_path_under_the_state_lock() {
    let rig = rig("put-dirs-lock", 4);
    let space = &rig.space;
    let [x0, x1] = walk_all(&rig, ["x0", "x1"]);
    let [x2] = walk_all(&rig, ["x2"]);
    assert_eq!(
        [x0, x1, x2].map(|ino| told(space, ino)),
        [false, true, true]
    );
    let made = space.mkdir(walk(space, "cas/b"), "m").unwrap();
    assert!(made.dir && !told(space, x1));
    assert_eq!(space.getattr(x0).map(|attr| attr.dir), Ok(true));
    assert!(told(space, x0) && !told(space, x2));
    let (answers, held_then) = &space.limits.answers;
    assert!(answers.load(Ordering::Acquire) > 0);
    assert_eq!(held_then.load(Ordering::Acquire), 0);
}

/// Asserts that a hand-over of more directories than the budget, and a directory taken back from
/// the record when none may go, are each told of over the bound and charged, with no refusal
/// counted: the manager holds them all. Catches a refused or uncharged hand-over, which would
/// leave the kernel's directories unknown or the budget wrong.
#[test]
fn take_over_and_recall_charge_without_refusing() {
    let rig = rig("put-dirs-take-over", 3);
    let space = &rig.space;
    let dirs = ["cas", "cas/b", "cas/b/x0", "cas/b/x1", "cas/b/x2"].map(|path| HeldDir {
        lookups: Some(1),
        made: false,
        path: path.to_owned(),
    });
    space.take_over(Some(Handed {
        dirs: dirs.into(),
        opens: Vec::new(),
    }));
    let row = space.dirs_row();
    assert_eq!((row.held, row.refusals), (5, 0));
    assert_eq!(held(space), 5);
    let rig = self::rig("put-dirs-recall", 4);
    let space = &rig.space;
    let [x0, x1] = walk_all(&rig, ["x0", "x1"]);
    let [x2] = walk_all(&rig, ["x2"]);
    assert!(!told(space, x0));
    stage(&rig, x1, "f.part");
    stage(&rig, x2, "f.part");
    assert_eq!(space.getattr(x0).map(|attr| attr.dir), Ok(true));
    assert!(told(space, x0) && told(space, x1) && told(space, x2));
    let row = space.dirs_row();
    assert_eq!((row.held, row.refusals), (5, 0));
    assert_eq!(held(space), 5);
}

/// Asserts that no request and no sweep below the high mark asks a directory whether it may go:
/// lookups, requests by number and sweeps of a table below its high mark ask none, and only a
/// sweep above it (or room made at the bound) does. Catches a census that asks every directory at
/// each request or sweep, which costs the whole table each time.
#[test]
fn no_periodic_census_runs_over_the_dirs() {
    let rig = rig("put-dirs-census", 10);
    let space = &rig.space;
    let dirs = walk_all(&rig, ["x0", "x1", "x2", "x3", "x4", "x5"]);
    for _ in 0..3 {
        for ino in dirs {
            assert_eq!(space.getattr(ino).map(|attr| attr.dir), Ok(true));
        }
        space.sweep();
    }
    let asked = &space.limits.asked;
    assert_eq!(asked.load(Ordering::Acquire), 0);
    let _ = walk_all(&rig, ["y0", "y1"]);
    assert_eq!(asked.load(Ordering::Acquire), 0);
    space.sweep();
    assert!(asked.load(Ordering::Acquire) > 0);
    assert_eq!(held(space), 8);
}

/// Asserts that the kind answers for a directory that is not told of (none, or a number the table
/// does not hold) that it is in use and cannot be let go of, and does not let go of it. Catches a
/// handle that outlived its directory taken as one that may go.
#[test]
fn a_directory_no_longer_told_of_is_in_use_and_never_let_go() {
    let rig = rig("put-dirs-gone", 10);
    let space = &rig.space;
    let [x0] = walk_all(&rig, ["x0"]);
    assert!(space.dir_in_use(None));
    assert!(space.dir_in_use(Some(x0 ^ 1)));
    assert!(!space.dir_in_use(Some(x0)));
    let answers = space.let_go_dirs([None, Some(x0 ^ 1)].into_iter());
    assert_eq!(answers, vec![LetGo::Busy, LetGo::Busy]);
    assert!(told(space, x0));
    assert_eq!(space.let_go_dirs([Some(x0)].into_iter()), vec![LetGo::Gone]);
    assert!(!told(space, x0));
    assert_eq!(locked_let_go_full(&rig), 0);
}

/// Asserts that a crossing of the high mark wakes the sweep's thread, whose period is far longer
/// than the test: the thread lets go of directories down to the low mark. Catches a pressure
/// callback that does not reach the sweep, which would leave the table at its bound until the
/// next period.
#[test]
fn a_crossing_of_the_high_mark_wakes_the_sweep() {
    let rig = rig("put-dirs-wake", 10);
    let space = &rig.space;
    space.start_sweep(Duration::from_secs(86_400)).unwrap();
    let _ = walk_all(&rig, ["x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7"]);
    until(|| held(space) == 8);
    assert_eq!(space.dirs_row().held, 8);
}

/// Asserts that room made at the bound asks at most [`MOST_LOOKED_AT`] directories whether they may
/// go: with more directories than that, every one holding a name, a new directory is refused once,
/// after the first [`MOST_LOOKED_AT`] were asked and none of the rest, and every directory stays.
/// Catches a room-making that asks the whole table, which costs the whole table at each new
/// directory while the table is full.
#[test]
fn room_made_at_the_bound_asks_at_most_the_first_directories() {
    let most = MOST_LOOKED_AT + 16;
    let rig = rig("put-dirs-looked", most);
    let space = &rig.space;
    for i in 0..most - 2 {
        let dir = walk(space, &format!("cas/b/x{i}"));
        stage(&rig, dir, "f.part");
    }
    assert_eq!(held(space), most);
    let asked = &space.limits.asked;
    let before = asked.load(Ordering::Acquire);
    let refused = space.lookup(walk(space, "cas/b"), "z");
    assert_eq!(refused, Ok(None));
    let looked = asked.load(Ordering::Acquire) - before;
    assert_eq!(looked, u64::try_from(MOST_LOOKED_AT).unwrap());
    assert_eq!(held(space), most);
    assert_eq!(space.dirs_row().refusals, 1);
}
