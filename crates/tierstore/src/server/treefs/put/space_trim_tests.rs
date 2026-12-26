//! The room the table of the directories the kernel was told of keeps below its bound: a sweep that
//! finds it above its high mark (90 % of the bound) lets go of the least recently named directories
//! that may go, however far back they are, down to its low mark (80 %), so that a job start finds
//! room rather than the bound. The bound is lowered to 100 through the space (high mark 90, low
//! mark 80), as the constant is too large to reach; the clock is the rig's, moved by hand.

use rustix::io::Errno;
use tracing::Level;

use super::super::let_go::MOST_LET_GO;
use super::super::testing::{SpaceRig, logs};
use super::dir_ino;
use super::dirs::marks;
use super::dirs_tests::{STAGE_TTL_MS, held, line, said, shown, shown_let_go, told, walk, walked};

/// The bound the tests give the table.
const MOST: usize = 100;

/// The directories that may not go, least recently named, of the table that a sweep walks past:
/// one batch of the manager's asks about the directories.
const KEPT: usize = 64;

/// A rig named `name` whose table of directories is bounded at [`MOST`].
fn rig(name: &str) -> SpaceRig {
    let rig = SpaceRig::new(name);
    rig.space.bound_dirs(MOST);
    rig
}

/// Looks up the directories `cas/b/{stem}{i}` for each `i` of `range`, in order: their numbers.
fn walk_all(rig: &SpaceRig, stem: &str, range: std::ops::Range<usize>) -> Vec<u64> {
    range
        .map(|i| walk(&rig.space, &format!("cas/b/{stem}{i}")))
        .collect()
}

/// Looks up the directories `cas/b/{stem}{i}` for each `i` of `range` and stages a file in each,
/// so that none of them may go: their numbers.
fn walk_kept(rig: &SpaceRig, stem: &str, range: std::ops::Range<usize>) -> Vec<u64> {
    let dirs = walk_all(rig, stem, range);
    for &dir in &dirs {
        let (_, fh) = rig.space.create(dir, "f.part").unwrap();
        rig.space.release(fh);
    }
    dirs
}

/// Asserts the marks of a bound of 65,536, of a bound not a multiple of 100 (898,171), of the
/// tests' bound and of the largest a manager may give: 90 % and 80 %,
/// rounded down, whatever the bound. Catches a mark that overflows on a bound the process derived
/// (an unlimited manager's), and a rounding that differs from the manager's marks.
#[test]
fn the_marks_are_ninety_and_eighty_percent_of_the_bound() {
    assert_eq!(marks(65_536), (58_982, 52_428));
    assert_eq!(marks(898_171), (808_353, 718_536));
    assert_eq!(marks(MOST), (90, 80));
    assert_eq!(marks(8), (7, 6));
    assert_eq!(
        marks(usize::MAX),
        (usize::MAX / 100 * 90 + 13, usize::MAX / 100 * 80 + 12)
    );
}

/// Asserts that a sweep of a table at its bound whose [`KEPT`] least recently named
/// directories may not go (each holds a staged file) and whose next one may walks past them: it
/// lets go of the least recently named that may go down to the low mark, so a new job's directory
/// is told of after it, and nothing is refused.
#[test]
fn a_sweep_walks_past_the_directories_that_may_not_go_so_a_new_one_is_told_of() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = rig("put-trim-past-kept");
    let space = &rig.space;
    let kept = walk_kept(&rig, "k", 0..KEPT);
    // `cas`, `cas/b`, the kept ones and 34 that may go: the bound.
    let free = walk_all(&rig, "g", 0..MOST - 2 - KEPT);
    assert_eq!(held(space), MOST);
    space.sweep();
    assert_eq!(held(space), 80);
    let new = walked(space, "cas/b/new");
    assert_eq!(new, Ok(Some(dir_ino("cas/b/new"))));
    assert_eq!(held(space), 81);
    for &dir in &kept {
        assert!(told(space, dir));
    }
    // The 20 least recently named that may go went; the 14 named after them stay.
    for (i, &dir) in free.iter().enumerate() {
        assert_eq!(told(space, dir), i >= 20, "g{i}");
    }
    // The node is shown the table as the sweep left it, with nothing refused.
    assert_eq!(shown(&rig), (80, MOST as u64, 0));
    assert_eq!(shown_let_go(&rig), (20, MOST_LET_GO as u64, 0));
    assert_eq!(said(&lines), [line((0, 20, 0, 0), 0, (MOST, 80, 20), None)]);
}

/// Asserts that one sweep of a table above its high mark whose directories may all go brings it to
/// its low mark exactly, letting go of the least recently named first (a request by number names a
/// directory as a lookup does, so the first made is kept once asked for), keeps the most recently
/// named, and that the next sweep, at the low mark, lets go of nothing and says nothing.
#[test]
fn one_sweep_above_the_high_mark_trims_to_the_low_mark_least_recently_named_first() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = rig("put-trim-lru");
    let space = &rig.space;
    let dirs = walk_all(&rig, "d", 0..93);
    assert!(space.getattr(dirs[0]).unwrap().dir);
    assert_eq!(held(space), 95);
    space.sweep();
    assert_eq!(held(space), 80);
    assert!(told(space, dirs[0]));
    for (i, &dir) in dirs.iter().enumerate().skip(1) {
        assert_eq!(told(space, dir), i > 15, "d{i}");
    }
    for dir in [dir_ino("cas"), dir_ino("cas/b")] {
        assert!(told(space, dir));
    }
    space.sweep();
    assert_eq!(held(space), 80);
    assert_eq!(said(&lines), [line((0, 15, 0, 0), 0, (MOST, 80, 15), None)]);
}

/// Asserts that a directory the trim let go of is told of again as it was by a request by its
/// number: its attributes under the number it had, the lookups the kernel holds (two FORGETs of one
/// each are needed before it is `ESTALE`), and that `mkdir` made the directory below it, which the
/// record keeps (a `mkdir` of it again is `EEXIST`, and its lookup is a directory under its
/// number).
#[test]
fn a_directory_the_trim_let_go_of_is_told_of_again_as_it_was() {
    let rig = rig("put-trim-recall");
    let space = &rig.space;
    let job = walk(space, "cas/b/job");
    let b = walk(space, "cas/b");
    assert_eq!(
        space.lookup(b, "job").unwrap().map(|attr| attr.ino),
        Some(job)
    );
    let made = space.mkdir(job, "made").unwrap().ino;
    let _ = walk_all(&rig, "d", 0..92);
    assert_eq!(held(space), 96);
    space.sweep();
    assert_eq!(held(space), 80);
    assert!(!told(space, job));
    assert!(!told(space, made));
    let attr = space.getattr(job).unwrap();
    assert!(attr.dir);
    assert_eq!(attr.ino, job);
    assert!(told(space, job));
    assert_eq!(space.mkdir(job, "made"), Err(Errno::EXIST));
    let again = space.lookup(job, "made").unwrap().unwrap();
    assert!(again.dir);
    assert_eq!(again.ino, made);
    let (_, fh) = space.create(made, "x.part").unwrap();
    space.release(fh);
    space.unlink(made, "x.part").unwrap();
    space.forget(job, 1);
    assert!(space.getattr(job).is_ok());
    space.forget(job, 1);
    assert_eq!(space.getattr(job), Err(Errno::STALE));
}

/// Asserts that a sweep of a table at or below its high mark lets go of the directories no request
/// named for the stage TTL and of no other, however full: at the high mark exactly it lets go of
/// none, and one directory past it trims the table to its low mark, the least recently named first.
#[test]
fn at_or_below_the_high_mark_a_sweep_lets_go_only_of_idle_directories() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = rig("put-trim-below");
    let space = &rig.space;
    let idle = walk_all(&rig, "i", 0..5);
    rig.rig.clock.advance(1);
    let named = walk_all(&rig, "n", 0..83);
    assert_eq!(held(space), 90);
    rig.rig.clock.advance(STAGE_TTL_MS - 1);
    space.sweep();
    assert_eq!(held(space), 85);
    for &dir in &idle {
        assert!(!told(space, dir));
    }
    let more = walk_all(&rig, "m", 0..5);
    assert_eq!(held(space), 90);
    space.sweep();
    assert_eq!(held(space), 90);
    for &dir in named.iter().chain(&more) {
        assert!(told(space, dir));
    }
    let _ = walk(space, "cas/b/past");
    assert_eq!(held(space), 91);
    space.sweep();
    assert_eq!(held(space), 80);
    for (i, &dir) in named.iter().enumerate() {
        assert_eq!(told(space, dir), i >= 11, "n{i}");
    }
    assert_eq!(
        said(&lines),
        [
            line((5, 0, 0, 0), 0, (MOST, 85, 5), None),
            line((0, 11, 0, 0), 0, (MOST, 80, 16), None)
        ]
    );
}

/// Asserts that a sweep of a table above its high mark where too few may go lets go of all that
/// may, says how many it holds that may not go, and says so again at each sweep while it stays
/// above its high mark; and that once those names go, the next sweep trims it to the low mark, the
/// least recently named first.
#[test]
fn a_sweep_that_cannot_reach_the_low_mark_says_how_many_may_not_go() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = rig("put-trim-short");
    let space = &rig.space;
    let kept = walk_kept(&rig, "k", 0..90);
    let free = walk_all(&rig, "g", 0..5);
    assert_eq!(held(space), 97);
    space.sweep();
    assert_eq!(held(space), 92);
    for &dir in &free {
        assert!(!told(space, dir));
    }
    space.sweep();
    assert_eq!(held(space), 92);
    for &dir in &kept[..20] {
        space.unlink(dir, "f.part").unwrap();
    }
    space.sweep();
    assert_eq!(held(space), 80);
    for (i, &dir) in kept.iter().enumerate() {
        assert_eq!(told(space, dir), i >= 12, "k{i}");
    }
    assert_eq!(shown(&rig), (80, MOST as u64, 0));
    assert_eq!(
        said(&lines),
        [
            line((0, 5, 0, 0), 0, (MOST, 92, 5), Some(92)),
            line((0, 0, 0, 0), 0, (MOST, 92, 5), Some(92)),
            line((0, 12, 0, 0), 0, (MOST, 80, 17), None)
        ]
    );
}
