//! The directories of the put directory that the kernel holds and never forgets. The kernel sends
//! a FORGET only when it evicts a directory, which a node with free memory may never do, so these
//! tests send none: the table of the directories the kernel was told of must still take every new
//! job's directory at its bound, let go only of directories whose answer does not change when it is
//! let go, find a directory it let go of again by its path, under the number it had, and let go of
//! the directories no request named for the stage TTL at a sweep. The bound is lowered through the
//! space, as the constant is too large to reach.

use rustix::io::Errno;
use tracing::Level;

use super::super::testing::{self, SpaceRig, logs};
use super::{PutSpace, dir_ino};
use crate::server::treefs::{ino, locked};

/// The stage TTL of a rig, in milliseconds (`testing::settings`).
const STAGE_TTL_MS: u64 = 43_200_000;

/// The committed TTL of a rig, in milliseconds (`testing::settings`).
const COMMITTED_TTL_MS: u64 = 600_000;

/// The inode number of the directory `path`, looked up from `put/` name by name, as the kernel
/// does: none when a name of it is not there.
fn walked(space: &PutSpace, path: &str) -> Result<Option<u64>, Errno> {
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
fn walk(space: &PutSpace, path: &str) -> u64 {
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
fn shown(rig: &SpaceRig) -> (u64, u64, u64) {
    super::bounds_tests::shown(rig, "put_dirs")
}

/// The directories the put directory holds now.
fn held(space: &PutSpace) -> usize {
    locked(&space.state).dirs.len()
}

/// Asserts that once jobs have looked up and finished more directories than the bound (each
/// committed a file, the name went past the committed TTL, and the kernel forgot nothing), the
/// directory of a new job is still found and takes a file: the bound lets go of the least recently
/// used directory that holds nothing, the table stays at the bound, the node is shown each
/// directory let go in `refused`, and each sweep says how many went at the bound.
#[test]
fn a_new_job_directory_is_found_after_the_bound_of_finished_ones_the_kernel_never_forgets() {
    let (_guard, lines) = logs(Level::INFO);
    let rig = SpaceRig::new("put-dirs-never-forgotten");
    locked(&rig.space.state).most_dirs = 8;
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
    assert_eq!(shown(&rig), (8, 8, 60));
    // From the fourth job on (29 of the 32 in the loop), each job's two directories let go of two
    // at the bound, and the
    // sweep after it says so; the new job's two are said at the next sweep.
    let said: Vec<String> = lines
        .text()
        .lines()
        .filter(|line| line.contains("directories"))
        .map(str::to_owned)
        .collect();
    let line = "tierstore fs: the put directory let go of 0 directories the kernel holds and no \
                request named for the stage TTL, and 2 at its bound of 8, since the last sweep: it \
                holds 8";
    assert_eq!(said, vec![line; 29]);
}

/// Asserts that a directory let go of at the bound is `ESTALE` to a request by its number (what
/// the kernel holds of it), as is a create in it; that a lookup of its path finds it again with the
/// number it had, after which those requests are answered again; and that the lookup counted on
/// it then is forgotten like any other.
#[test]
fn a_directory_let_go_of_is_found_again_by_its_path_with_the_number_it_had() {
    let rig = SpaceRig::new("put-dirs-found-again");
    locked(&rig.space.state).most_dirs = 4;
    let space = &rig.space;
    let old = walk(space, "cas/b/old");
    let b = walk(space, "cas/b");
    let _ = walk(space, "cas/b/one");
    let _ = walk(space, "cas/b/two");
    assert_eq!(held(space), 4);
    assert_eq!(space.getattr(old), Err(Errno::STALE));
    assert_eq!(space.create(old, "x.part").map(|_| ()), Err(Errno::STALE));
    assert_eq!(space.lookup(old, "x.part"), Err(Errno::STALE));
    let again = space.lookup(b, "old").unwrap().unwrap();
    assert_eq!(again.ino, old);
    assert_eq!(again.ino, dir_ino("cas/b/old"));
    assert!(space.getattr(old).unwrap().dir);
    let (_, fh) = space.create(old, "x.part").unwrap();
    space.release(fh);
    assert_eq!(held(space), 4);
    // `one` went for `old`, and `old` holds a file now; a forget of the one lookup counted since
    // lets it go.
    assert_eq!(space.getattr(dir_ino("cas/b/one")), Err(Errno::STALE));
    space.unlink(old, "x.part").unwrap();
    space.forget(old, 1);
    assert_eq!(space.getattr(old), Err(Errno::STALE));
    assert_eq!(held(space), 3);
}

/// Asserts what the bound never lets go of: `cas` and `cas/b` (they lead to or are the prefix,
/// however long unused), and a directory with a name of the store at or below it (a staged file,
/// in it or in a directory below it); that when every directory is one of those, a lookup of a new
/// one is not there (`ENOENT`) and a `mkdir` `EDQUOT`, each counted with the directories let go;
/// and that a directory whose name is gone can go again.
#[test]
fn the_bound_keeps_the_prefix_and_what_holds_a_name_and_refuses_when_nothing_can_go() {
    let rig = SpaceRig::new("put-dirs-kept");
    locked(&rig.space.state).most_dirs = 5;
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
    // The name below `cas/b/deep` goes: `deep` and `er` may go now, the least recently used
    // first.
    space.unlink(deep, "d.part").unwrap();
    let new = walk(space, "cas/b/new");
    assert_eq!(held(space), 5);
    assert!(space.getattr(new).unwrap().dir);
    assert_eq!(space.getattr(dir_ino("cas/b/deep")), Err(Errno::STALE));
    assert!(space.getattr(deep).is_ok());
    assert!(space.getattr(job).is_ok());
    assert!(space.getattr(ino::PUT).is_ok());
    assert!(space.getattr(dir_ino("cas")).is_ok());
    space.release(open);
    assert_eq!(shown(&rig), (5, 5, 3));
}

/// Asserts that a directory `mkdir` made is let go of at the bound only when its answer stays the
/// same once let go: one in a directory that holds a file is kept (let go of, a lookup of it
/// would be the name of a commit, not there), one in a directory that holds no file goes and is a
/// directory again at its next lookup.
#[test]
fn a_made_directory_goes_only_where_it_is_a_directory_without_being_made() {
    let rig = SpaceRig::new("put-dirs-made");
    locked(&rig.space.state).most_dirs = 6;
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
    assert_eq!(space.getattr(empty), Err(Errno::STALE));
    assert_eq!(space.getattr(free), Err(Errno::STALE));
    assert_eq!(space.lookup(job, "sub").unwrap().map(|a| a.ino), Some(sub));
    let empty = walk(space, "cas/b/empty");
    let again = space.lookup(empty, "free").unwrap().unwrap();
    assert!(again.dir);
    assert_eq!(again.ino, free);
}

/// Asserts that a sweep lets go of the directories no request named for the stage TTL, and of no
/// other: not one named since, not one that holds a name, not `cas` or `cas/b`; that a request
/// by number keeps a directory as a lookup does; that a held put directory does not sweep; and that
/// the sweep says what it let go of, the node is shown the table going down, and a sweep that lets
/// go of nothing says nothing.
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
        assert_eq!(space.getattr(dir), Err(Errno::STALE));
    }
    for dir in [busy, below, asked, young, dir_ino("cas"), dir_ino("cas/b")] {
        assert!(space.getattr(dir).is_ok());
    }
    assert_eq!(shown(&rig), (6, 65_536, 2));
    space.sweep();
    space.release(open);
    let said: Vec<String> = lines
        .text()
        .lines()
        .filter(|line| line.contains("directories"))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        said,
        [
            "tierstore fs: the put directory let go of 2 directories the kernel holds and no request \
             named for the stage TTL, and 0 at its bound of 65536, since the last sweep: it holds 6"
        ]
    );
}
