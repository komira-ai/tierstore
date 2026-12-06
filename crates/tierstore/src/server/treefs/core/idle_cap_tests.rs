//! The bound on the trees in memory that no request holds, end to end through the core: the idle
//! trees, those that only a lookup attached included, leave oldest first when they hold more heap
//! bytes than the bound, at the sweep and after a read, a tree a request holds never leaves for it,
//! and the node is told the idle bytes and the trees taken out. The use stamps are set by the
//! tests, so that they never tie.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::Looked;
use super::{Core, RECENT_MS};
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Rig, file, sample};

/// A rig with `count` trees, numbered from 1, each attached by a lookup with one lookup of its
/// root counted, so that it stays in memory when its attachment ends. Tree `n` was last named at
/// `n * 10`, so the tree numbered 1 is the oldest.
fn attached(name: &str, count: u64) -> Rig {
    let rig = Rig::new(name, sample());
    let core = &rig.core;
    for number in 1..=count {
        let digest = {
            let content = format!("tree {number}");
            let mut built = rig.upstream.built.lock().unwrap();
            built.add_tree(vec![("f", file(content.as_bytes()))])
        };
        assert_eq!(rig.attach(&digest), number);
        core.count(ino::of(number, 0));
        stamp(core, number, number * 10);
    }
    assert_eq!(core.trees_in_memory(), usize::try_from(count).unwrap());
    // The window in which a tree just named is kept has passed for every tree.
    rig.clock.advance(Duration::from_millis(RECENT_MS + 1_000));
    rig
}

/// Says the tree `number` was last named at `used`.
fn stamp(core: &Core, number: u64, used: u64) {
    core.trees
        .get(number)
        .unwrap()
        .used
        .store(used, Ordering::Release);
}

/// The heap bytes of the tree `number`, which must be in memory.
fn heap_of(core: &Core, number: u64) -> u64 {
    core.trees.get(number).unwrap().tree.heap_bytes()
}

/// The numbers of the trees in memory, in order.
fn in_memory(core: &Core) -> Vec<u64> {
    let mut numbers: Vec<u64> = core.trees.all().iter().map(|(number, _)| *number).collect();
    numbers.sort_unstable();
    numbers
}

/// Asserts that the sweep, with six idle trees holding more than the bound, takes out the trees
/// named longest ago until the rest fit, keeps the newest, counts those it took out, and takes none
/// when the bound is not passed.
#[test]
fn the_sweep_takes_the_idle_trees_named_longest_ago_until_the_rest_fit() {
    let rig = attached("tfs-idle-cap-sweep", 6);
    let core = &rig.core;
    for number in 1..=6 {
        core.detach_tree(number);
    }
    assert_eq!(in_memory(core), [1, 2, 3, 4, 5, 6]);
    let newest: u64 = (4..=6).map(|number| heap_of(core, number)).sum();
    core.trees.set_idle_cap(newest);
    assert_eq!(core.drop_idle(u64::MAX), 3);
    assert_eq!(in_memory(core), [4, 5, 6]);
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 3);
    assert!(core.tree_memory().idle <= newest);
    assert_eq!(core.drop_idle(u64::MAX), 0);
    assert_eq!(in_memory(core), [4, 5, 6]);
}

/// Asserts that a tree a request holds is never taken out for the bound, even at a bound of zero,
/// that the others are, and that a read of a tree that was taken out is admitted and answered.
#[test]
fn a_tree_in_use_stays_and_a_read_is_admitted() {
    let rig = attached("tfs-idle-cap-held", 4);
    let core = &rig.core;
    for number in 1..=4 {
        core.detach_tree(number);
    }
    let held = core.tree(3).unwrap();
    core.trees.set_idle_cap(0);
    assert_eq!(core.trim_idle(), 3);
    assert_eq!(in_memory(core), [3]);
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 3);
    let again = core.tree(2).unwrap();
    assert_eq!(in_memory(core), [2, 3]);
    drop((held, again));
    rig.clock.advance(Duration::from_millis(RECENT_MS + 1_000));
    assert_eq!(core.trim_idle(), 2);
    assert_eq!(in_memory(core), Vec::<u64>::new());
}

/// Asserts that the read of a tree that is not in memory takes out the idle trees over the bound
/// and keeps the tree it read, which it holds.
#[test]
fn a_read_of_a_tree_takes_out_the_idle_trees_over_the_bound() {
    let rig = attached("tfs-idle-cap-read", 5);
    let core = &rig.core;
    for number in 1..=5 {
        core.detach_tree(number);
    }
    core.forget(ino::of(5, 0), 1);
    assert_eq!(in_memory(core), [1, 2, 3, 4]);
    core.trees.set_idle_cap(0);
    let read = core.tree(5).unwrap();
    assert_eq!(in_memory(core), [5]);
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 4);
    drop(read);
}

/// Asserts that the node's metrics say the idle bytes against the bound and the trees taken out of
/// memory for it.
#[test]
fn the_node_is_told_the_idle_bytes_and_the_trees_taken_out() {
    let rig = attached("tfs-idle-cap-gauge", 3);
    let core = &rig.core;
    for number in 1..=3 {
        core.detach_tree(number);
    }
    let newest = heap_of(core, 3);
    core.trees.set_idle_cap(newest);
    assert_eq!(core.trim_idle(), 2);
    core.report_tree_memory();
    let text = rig.node.metrics();
    let line = |name: &str, holder: &str| -> String {
        let want = format!("{name}{{mount=\"mount-1\",holder=\"{holder}\"}} ");
        text.lines()
            .find_map(|line| line.strip_prefix(&want))
            .unwrap_or_else(|| panic!("no line {want}"))
            .to_owned()
    };
    assert_eq!(
        line("tierstore_fs_holder_held", "idle_tree_bytes"),
        newest.to_string()
    );
    assert_eq!(
        line("tierstore_fs_holder_limit", "idle_tree_bytes"),
        newest.to_string()
    );
    assert_eq!(
        line("tierstore_fs_holder_refused_total", "idle_tree_bytes"),
        "2"
    );
}

/// Asserts that an idle tree named within the recent window is not taken out for the bound, even at
/// a bound of zero, and is taken out once the window has passed with no request naming it again.
#[test]
fn a_tree_named_within_the_recent_window_is_not_taken_out_for_the_bound() {
    let rig = attached("tfs-idle-cap-recent", 2);
    let core = &rig.core;
    for number in 1..=2 {
        core.detach_tree(number);
    }
    stamp(core, 2, core.now());
    core.trees.set_idle_cap(0);
    assert_eq!(core.drop_idle(u64::MAX), 1);
    assert_eq!(in_memory(core), [2]);
    rig.clock.advance(Duration::from_millis(RECENT_MS));
    assert_eq!(core.drop_idle(u64::MAX), 1);
    assert_eq!(in_memory(core), Vec::<u64>::new());
}

/// Asserts that the bound takes out only a tree it marks itself and finds in the map: of three idle
/// trees as the trim found them, one a sweep marked as removed meanwhile is passed over (the sweep
/// takes it out), and one that left the map and was put back unmarked meanwhile is not taken out a
/// second time; the third is taken out, and is the only one the trim gives to be freed.
#[test]
fn a_tree_another_sweep_marked_or_took_out_meanwhile_is_left_to_it() {
    let rig = attached("tfs-idle-cap-raced", 3);
    let core = &rig.core;
    for number in 1..=3 {
        core.detach_tree(number);
    }
    let all = core.trees.all();
    let of = |wanted: u64| &all.iter().find(|(number, _)| *number == wanted).unwrap().1;
    assert!(of(1).lookups.remove());
    assert!(of(2).lookups.remove());
    drop(core.trees.take_out(2, of(2)).unwrap());
    of(2).lookups.raise_and_keep();
    let gone = {
        let lifecycle = super::locked(&core.lifecycle);
        core.trim_under(&lifecycle, &all, 0, None)
    };
    assert_eq!(gone.gone.len(), 1);
    assert_eq!(in_memory(core), [1]);
    assert_eq!(core.finish_trim(gone), 1);
}

/// The digest of a tree of one file, new to the rig's upstream.
fn new_tree(rig: &Rig, content: &str) -> String {
    let mut built = rig.upstream.built.lock().unwrap();
    built.add_tree(vec![("f", file(content.as_bytes()))])
}

/// The inode number of the root of the tree `digest` as a lookup of it answers, its lookup counted:
/// the lookup attaches the tree with no run, as a lookup of a placement's tree at its fs location
/// does (`Core::lookup_digest`, the lookup of `trees/<digest>` of a release before this one, kept
/// for the tests of the core).
fn looked_up_ino(core: &Core, digest: &str) -> u64 {
    match core.lookup_digest(digest).unwrap() {
        Looked::Found(entry) => entry.attr.ino,
        other => panic!("{digest}: {other:?}"),
    }
}

/// A rig with `count` trees, numbered from 1, each looked up by its digest, so that a lookup alone
/// attaches it, and named at `n * 10` for the tree numbered `n`; their digests. The window in which
/// a tree just named is kept has passed for every tree.
fn looked_up(name: &str, count: u64) -> (Rig, Vec<String>) {
    let rig = Rig::new(name, sample());
    let digests: Vec<String> = (1..=count)
        .map(|number| {
            let digest = new_tree(&rig, &format!("tree {number}"));
            assert_eq!(looked_up_ino(&rig.core, &digest), ino::of(number, 0));
            stamp(&rig.core, number, number * 10);
            digest
        })
        .collect();
    assert_eq!(rig.core.implicit(), (1..=count).collect::<Vec<u64>>());
    rig.clock.advance(Duration::from_millis(RECENT_MS + 1_000));
    (rig, digests)
}

/// The value of the holder family `name` of `holder` on the node's `/metricz`.
fn holder_line(rig: &Rig, name: &str, holder: &str) -> String {
    let want = format!("{name}{{mount=\"mount-1\",holder=\"{holder}\"}} ");
    rig.node
        .metrics()
        .lines()
        .find_map(|line| line.strip_prefix(&want).map(str::to_owned))
        .unwrap_or_else(|| panic!("no line {want}"))
}

/// Asserts that trees only lookups attached count in the bound and leave oldest first: six looked
/// up, a bound that holds the newest three, the three named longest ago leave with their implicit
/// attachments and are counted, the newest three keep theirs, and a lookup of a tree that left
/// reads and attaches it again under its number.
#[test]
fn the_trees_a_lookup_attached_leave_oldest_first_under_the_bound() {
    let (rig, digests) = looked_up("tfs-idle-cap-implicit", 6);
    let core = &rig.core;
    let newest: u64 = (4..=6).map(|number| heap_of(core, number)).sum();
    let all: u64 = (1..=6).map(|number| heap_of(core, number)).sum();
    assert_eq!(core.tree_memory().implicit, all);
    assert_eq!(core.tree_memory().idle, all);
    core.trees.set_idle_cap(newest);
    assert_eq!(core.drop_idle(u64::MAX), 3);
    assert_eq!(in_memory(core), [4, 5, 6]);
    assert_eq!(core.implicit(), [4, 5, 6]);
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 3);
    assert_eq!(
        core.trees.counts.implicit_evicted.load(Ordering::Acquire),
        3
    );
    assert_eq!(core.tree_memory().idle, newest);
    assert_eq!(core.tree_memory().implicit, newest);
    assert_eq!(core.drop_idle(u64::MAX), 0);
    // The tree numbered 1 is read and attached again, and is kept: it was just named.
    assert_eq!(looked_up_ino(core, &digests[0]), ino::of(1, 0));
    assert_eq!(in_memory(core), [1, 4, 5, 6]);
    assert_eq!(core.implicit(), [1, 4, 5, 6]);
    // Over the bound by that tree, the trim takes the older ones and leaves it, which is recent.
    let _ = core.trim_idle();
    assert!(in_memory(core).contains(&1));
    assert!(core.implicit().contains(&1));
}

/// Asserts that, at a bound of zero, a tree a request holds and a tree named within the recent
/// window keep their place (and their attachment), and that the others leave; and that each leaves
/// once the request is done and the window has passed.
#[test]
fn a_held_tree_and_a_recent_one_stay_among_the_trees_a_lookup_attached() {
    let (rig, _) = looked_up("tfs-idle-cap-implicit-stay", 4);
    let core = &rig.core;
    stamp(core, 1, core.now());
    let held = core.tree(2).unwrap();
    stamp(core, 2, 20);
    core.trees.set_idle_cap(0);
    assert_eq!(core.trim_idle(), 2);
    assert_eq!(in_memory(core), [1, 2]);
    assert_eq!(core.implicit(), [1, 2]);
    drop(held);
    rig.clock.advance(Duration::from_millis(RECENT_MS + 1_000));
    assert_eq!(core.trim_idle(), 2);
    assert_eq!(in_memory(core), Vec::<u64>::new());
    assert!(core.implicit().is_empty());
}

/// Asserts that a read of a tree takes out the trees a lookup attached when they are over the
/// bound, and keeps the tree it read.
#[test]
fn a_read_takes_out_the_trees_a_lookup_attached_over_the_bound() {
    let (rig, _) = looked_up("tfs-idle-cap-implicit-read", 4);
    let core = &rig.core;
    let digest = new_tree(&rig, "tree 5");
    assert_eq!(looked_up_ino(core, &digest), ino::of(5, 0));
    core.detach_tree(5);
    core.forget(ino::of(5, 0), 1);
    assert_eq!(in_memory(core), [1, 2, 3, 4]);
    core.trees.set_idle_cap(0);
    let read = core.tree(5).unwrap();
    assert_eq!(in_memory(core), [5]);
    assert!(core.implicit().is_empty());
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 4);
    assert_eq!(
        core.trees.counts.implicit_evicted.load(Ordering::Acquire),
        4
    );
    drop(read);
}

/// Asserts that no tree a lookup attached is taken out while a successor takes over (its attachments
/// are the successor's to end), and that the trees are taken out once the hand-over is off.
#[test]
fn no_tree_a_lookup_attached_is_taken_out_while_a_successor_takes_over() {
    let (rig, _) = looked_up("tfs-idle-cap-implicit-held", 3);
    let core = &rig.core;
    core.trees.set_idle_cap(0);
    core.hold(true);
    assert_eq!(core.trim_idle(), 0);
    assert_eq!(in_memory(core), [1, 2, 3]);
    assert_eq!(core.implicit(), [1, 2, 3]);
    core.hold(false);
    assert_eq!(core.trim_idle(), 3);
    assert!(core.implicit().is_empty());
}

/// Asserts that the node is told the bytes of the trees a lookup attached, the trees taken out of
/// them, the trees in memory and their bytes.
#[test]
fn the_node_is_told_the_bytes_of_the_trees_a_lookup_attached_and_the_trees_in_memory() {
    let (rig, _) = looked_up("tfs-idle-cap-implicit-gauge", 3);
    let core = &rig.core;
    core.trees.set_idle_cap(heap_of(core, 3));
    assert_eq!(core.trim_idle(), 2);
    core.report_tree_memory();
    let newest = heap_of(core, 3).to_string();
    let family = "tierstore_fs_holder_held";
    assert_eq!(holder_line(&rig, family, "implicit_tree_bytes"), newest);
    assert_eq!(holder_line(&rig, family, "idle_tree_bytes"), newest);
    assert_eq!(holder_line(&rig, family, "tree_heap_bytes"), newest);
    assert_eq!(holder_line(&rig, family, "trees_in_memory"), "1");
    let limit = "tierstore_fs_holder_limit";
    assert_eq!(holder_line(&rig, limit, "implicit_tree_bytes"), newest);
    assert_eq!(holder_line(&rig, limit, "trees_in_memory"), "0");
    let refused = "tierstore_fs_holder_refused_total";
    assert_eq!(holder_line(&rig, refused, "implicit_tree_bytes"), "2");
    assert_eq!(holder_line(&rig, refused, "idle_tree_bytes"), "2");
}

/// Asserts that a tree a lookup alone attached, which another sweep marked meanwhile, is left to
/// that sweep: the trim checks it again under the state lock, keeps its attachment and does not
/// take it out, and takes out the next tree over the bound instead.
#[test]
fn a_tree_a_lookup_attached_that_another_sweep_marked_is_left_to_it() {
    let (rig, _) = looked_up("tfs-idle-cap-implicit-raced", 2);
    let core = &rig.core;
    let all = core.trees.all();
    let of = |wanted: u64| &all.iter().find(|(number, _)| *number == wanted).unwrap().1;
    assert!(of(1).lookups.remove());
    let trimmed = {
        let lifecycle = super::locked(&core.lifecycle);
        core.trim_under(&lifecycle, &all, 0, Some(core.freeing()))
    };
    assert_eq!(trimmed.ended.len(), 1);
    assert_eq!(trimmed.ended[0].0, 2);
    assert_eq!(trimmed.gone.len(), 1);
    assert_eq!(in_memory(core), [1]);
    assert_eq!(core.implicit(), [1]);
    drop(all);
    assert_eq!(core.finish_trim(trimmed), 1);
    assert_eq!(
        core.trees.counts.implicit_evicted.load(Ordering::Acquire),
        1
    );
}

/// Asserts that the node is told the tree numbers the table has given and the numbers there are,
/// and no refusal: two trees looked up are two numbers given, and a tree looked up again gives none.
#[test]
fn the_node_is_told_the_tree_numbers_given() {
    let (rig, digests) = looked_up("tfs-holders-numbers", 2);
    let core = &rig.core;
    assert_eq!(looked_up_ino(core, &digests[0]), ino::of(1, 0));
    core.report_tree_numbers();
    let family = |name: &str| holder_line(&rig, name, "tree_numbers");
    assert_eq!(family("tierstore_fs_holder_held"), "2");
    assert_eq!(
        family("tierstore_fs_holder_limit"),
        crate::server::treefs::ino::MOST_TREES.to_string()
    );
    assert_eq!(family("tierstore_fs_holder_refused_total"), "0");
}
