//! The bounds of the put directory's namespace: the entries a listing call gives, the directories
//! the kernel is told of, and what the staged files and committed names tell the node. The bounds
//! are lowered through the space, as the constants are too large to reach.

use rustix::io::Errno;
use tierstore_limits::{Manager, Resource};

use super::super::bounds::{Gauge, Listings};
use super::super::testing::{MOUNT, Rig, SpaceRig};
use super::{PutItem, PutSpace};
use crate::server::treefs::ino;
use crate::server::treefs::locked;

/// The inode number of the directory `path`, looked up from `put/` name by name, as the kernel
/// does.
fn walk(space: &PutSpace, path: &str) -> u64 {
    let mut ino = ino::PUT;
    for name in path.split('/') {
        let attr = space.lookup(ino, name).unwrap().unwrap();
        assert!(attr.dir, "{name} of {path} is a directory");
        ino = attr.ino;
    }
    ino
}

/// The entries one call of `readdir` gives of `ino` from `offset`: each with the position after it.
fn listed(space: &PutSpace, ino: u64, offset: u64) -> Vec<(u64, String)> {
    let mut names = Vec::new();
    space
        .readdir(ino, offset, &mut |next, item: PutItem| {
            names.push((next, item.name));
            true
        })
        .unwrap();
    names
}

/// The pages of a listing of `ino`: each call from the last position of the one before, until one
/// gives nothing.
fn pages(space: &PutSpace, ino: u64) -> Vec<Vec<(u64, String)>> {
    let mut pages = Vec::new();
    let mut offset = 0;
    loop {
        let page = listed(space, ino, offset);
        let Some(last) = page.last() else {
            return pages;
        };
        offset = last.0;
        pages.push(page);
    }
}

/// The held, limit and refused values the node shows of `holder`.
pub(super) fn shown(rig: &SpaceRig, holder: &str) -> (u64, u64, u64) {
    let text = rig.puts.metrics();
    let value = |family: &str| -> u64 {
        let prefix = format!("{family}{{mount=\"{MOUNT}\",holder=\"{holder}\"}} ");
        let line = text.lines().find_map(|line| line.strip_prefix(&prefix));
        line.unwrap_or_else(|| panic!("no {prefix}"))
            .parse()
            .unwrap()
    };
    (
        value("tierstore_fs_holder_held"),
        value("tierstore_fs_holder_limit"),
        value("tierstore_fs_holder_refused_total"),
    )
}

/// Asserts that a listing call gives at most its limit of entries, `.` and `..` included, and ends
/// as a page that is not the end; that the calls that follow from the last position give every
/// name exactly once, in order, with `.` and `..` only at the start; that a directory of just
/// under, at and over the page has the pages it should; that a sink that refuses ends a call, and
/// that the node is told the most one call gave, the limit and the calls that stopped at it.
#[test]
fn a_listing_gives_at_most_the_limit_a_call_and_every_name_once_across_calls() {
    assert_eq!(
        Listings::new().gauge(),
        Gauge {
            held: 0,
            limit: 4096,
            refused: 0
        }
    );
    let rig = SpaceRig::new("put-readdir-pages");
    rig.space.listings.set_limit(5);
    let space = &rig.space;
    let shapes = [
        (0_usize, vec![2_usize]),
        (3, vec![5]),
        (4, vec![5, 1]),
        (12, vec![5, 5, 4]),
    ];
    for (count, sizes) in shapes {
        let dir = walk(space, &format!("cas/b/c{count}"));
        for index in 0..count {
            let (_, fh) = space.create(dir, &format!("n{index:02}.part")).unwrap();
            space.release(fh);
        }
        let pages = pages(space, dir);
        let given: Vec<usize> = pages.iter().map(Vec::len).collect();
        assert_eq!(given, sizes, "{count} names");
        let names = [".".to_owned(), "..".to_owned()]
            .into_iter()
            .chain((0..count).map(|index| format!("n{index:02}.part")));
        let expected: Vec<(u64, String)> = (1..).zip(names).collect();
        assert_eq!(pages.concat(), expected, "{count} names");
    }
    let dir = walk(space, "cas/b/c12");
    let mut seen = Vec::new();
    space
        .readdir(dir, 0, &mut |next, item| {
            seen.push((next, item.name));
            seen.len() < 3
        })
        .unwrap();
    assert_eq!(
        seen,
        [
            (1, ".".to_owned()),
            (2, "..".to_owned()),
            (3, "n00.part".to_owned())
        ]
    );
    for (stop, expected) in [
        (1_usize, vec![(1, ".".to_owned())]),
        (2, vec![(1, ".".to_owned()), (2, "..".to_owned())]),
    ] {
        let mut given = Vec::new();
        space
            .readdir(dir, 0, &mut |next, item| {
                given.push((next, item.name));
                given.len() < stop
            })
            .unwrap();
        assert_eq!(given, expected, "a sink that refuses the entry {stop}");
    }
    assert_eq!(
        listed(space, dir, 12)
            .into_iter()
            .map(|(next, _)| next)
            .collect::<Vec<_>>(),
        [13, 14]
    );
    // Cut at the limit: the first page of 4 names and the first two of 12. The page of 3 names
    // ends the directory exactly at the limit and is not counted as cut.
    assert_eq!(shown(&rig, "put_readdir_items"), (5, 5, 3));
}

/// Asserts that the kernel is told of at most the limit of directories: when none of them may be
/// let go of (`cas`, `cas/b`, and directories that hold a staged file), a lookup of a new one past
/// it is not there (`ENOENT`) and a `mkdir` of one is `EDQUOT`, both counted; one already told of is
/// still found (and its lookup counted); and a directory the kernel forgets makes room for a new
/// one.
#[test]
fn directories_told_of_stay_at_the_limit_and_a_forgotten_one_makes_room() {
    let rig = SpaceRig::new("put-most-dirs");
    rig.space.bound_dirs(3);
    let space = &rig.space;
    let cas = space.lookup(ino::PUT, "cas").unwrap().unwrap();
    let prefix = space.lookup(cas.ino, "b").unwrap().unwrap();
    let first = space.lookup(prefix.ino, "x1").unwrap().unwrap();
    let (_, fh) = space.create(first.ino, "f.part").unwrap();
    space.release(fh);
    assert_eq!(locked(&space.state).dirs.len(), 3);
    assert_eq!(space.lookup(prefix.ino, "x2"), Ok(None));
    assert_eq!(space.mkdir(prefix.ino, "y"), Err(Errno::DQUOT));
    assert_eq!(locked(&space.state).dirs.len(), 3);
    assert_eq!(space.lookup(prefix.ino, "x1"), Ok(Some(first)));
    assert_eq!(space.lookup(cas.ino, "b"), Ok(Some(prefix)));
    assert_eq!(locked(&space.state).dirs.len(), 3);
    assert_eq!(shown(&rig, "put_dirs"), (3, 3, 2));
    space.forget(first.ino, 1);
    assert_eq!(space.lookup(prefix.ino, "x2"), Ok(None));
    space.forget(first.ino, 1);
    let second = space.lookup(prefix.ino, "x2").unwrap().unwrap();
    let (_, fh) = space.create(second.ino, "g.part").unwrap();
    space.release(fh);
    assert_eq!(space.mkdir(prefix.ino, "y"), Err(Errno::DQUOT));
    assert_eq!(locked(&space.state).dirs.len(), 3);
    space.forget(second.ino, 1);
    let made = space.mkdir(prefix.ino, "y").unwrap();
    assert!(made.dir);
    assert_eq!(locked(&space.state).dirs.len(), 3);
    assert_eq!(shown(&rig, "put_dirs"), (3, 3, 4));
}

/// Asserts that the node is told what the store holds: the staged files and the committed names
/// with their budgets, the creates refused past the staged budget (`EDQUOT`, nothing made) and the
/// names evicted past the committed budget (a commit is never refused, and the oldest name is then
/// not there), and that a sweep brings the gauges to what the store holds, the committed names
/// from above 90% of their budget down to 80%.
#[test]
fn the_node_is_told_the_staged_files_and_committed_names_the_store_holds() {
    let rig = SpaceRig::new("put-store-gauges");
    for resource in [Resource::StagedFiles, Resource::CommittedNames] {
        rig.space.store.limits.set_budget(resource, 2);
    }
    let space = &rig.space;
    let dir = walk(space, "cas/b/build/nonce");
    let mut open = Vec::new();
    for name in ["a.part", "b.part"] {
        let (attr, fh) = space.create(dir, name).unwrap();
        assert_eq!(space.write((attr.ino, fh), 0, b"x"), Ok(1));
        open.push((attr.ino, fh));
    }
    assert_eq!(space.create(dir, "c.part").map(|_| ()), Err(Errno::DQUOT));
    assert_eq!(space.lookup(dir, "c.part"), Ok(None));
    assert_eq!(shown(&rig, "put_staged"), (2, 2, 1));
    for (_, fh) in open {
        space.release(fh);
    }
    space.unlink(dir, "b.part").unwrap();
    space.sweep();
    assert_eq!(shown(&rig, "put_staged"), (1, 2, 1));
    assert_eq!(shown(&rig, "put_committed"), (0, 2, 0));
    for name in ["c", "d", "e"] {
        let part = format!("{name}.part");
        let (attr, fh) = space.create(dir, &part).unwrap();
        assert_eq!(space.write((attr.ino, fh), 0, name.as_bytes()), Ok(1));
        space.release(fh);
        space.rename((dir, &part), (dir, name), false).unwrap();
    }
    assert_eq!(shown(&rig, "put_committed"), (2, 2, 1));
    assert_eq!(shown(&rig, "put_staged"), (1, 2, 1));
    assert_eq!(space.lookup(dir, "c"), Ok(None));
    assert!(space.lookup(dir, "d").unwrap().is_some());
    assert!(space.lookup(dir, "e").unwrap().is_some());
    space.sweep();
    assert_eq!(shown(&rig, "put_committed"), (1, 2, 2));
    assert_eq!(space.lookup(dir, "d"), Ok(None));
    assert!(space.lookup(dir, "e").unwrap().is_some());
    assert_eq!(shown(&rig, "put_dirs"), (4, 65_536, 0));
}

/// Asserts that the put directory's bound of directories is the one the process derived at start
/// (a stand-in of 3, from the memory), carried to it by its store's manager
/// (`store_limits::for_process`): the budget of the space's manager with its source, the limit the
/// node is shown, and the bound a lookup and a `mkdir` of a new directory meet when none of the
/// three told of may go (`cas`, `cas/b` and one that holds a staged file), answered and counted as
/// at any bound. Catches a put directory bounded by a constant of the release whatever the
/// process's memory and descriptors.
#[test]
fn the_put_directory_is_bounded_at_the_directories_the_process_derived() {
    let mut store = Rig::new("put-dirs-derived");
    store.process = Some(
        Manager::builder()
            .budget(Resource::PutDirs, 3, "memory")
            .build(),
    );
    let rig = SpaceRig::of(store, 1, false);
    let space = &rig.space;
    let row = space.dirs_row();
    assert_eq!((row.budget, row.source.as_str()), (3, "memory"));
    let first = walk(space, "cas/b/x1");
    let (_, fh) = space.create(first, "f.part").unwrap();
    space.release(fh);
    let prefix = walk(space, "cas/b");
    assert_eq!(space.lookup(prefix, "x2"), Ok(None));
    assert_eq!(space.mkdir(prefix, "y"), Err(Errno::DQUOT));
    assert_eq!(locked(&space.state).dirs.len(), 3);
    assert_eq!(shown(&rig, "put_dirs"), (3, 3, 2));
}
