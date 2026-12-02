//! The bound on the trees in memory that nothing holds, end to end through the core: the idle trees
//! leave oldest first when they hold more heap bytes than the bound, at the sweep and after a read,
//! an attached tree or one a request holds never leaves for it, and the node is told the idle
//! bytes and the trees taken out. The use stamps are set by the tests, so that they never tie.

use std::sync::atomic::Ordering;

use std::time::Duration;

use super::{Core, RECENT_MS};
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Rig, file, sample};

/// The run that has the tree numbered `number`.
fn run_of(number: u64) -> String {
    format!("run-{number}")
}

/// A rig with `count` trees, numbered from 1, each attached by a run of its own with one lookup of
/// its root counted, so that it stays in memory when its run is detached. Tree `n` was last named
/// at `n * 10`, so the tree numbered 1 is the oldest.
fn attached(name: &str, count: u64) -> Rig {
    let rig = Rig::new(name, sample());
    let core = &rig.core;
    for number in 1..=count {
        let digest = {
            let content = format!("tree {number}");
            let mut built = rig.upstream.built.lock().unwrap();
            built.add_tree(vec![("f", file(content.as_bytes()))])
        };
        let _ = core.attach(&digest, &run_of(number)).unwrap();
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
        assert!(core.detach(&run_of(number)).is_some());
    }
    assert_eq!(in_memory(core), [1, 2, 3, 4, 5, 6]);
    let newest: u64 = (4..=6).map(|number| heap_of(core, number)).sum();
    core.trees.set_idle_cap(newest);
    assert_eq!(core.drop_idle(u64::MAX), 3);
    assert_eq!(in_memory(core), [4, 5, 6]);
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 3);
    assert!(core.tree_memory().0 <= newest);
    assert_eq!(core.drop_idle(u64::MAX), 0);
    assert_eq!(in_memory(core), [4, 5, 6]);
}

/// Asserts that a tree a run has attached and a tree a request holds are never taken out for the
/// bound, even at a bound of zero, that the others are, and that a read of a tree that was taken
/// out is admitted and answered.
#[test]
fn an_attached_tree_and_a_tree_in_use_stay_and_a_read_is_admitted() {
    let rig = attached("tfs-idle-cap-held", 4);
    let core = &rig.core;
    for number in 2..=4 {
        assert!(core.detach(&run_of(number)).is_some());
    }
    let held = core.tree(3).unwrap();
    core.trees.set_idle_cap(0);
    assert_eq!(core.trim_idle(), 2);
    assert_eq!(in_memory(core), [1, 3]);
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 2);
    let again = core.tree(2).unwrap();
    assert!(in_memory(core).contains(&1) && in_memory(core).contains(&3));
    drop((held, again));
    rig.clock.advance(Duration::from_millis(RECENT_MS + 1_000));
    assert_eq!(core.trim_idle(), 2);
    assert_eq!(in_memory(core), [1]);
}

/// Asserts that the read of a tree that is not in memory takes out the idle trees over the bound
/// and keeps the tree it read, which it holds.
#[test]
fn a_read_of_a_tree_takes_out_the_idle_trees_over_the_bound() {
    let rig = attached("tfs-idle-cap-read", 5);
    let core = &rig.core;
    for number in 1..=5 {
        assert!(core.detach(&run_of(number)).is_some());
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
/// memory for it, and the most spans and pins of a tree against theirs.
#[test]
fn the_node_is_told_the_idle_bytes_and_the_trees_taken_out() {
    let rig = attached("tfs-idle-cap-gauge", 3);
    let core = &rig.core;
    for number in 1..=3 {
        assert!(core.detach(&run_of(number)).is_some());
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
    assert_eq!(line("tierstore_fs_holder_held", "tree_spans"), "0");
    assert_eq!(line("tierstore_fs_holder_limit", "tree_spans"), "65536");
    assert_eq!(line("tierstore_fs_holder_limit", "tree_pins"), "262144");
}

/// Asserts that an idle tree named within the recent window is not taken out for the bound, even at
/// a bound of zero, and is taken out once the window has passed with no request naming it again.
#[test]
fn a_tree_named_within_the_recent_window_is_not_taken_out_for_the_bound() {
    let rig = attached("tfs-idle-cap-recent", 2);
    let core = &rig.core;
    for number in 1..=2 {
        assert!(core.detach(&run_of(number)).is_some());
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
        assert!(core.detach(&run_of(number)).is_some());
    }
    let all = core.trees.all();
    let of = |wanted: u64| &all.iter().find(|(number, _)| *number == wanted).unwrap().1;
    assert!(of(1).lookups.remove());
    assert!(of(2).lookups.remove());
    drop(core.trees.take_out(2, of(2)).unwrap());
    of(2).lookups.raise_and_keep();
    let gone = {
        let lifecycle = super::locked(&core.lifecycle);
        core.trim_under(&lifecycle, &all, 0)
    };
    assert_eq!(gone.len(), 1);
    assert_eq!(in_memory(core), [1]);
    assert_eq!(core.finish_trim(gone), 1);
}
