//! The directories of the put directory that the kernel holds and never forgets. The kernel sends
//! a FORGET only when it evicts a directory, which a node with free memory may never do, so these
//! tests send none: the table of the directories the kernel was told of must still take every new
//! job's directory at its bound, let go only of directories whose answer does not change when it is
//! let go, tell of a directory it let go of again as it was when a request names it by number or
//! by path, under the number it had, and let go of the directories no request named for the stage
//! TTL at a sweep. The bound is lowered through the space, as the constant is too large to reach.

use rustix::io::Errno;
use tracing::Level;

use super::super::let_go::{LET_GO_KEPT, MOST_LET_GO};
use super::super::testing::{self, SpaceRig, logs};
use super::{PutSpace, dir_ino};
use crate::server::treefs::{ino, locked};

/// The stage TTL of a rig, in milliseconds (`testing::settings`).
pub(super) const STAGE_TTL_MS: u64 = 43_200_000;

/// The committed TTL of a rig, in milliseconds (`testing::settings`).
const COMMITTED_TTL_MS: u64 = 600_000;

/// The inode number of the directory `path`, looked up from `put/` name by name, as the kernel
/// does: none when a name of it is not there.
pub(super) fn walked(space: &PutSpace, path: &str) -> Result<Option<u64>, Errno> {
    let mut ino = ino::PUT;
    for name in path.split('/') {
        let Some(attr) = space.lookup(ino, name)? else {
            return Ok(None);
        };
        assert!(attr.dir, "{name} of {path} is a directory");
        ino = attr.ino;
    }
    Ok(Some(ino))
}

/// The inode number of the directory `path`, which must be there.
pub(super) fn walk(space: &PutSpace, path: &str) -> u64 {
    walked(space, path).unwrap().unwrap()
}

/// What a job does in its directory `dir`: creates `name.part`, writes it, closes it and commits
/// it as `name`.
fn commit(space: &PutSpace, dir: u64, name: &str) {
    let part = format!("{name}.part");
    let (attr, fh) = space.create(dir, &part).unwrap();
    assert_eq!(
        space.write((attr.ino, fh), 0, name.as_bytes()),
        Ok(name.len())
    );
    space.release(fh);
    space.rename((dir, &part), (dir, name), false).unwrap();
}

/// The held, limit and refused values the node shows of the directories the kernel was told of.
pub(super) fn shown(rig: &SpaceRig) -> (u64, u64, u64) {
    super::bounds_tests::shown(rig, "put_dirs")
}

/// The held, budget and refusals the process's resource manager shows of the record of the
/// directories let go of (`Resource::LetGoRecord`), read through a manager the space reports to.
pub(super) fn shown_let_go(rig: &SpaceRig) -> (u64, u64, u64) {
    let limits = tierstore_limits::Manager::unlimited();
    rig.space.report_to(&limits);
    let row = limits.row(tierstore_limits::Resource::LetGoRecord);
    (row.held, row.budget, row.refusals)
}

/// The directories the put directory holds now.
pub(super) fn held(space: &PutSpace) -> usize {
    locked(&space.state).dirs.len()
}

/// Whether the put directory holds the directory `ino` now (not let go of), asked without a
/// request, which would tell of it again.
pub(super) fn told(space: &PutSpace, ino: u64) -> bool {
    locked(&space.state).dirs.contains_key(&ino)
}

/// The line a sweep says of what changed since the sweep before: `went` is the directories let
/// go of idle, by the trim above the high mark and at the bound, and those told of again; `short`
/// the directories that may not go when the trim stayed above the low mark. The marks are 90 % and
/// 80 % of the bound `most`, rounded down.
pub(super) fn line(
    went: (u64, u64, u64, u64),
    forgotten: u64,
    (most, held, kept): (usize, usize, usize),
    short: Option<usize>,
) -> String {
    let (idle, trimmed, full, recalled) = went;
    let (high, low) = (most * 9 / 10, most * 8 / 10);
    let short = short.map_or_else(String::new, |stuck| {
        format!(", above its low mark as {stuck} it holds may not go")
    });
    format!(
        "tierstore fs: the put directory let go of {idle} directories the kernel holds and no \
         request named for the stage TTL, {trimmed} of the least recently named above its high \
         mark of {high} down to its low mark of {low}, and {full} at its bound of {most}, told of \
         {recalled} again that a request named, and forgot {forgotten} it had let go of, since \
         the last sweep: it holds {held}{short} and keeps {kept} let go of"
    )
}

/// The lines the sweeps said, of what changed among the directories (the line of `line`).
pub(super) fn said(lines: &testing::Warnings) -> Vec<String> {
    lines
        .text()
        .lines()
        .filter(|line| line.contains("the put directory let go of"))
        .map(str::to_owned)
        .collect()
}

/// Asserts that once jobs have looked up and finished more directories than the bound (each
/// committed a file, the name went past the committed TTL, and the kernel forgot nothing), the
/// directory of a new job is still found and takes a file: each sweep that finds the table above
/// its high mark (7 of 8) lets go of the least recently named directories that hold nothing down
/// to its low mark (6), so a job's two directories fit below the bound, the table stays within it,
/// nothing is refused, the node is shown the table at its bound with nothing refused, the resource
/// manager the record of the directories let go of (`let_go_record`) holding each, none refused,
/// and each sweep says how many it let go of.
#[test]
fn a_new_job_directory_is_found_after_the_bound_of_finished_ones_the_kernel_never_forgets() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = SpaceRig::new("put-dirs-never-forgotten");
    rig.space.bound_dirs(8);
    let space = &rig.space;
    for job in 0..32 {
        let path = format!("cas/b/build{job}/job{job}");
        let dir = walked(space, &path);
        let Ok(Some(dir)) = dir else {
            panic!("the directory of job {job}, {path}, is {dir:?}");
        };
        commit(space, dir, "out");
        rig.rig.clock.advance(COMMITTED_TTL_MS);
        space.sweep();
        assert!(
            space.store.find(&testing::dir(&path), "out").is_none(),
            "job {job}"
        );
        assert!(held(space) <= 8, "job {job}");
    }
    let dir = walk(space, "cas/b/build-new/job-new");
    commit(space, dir, "out");
    // `cas`, `cas/b`, then two directories for each of 33 jobs: 68 told of, 8 held, 60 let go.
    // The new job met no bound: its commit shows the node the table at 8, nothing refused.
    assert_eq!(held(space), 8);
    assert_eq!(shown(&rig), (8, 8, 0));
    assert_eq!(shown_let_go(&rig), (60, MOST_LET_GO as u64, 0));
    // From the third job on (30 of the 32 in the loop), each job's two directories take the table
    // to 8, above its high mark, and the sweep after it lets go of two, down to 6, and says so.
    let expected: Vec<String> = (1..=30)
        .map(|sweep| line((0, 2, 0, 0), 0, (8, 6, 2 * sweep), None))
        .collect();
    assert_eq!(said(&lines), expected);
}

/// Asserts that the directories let go of are shown once, as the record's resource row, and
/// never as a refusal: after 32 jobs past a bound of 8 have had 60 directories let go of (as in
/// the test above), the node shows no `put_dirs_let_go` holder row, whose `refused_total` counted
/// every directory let go of though none was refused, while the process's resource manager shows
/// the 60 the record holds of `let_go_record` against its bound, and no refusal of it. The
/// directories the kernel is told of keep their row (`put_dirs`), at the bound and with nothing
/// refused.
#[test]
fn put_dirs_let_go_is_no_longer_reported_as_refused() {
    let rig = SpaceRig::new("put-dirs-let-go-row");
    let limits = tierstore_limits::Manager::unlimited();
    rig.space.report_to(&limits);
    rig.space.bound_dirs(8);
    let space = &rig.space;
    for job in 0..32 {
        let dir = walk(space, &format!("cas/b/build{job}/job{job}"));
        commit(space, dir, "out");
        rig.rig.clock.advance(COMMITTED_TTL_MS);
        space.sweep();
    }
    let dir = walk(space, "cas/b/build-new/job-new");
    commit(space, dir, "out");
    let text = rig.puts.metrics();
    assert!(!text.contains("holder=\"put_dirs_let_go\""), "{text}");
    assert_eq!(shown(&rig), (8, 8, 0));
    let row = limits.row(tierstore_limits::Resource::LetGoRecord);
    assert_eq!(
        (row.held, row.budget, row.refusals),
        (60, MOST_LET_GO as u64, 0)
    );
}

/// Asserts that a running job's directory, held by the kernel (the root of its bind mount) with no
/// name in it, let go of at the bound as the least recently named (with `n1`, of the room-making's
/// batch) and still let go of after a sweep past the stage TTL (which lets go of `n2`), is
/// answered by its number as if it had never gone: its attributes, a create in it and the commit
/// of the file. And that the record of the directories let go of
/// forgets one 48 hours after it was let go of, after which a request by its number alone is
/// `ESTALE` and a lookup of its path tells of it again under the number it had.
#[test]
fn a_running_jobs_directory_let_go_of_is_still_served_by_its_number() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = SpaceRig::new("put-dirs-running-job");
    rig.space.bound_dirs(4);
    let space = &rig.space;
    let job = walk(space, "cas/b/job");
    let _ = walk(space, "cas/b/n1");
    let n2 = walk(space, "cas/b/n2");
    assert!(!told(space, job));
    rig.rig.clock.advance(STAGE_TTL_MS);
    space.sweep();
    assert!(!told(space, job));
    assert!(!told(space, n2));
    let attr = space.getattr(job).unwrap();
    assert!(attr.dir);
    assert_eq!(attr.ino, job);
    assert!(told(space, job));
    commit(space, job, "out");
    assert!(!space.lookup(job, "out").unwrap().unwrap().dir);
    // 48 hours on, the name is gone and `job` is let go of again, and the record forgets `n1` and
    // `n2`: `job` is still served by its number, `n2` is `ESTALE` by number and found by path.
    rig.rig.clock.advance(LET_GO_KEPT);
    space.sweep();
    assert!(!told(space, job));
    assert!(space.getattr(job).unwrap().dir);
    assert_eq!(space.getattr(n2), Err(Errno::STALE));
    let b = walk(space, "cas/b");
    assert_eq!(
        space.lookup(b, "n2").unwrap().map(|attr| attr.ino),
        Some(n2)
    );
    assert_eq!(
        said(&lines),
        [
            line((1, 0, 2, 0), 0, (4, 2, 3), None),
            line((1, 0, 0, 1), 2, (4, 2, 1), None)
        ]
    );
}

/// Asserts that a directory let go of at the bound is told of again as it was by a request by its
/// number (a create in it works); that the lookups the kernel holds are kept, so the kernel's
/// FORGET of them lets it go (and only then is it `ESTALE`); that a lookup of a path let go of
/// tells of it again under the number it had and counts one more lookup; and that a FORGET of a
/// directory while it is let go of is counted in the record, which then forgets it and keeps the
/// others.
#[test]
fn a_directory_let_go_of_is_told_of_again_as_it_was_by_number_or_by_path() {
    let rig = SpaceRig::new("put-dirs-found-again");
    rig.space.bound_dirs(4);
    let space = &rig.space;
    let old = walk(space, "cas/b/old");
    let b = walk(space, "cas/b");
    let one = walk(space, "cas/b/one");
    let two = walk(space, "cas/b/two");
    // `two` at the bound lets go of `old` and, of the room-making's batch, `one`.
    assert_eq!(held(space), 3);
    assert!(!told(space, old) && !told(space, one));
    assert!(space.getattr(old).unwrap().dir);
    let (_, fh) = space.create(old, "x.part").unwrap();
    space.release(fh);
    assert_eq!(held(space), 4);
    space.unlink(old, "x.part").unwrap();
    space.forget(old, 1);
    assert_eq!(space.getattr(old), Err(Errno::STALE));
    let again = space.lookup(b, "one").unwrap().unwrap();
    assert_eq!(again.ino, one);
    assert_eq!(again.ino, dir_ino("cas/b/one"));
    space.forget(one, 1);
    assert!(space.getattr(one).is_ok());
    space.forget(one, 1);
    assert_eq!(space.getattr(one), Err(Errno::STALE));
    let three = walk(space, "cas/b/three");
    let _ = walk(space, "cas/b/four");
    assert!(!told(space, two) && !told(space, three));
    assert_eq!(locked(&space.state).let_go.held(), 2);
    space.forget(two, 1);
    assert_eq!(space.getattr(two), Err(Errno::STALE));
    assert_eq!(locked(&space.state).let_go.held(), 1);
}

/// Asserts that a directory taken back from the record when none of the table's may go is told of
/// over the bound, rather than refused: the table and the record together stay within their two
/// bounds.
#[test]
fn a_directory_taken_back_when_nothing_may_go_is_told_of_over_the_bound() {
    let rig = SpaceRig::new("put-dirs-over");
    rig.space.bound_dirs(3);
    let space = &rig.space;
    let a = walk(space, "cas/b/a");
    let c = walk(space, "cas/b/c");
    let (_, fh) = space.create(c, "f.part").unwrap();
    space.release(fh);
    assert!(!told(space, a));
    assert!(space.getattr(a).unwrap().dir);
    assert_eq!(held(space), 4);
    assert!(told(space, c));
}

/// Asserts what the bound never lets go of: `cas` and `cas/b` (they lead to or are the prefix,
/// however long unused), and a directory with a name of the store at or below it (a staged file,
/// in it or in a directory below it); that when every directory is one of those, a lookup of a new
/// one is not there (`ENOENT`) and a `mkdir` `EDQUOT`, each counted; and that a directory whose name
/// is gone can go again.
#[test]
fn the_bound_keeps_the_prefix_and_what_holds_a_name_and_refuses_when_nothing_can_go() {
    let rig = SpaceRig::new("put-dirs-kept");
    rig.space.bound_dirs(5);
    let space = &rig.space;
    let job = walk(space, "cas/b/job");
    let (_, open) = space.create(job, "a.part").unwrap();
    let deep = walk(space, "cas/b/deep/er");
    let (_, fh) = space.create(deep, "d.part").unwrap();
    space.release(fh);
    assert_eq!(held(space), 5);
    // Every one of the five is kept: nothing can go.
    assert_eq!(space.lookup(walk(space, "cas/b"), "new"), Ok(None));
    assert_eq!(space.mkdir(walk(space, "cas/b"), "made"), Err(Errno::DQUOT));
    assert_eq!(held(space), 5);
    assert!(space.getattr(job).is_ok());
    assert!(space.getattr(deep).is_ok());
    assert!(space.getattr(dir_ino("cas/b/deep")).is_ok());
    assert_eq!(shown(&rig), (5, 5, 2));
    // The name below `cas/b/deep` goes: `deep` and `er` may go now, and `new` lets go of the
    // first and, of the room-making's batch, the other.
    space.unlink(deep, "d.part").unwrap();
    let new = walk(space, "cas/b/new");
    assert_eq!(held(space), 4);
    assert!(!told(space, dir_ino("cas/b/deep")) && !told(space, deep));
    // The node is told at that room-making: four held, the two refusals, and the two let go of in
    // the record (which the resource manager shows). A directory taken back below the bound tells
    // it nothing until its next report.
    assert_eq!(shown(&rig), (4, 5, 2));
    assert_eq!(shown_let_go(&rig), (2, MOST_LET_GO as u64, 0));
    assert!(space.getattr(new).unwrap().dir);
    assert!(space.getattr(deep).is_ok());
    assert!(space.getattr(job).is_ok());
    assert!(space.getattr(ino::PUT).is_ok());
    assert!(space.getattr(dir_ino("cas")).is_ok());
    space.release(open);
    assert_eq!(held(space), 5);
    assert_eq!(locked(&space.state).let_go.held(), 1);
}

/// Asserts that a directory `mkdir` made is let go of at the bound only when its answer stays the
/// same once let go: one in a directory that holds a file is kept, one in a directory that holds no
/// file goes; and that the record keeps that `mkdir` made it, so its next lookup is a directory
/// under the number it had even after the directory above it took a file.
#[test]
fn a_made_directory_goes_only_where_it_is_a_directory_without_being_made() {
    let rig = SpaceRig::new("put-dirs-made");
    rig.space.bound_dirs(6);
    let space = &rig.space;
    let job = walk(space, "cas/b/job");
    commit(space, job, "out");
    let sub = space.mkdir(job, "sub").unwrap().ino;
    let empty = walk(space, "cas/b/empty");
    let free = space.mkdir(empty, "free").unwrap().ino;
    assert_eq!(held(space), 6);
    // `job` holds a name, `sub` is in a directory that holds a file: `empty` and `free` may go,
    // `empty` first.
    let _ = walk(space, "cas/b/n1");
    let _ = walk(space, "cas/b/n2");
    assert_eq!(held(space), 6);
    assert!(!told(space, empty));
    assert!(!told(space, free));
    assert!(told(space, sub));
    assert_eq!(space.lookup(job, "sub").unwrap().map(|a| a.ino), Some(sub));
    let empty = walk(space, "cas/b/empty");
    commit(space, empty, "f");
    let again = space.lookup(empty, "free").unwrap().unwrap();
    assert!(again.dir);
    assert_eq!(again.ino, free);
    assert_eq!(space.mkdir(empty, "free"), Err(Errno::EXIST));
}

/// Asserts that a sweep lets go of the directories no request named for the stage TTL, and of no
/// other: not one named since, not one that holds a name, not `cas` or `cas/b`; that a request
/// by number keeps a directory as a lookup does; that a held put directory does not sweep; and that
/// the sweep says what it let go of, the node is shown the table going down and the directories let
/// go of, and a sweep that changes nothing says nothing.
#[test]
fn a_sweep_lets_go_of_the_directories_no_request_named_for_the_stage_ttl() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = SpaceRig::new("put-dirs-idle");
    let space = &rig.space;
    let idle = [walk(space, "cas/b/idle1"), walk(space, "cas/b/idle2")];
    let busy = walk(space, "cas/b/busy");
    let below = walk(space, "cas/b/busy/below");
    let asked = walk(space, "cas/b/asked");
    rig.rig.clock.advance(1);
    // A create touches `below`, not `busy`, which holds the file below it.
    let (_, open) = space.create(below, "a.part").unwrap();
    rig.rig.clock.advance(STAGE_TTL_MS - 2);
    let young = walk(space, "cas/b/young");
    assert!(space.getattr(asked).is_ok());
    space.sweep();
    assert_eq!(held(space), 8);
    rig.rig.clock.advance(1);
    space.hold(true);
    space.sweep();
    assert_eq!(held(space), 8);
    space.hold(false);
    space.sweep();
    for dir in idle {
        assert!(!told(space, dir));
    }
    for dir in [busy, below, asked, young, dir_ino("cas"), dir_ino("cas/b")] {
        assert!(space.getattr(dir).is_ok());
    }
    assert_eq!(shown(&rig), (6, 65_536, 0));
    assert_eq!(shown_let_go(&rig), (2, MOST_LET_GO as u64, 0));
    space.sweep();
    space.release(open);
    assert_eq!(said(&lines), [line((2, 0, 0, 0), 0, (65_536, 6, 2), None)]);
}
