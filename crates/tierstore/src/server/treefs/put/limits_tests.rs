//! The directories the kernel was told of as items of the resource manager: the order they go in is
//! the order of their namings, the manager keeps its numbers of them beside the node's row, the
//! kind's answers never find the lock `state` held, a hand-over and a directory taken back are
//! charged whatever the budget, and no request asks each directory whether it may go.

use std::sync::atomic::Ordering;
use std::time::Duration;

use tierstore_limits::LetGo;
use tracing::Level;

use super::super::super::carry::{Handed, HeldDir};
use super::super::super::testing::{SpaceRig, logs};
use super::super::dir_ino;
use super::super::dirs_tests::{STAGE_TTL_MS, held, shown, told, walk, walked};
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

/// Asserts that a new directory at the bound lets go of the directories named least recently, by
/// the stamp of their leases and not by when they were told of: `x0`, told of first but named
/// again since, is kept while the next 17 (one and the room-making's batch of 16 more) go, and the
/// next new directory at the bound lets go of the 17 after them, not of those told of since;
/// `cas` and `cas/b`, named at each walk, may not go and stay. Catches a let-go order taken from
/// the registration (`x0` would go) or from the newest end (`y` or a `z` would go before `x18`).
#[test]
fn a_dir_let_go_order_is_least_recently_named_via_the_stamp() {
    let rig = rig("put-dirs-stamp", 40);
    let space = &rig.space;
    let xs: Vec<u64> = (0..38)
        .map(|i| walk(space, &format!("cas/b/x{i}")))
        .collect();
    assert_eq!(held(space), 40);
    assert_eq!(walk(space, "cas/b/x0"), xs[0]);
    let [y] = walk_all(&rig, ["y"]);
    for (i, &dir) in xs.iter().enumerate() {
        assert_eq!(told(space, dir), i == 0 || i > 17, "x{i}");
    }
    assert_eq!(held(space), 24);
    let zs: Vec<u64> = (0..16)
        .map(|i| walk(space, &format!("cas/b/z{i}")))
        .collect();
    assert_eq!(held(space), 40);
    let _ = walk_all(&rig, ["w"]);
    for (i, &dir) in xs.iter().enumerate() {
        assert_eq!(told(space, dir), i == 0 || i > 34, "x{i}");
    }
    assert!(told(space, y) && zs.iter().all(|&dir| told(space, dir)));
    assert_eq!(held(space), 24);
    assert_eq!(shown(&rig), (24, 40, 0));
    assert_eq!(locked_let_go_full(&rig), 34);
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
/// `x1` holds a staged file, so each room-making has one directory that may go. Catches room made
/// with the lock held, which deadlocks on the lock the kind takes again.
#[test]
fn tell_dir_never_calls_the_manager_blocking_path_under_the_state_lock() {
    let rig = rig("put-dirs-lock", 4);
    let space = &rig.space;
    let [x0, x1] = walk_all(&rig, ["x0", "x1"]);
    stage(&rig, x1, "f.part");
    let [x2] = walk_all(&rig, ["x2"]);
    assert_eq!(
        [x0, x1, x2].map(|ino| told(space, ino)),
        [false, true, true]
    );
    let made = space.mkdir(walk(space, "cas/b"), "m").unwrap();
    assert!(made.dir && !told(space, x2));
    assert_eq!(space.getattr(x0).map(|attr| attr.dir), Ok(true));
    assert!(told(space, x0) && !told(space, made.ino) && told(space, x1));
    let (answers, held_then) = &space.limits.answers;
    assert!(answers.load(Ordering::Acquire) > 0);
    assert_eq!(held_then.load(Ordering::Acquire), 0);
}

/// Asserts that a hand-over of more directories than the budget, none of which may go (`cas` leads
/// to the prefix `cas/b`), and a directory taken back from the record when none may go, are each
/// told of over the bound and charged, with no refusal counted: the manager holds them all.
/// Catches a refused or uncharged hand-over, which would leave the kernel's directories unknown or
/// the budget wrong.
#[test]
fn take_over_and_recall_charge_without_refusing() {
    let rig = rig("put-dirs-take-over", 1);
    let space = &rig.space;
    let dirs = ["cas", "cas/b"].map(|path| HeldDir {
        lookups: Some(1),
        made: false,
        path: path.to_owned(),
    });
    space.take_over(Some(Handed {
        dirs: dirs.into(),
        opens: Vec::new(),
    }));
    let row = space.dirs_row();
    assert_eq!((row.held, row.refusals), (2, 0));
    assert_eq!(held(space), 2);
    let rig = self::rig("put-dirs-recall", 4);
    let space = &rig.space;
    let [x0, x1] = walk_all(&rig, ["x0", "x1"]);
    stage(&rig, x1, "f.part");
    let [x2] = walk_all(&rig, ["x2"]);
    assert!(!told(space, x0));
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

/// The committed TTL of a rig, in milliseconds (`testing::settings`).
const COMMITTED_TTL_MS: u64 = 600_000;

/// Commits a file `name` in the directory `dir`, so that it holds a name until the committed TTL.
fn commit(rig: &SpaceRig, dir: u64, name: &str) {
    let part = format!("{name}.part");
    let (attr, fh) = rig.space.create(dir, &part).unwrap();
    assert_eq!(rig.space.write((attr.ino, fh), 0, b"x"), Ok(1));
    rig.space.release(fh);
    rig.space.rename((dir, &part), (dir, name), false).unwrap();
}

/// The namings of directories since the start of the rig's space: the stamps it issued.
fn namings(rig: &SpaceRig) -> u64 {
    rig.space.limits.ticks.load(Ordering::Acquire)
}

/// Asserts that a new directory at the bound lets go of an unused directory named after the 64
/// least recently named ones, every one of which holds a staged file: the room-making asks about
/// every directory in use on its way, not a window of the first 64, so the new directory is told
/// of, nothing is refused, and the 64 stay. Catches a window of the directories looked at, which
/// refuses the new directory (a lookup answers `ENOENT`) while an unused one lies past it.
#[test]
fn the_64th_oldest_in_use_does_not_hide_an_older_unused_dir_beyond_it() {
    const KEPT: usize = 64;
    let rig = rig("put-dirs-window", KEPT + 3);
    let space = &rig.space;
    let kept: Vec<u64> = (0..KEPT)
        .map(|i| walk(space, &format!("cas/b/k{i}")))
        .collect();
    for &dir in &kept {
        stage(&rig, dir, "f.part");
    }
    let [free] = walk_all(&rig, ["free"]);
    assert_eq!(held(space), KEPT + 3);
    assert_eq!(walked(space, "cas/b/new"), Ok(Some(dir_ino("cas/b/new"))));
    assert!(!told(space, free));
    assert!(kept.iter().all(|&dir| told(space, dir)));
    assert_eq!(held(space), KEPT + 3);
    assert_eq!(space.dirs_row().refusals, 0);
    let most = (KEPT + 3) as u64;
    assert_eq!(shown(&rig), (most, most, 0));
}

/// Asserts that the room-making at the bound names no directory it finds in use: a walk to a new
/// directory at the bound issues as many stamps as a walk to a directory already told of (its own
/// namings alone), and the directories in use keep the place their last naming gave them, so that
/// once they turn unused (the staged files below them go, which names the directories of the
/// files and not them) they are the first a sweep lets go of, before the directories named after
/// them. Catches a room-making that names each directory in use again, which issues a stamp for
/// each and moves them behind every directory named since, so that the sweep lets go of younger
/// ones first.
#[test]
fn in_use_dirs_older_than_unused_ones_are_skipped_without_changing_the_order() {
    let rig = rig("put-dirs-skip", 10);
    let space = &rig.space;
    let below = [walk(space, "cas/b/k0/s"), walk(space, "cas/b/k1/s")];
    let [k0, k1] = ["cas/b/k0", "cas/b/k1"].map(dir_ino);
    for dir in below {
        stage(&rig, dir, "f.part");
    }
    let free = walk_all(&rig, ["u0", "u1", "u2", "u3"]);
    assert_eq!(held(space), 10);
    let before = namings(&rig);
    assert_eq!(walk(space, "cas/b/u3"), free[3]);
    let one_walk = namings(&rig) - before;
    let before = namings(&rig);
    let [n0] = walk_all(&rig, ["n0"]);
    assert_eq!(namings(&rig) - before, one_walk);
    assert!(free.iter().all(|&dir| !told(space, dir)));
    for dir in below {
        space.unlink(dir, "f.part").unwrap();
    }
    let more = walk_all(&rig, ["m0", "m1", "m2"]);
    assert_eq!(held(space), 10);
    space.sweep();
    assert_eq!(held(space), 8);
    assert!(!told(space, k0) && !told(space, k1));
    for dir in below.into_iter().chain([n0]).chain(more) {
        assert!(told(space, dir));
    }
}

/// Asserts that a directory in use that the room-making at the bound passed over, and that turned
/// unused behind where it stopped, is let go of by a later room-making once it has gone past every
/// directory after that place, all in use, and come round to the oldest: `x` and `x/s` hold a
/// committed name when the first room-making passes them and lets go of the unused ones after
/// them; the name goes at the committed TTL (no request names either); every directory told of
/// after the first room-making holds a staged file; and the next new directory at the bound finds
/// room in `x` and `x/s`, with nothing refused. Catches a room-making that stops at a window of
/// directories in use, or one that lets go of one directory at most, which leaves `x/s` told of.
#[test]
fn a_dir_that_turns_unused_behind_the_cursor_is_found_after_wrap() {
    const FREE: usize = 17;
    let rig = rig("put-dirs-wrap", 4 + FREE);
    let space = &rig.space;
    let s = walk(space, "cas/b/x/s");
    let x = dir_ino("cas/b/x");
    commit(&rig, s, "out");
    let free: Vec<u64> = (0..FREE)
        .map(|i| walk(space, &format!("cas/b/u{i}")))
        .collect();
    assert_eq!(held(space), 4 + FREE);
    let [n] = walk_all(&rig, ["n"]);
    stage(&rig, n, "f.part");
    assert!(free.iter().all(|&dir| !told(space, dir)));
    assert!(told(space, x) && told(space, s));
    assert_eq!(held(space), 5);
    rig.rig.clock.advance(COMMITTED_TTL_MS);
    space.sweep();
    assert_eq!(held(space), 5);
    let kept: Vec<u64> = (0..FREE - 1)
        .map(|i| walk(space, &format!("cas/b/k{i}")))
        .collect();
    for &dir in &kept {
        stage(&rig, dir, "f.part");
    }
    assert_eq!(held(space), 4 + FREE);
    assert_eq!(walked(space, "cas/b/last"), Ok(Some(dir_ino("cas/b/last"))));
    assert!(!told(space, x) && !told(space, s));
    assert!(kept.iter().chain([&n]).all(|&dir| told(space, dir)));
    assert_eq!(held(space), 3 + FREE);
    assert_eq!(space.dirs_row().refusals, 0);
}

/// Asserts that a hand-over of more directories than the high mark of the budget is told of whole
/// and then trimmed, as a sweep would, to the low mark, the first handed over first (they all carry
/// the stamp of the hand-over, in the order handed), with nothing refused; that the trim says what
/// it let go of; and that a directory it let go of is told of again as it was by a request by its
/// number. Catches a hand-over that bypasses the budget, leaving the table above its high mark
/// until a sweep, and one refused at the budget, which would leave the kernel's directories unknown.
#[test]
fn take_over_past_the_budget_trims_instead_of_bypassing_it() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = rig("put-dirs-take-over-trim", 10);
    let space = &rig.space;
    let paths: Vec<String> = ["cas", "cas/b"]
        .map(str::to_owned)
        .into_iter()
        .chain((0..10).map(|i| format!("cas/b/x{i}")))
        .collect();
    let dirs = paths.iter().map(|path| HeldDir {
        lookups: Some(1),
        made: false,
        path: path.clone(),
    });
    space.take_over(Some(Handed {
        dirs: dirs.collect(),
        opens: Vec::new(),
    }));
    let row = space.dirs_row();
    assert_eq!((row.held, row.refusals), (8, 0));
    assert_eq!(held(space), 8);
    let inos: Vec<u64> = paths.iter().map(|path| dir_ino(path)).collect();
    for (i, &ino) in inos.iter().enumerate() {
        assert_eq!(told(space, ino), !(2..6).contains(&i), "{}", paths[i]);
    }
    let text = lines.text();
    let said: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("took over"))
        .collect();
    assert_eq!(
        said,
        [
            "tierstore fs: the put directory took over 12 directories, above its high mark of 9, \
          and let go of 4 of the least recently named that may go down to its low mark of 8: it \
          holds 8"
        ]
    );
    assert_eq!(space.getattr(inos[2]).map(|attr| attr.ino), Ok(inos[2]));
    assert!(told(space, inos[2]));
}

/// Asserts that the stage TTL still lets go of an unused directory no request named for that long
/// though a room-making at the bound passed over it while it was in use: the room-making does not
/// name it, so its age runs from the last request that named it, and the sweep at the TTL lets go
/// of it, of no directory named since, and says so. Catches an age taken from the room-making, or
/// a TTL release lost with the room-making's change, which would keep an idle directory for ever
/// below the high mark.
#[test]
fn ttl_age_release_still_lets_go_of_an_old_unused_dir() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = rig("put-dirs-ttl", 5);
    let space = &rig.space;
    let s = walk(space, "cas/b/old/s");
    let old = dir_ino("cas/b/old");
    stage(&rig, s, "f.part");
    let [free] = walk_all(&rig, ["free"]);
    rig.rig.clock.advance(1);
    let [n] = walk_all(&rig, ["n"]);
    assert!(!told(space, free) && told(space, old));
    space.unlink(s, "f.part").unwrap();
    rig.rig.clock.advance(STAGE_TTL_MS - 1);
    space.sweep();
    assert!(!told(space, old));
    for dir in [s, n, dir_ino("cas"), dir_ino("cas/b")] {
        assert!(told(space, dir));
    }
    assert_eq!(held(space), 4);
    assert_eq!(space.dirs_row().held, 4);
    let said = super::super::dirs_tests::said(&lines);
    let line = super::super::dirs_tests::line((1, 0, 1, 0), 0, (5, 4, 2), None);
    assert_eq!(said, [line]);
}
