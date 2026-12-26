//! The bound on the trees in memory that no run holds, end to end through the core: the idle trees,
//! those that only a lookup attached included, leave oldest first when they hold more heap bytes
//! than the bound, at the sweep and after a read, a tree a run has attached or one a request holds
//! never leaves for it, and the resource manager shows the idle bytes. The use stamps
//! are set by the tests, so that they never tie.

use std::sync::atomic::Ordering;

use std::time::Duration;

use tierstore_limits::{Manager, Resource};

use super::super::Looked;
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

/// The bytes of the idle trees the core sums now, which the resource manager's row of them reads.
fn idle_bytes(core: &Core) -> u64 {
    let _ = core.tree_memory();
    core.trees.counts.idle_held.load(Ordering::Acquire)
}

/// Says the tree `number` was last named at `used`.
fn stamp(core: &Core, number: u64, used: u64) {
    core.trees
        .get(number)
        .unwrap()
        .used
        .store(used, Ordering::Release);
}

/// The bytes of the tree `number` the bound counts, which must be in memory.
fn heap_of(core: &Core, number: u64) -> u64 {
    core.trees.get(number).unwrap().held_bytes()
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
    assert!(idle_bytes(core) <= newest);
    assert_eq!(core.drop_idle(u64::MAX), 0);
    assert_eq!(in_memory(core), [4, 5, 6]);
}

/// Asserts that the sweep takes all the idle trees it finds out of memory with one change of the
/// map, however many there are: a change for each held the lifecycle lock, which a lookup that
/// attaches a tree waits for, for seconds at a sweep of thousands.
#[test]
fn the_sweep_takes_its_idle_trees_out_with_one_change_of_the_map() {
    let rig = attached("tfs-idle-cap-sweep-once", 5);
    let core = &rig.core;
    for number in 1..=5 {
        assert!(core.detach(&run_of(number)).is_some());
    }
    let before = core.trees.swaps();
    assert_eq!(core.drop_idle(0), 5);
    assert_eq!(in_memory(core), Vec::<u64>::new());
    assert_eq!(core.trees.swaps(), before + 1);
    assert_eq!(core.drop_idle(0), 0);
    assert_eq!(core.trees.swaps(), before + 1, "no tree, no change");
}

/// Asserts the same of the bound: the idle trees over it are taken out with one change of the map.
#[test]
fn the_bound_takes_its_trees_out_with_one_change_of_the_map() {
    let rig = attached("tfs-idle-cap-bound-once", 4);
    let core = &rig.core;
    for number in 1..=4 {
        assert!(core.detach(&run_of(number)).is_some());
    }
    core.trees.set_idle_cap(0);
    let before = core.trees.swaps();
    assert_eq!(core.trim_idle(), 4);
    assert_eq!(in_memory(core), Vec::<u64>::new());
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 4);
    assert_eq!(core.trees.swaps(), before + 1);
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

/// Asserts that the resource manager's rows say the idle bytes against the bound and the most spans
/// of a tree against their bound, and that the core counts the trees taken out of memory for the
/// bound: three idle trees, a bound that holds the newest, two taken out.
#[test]
fn the_idle_bytes_and_the_spans_are_shown_by_the_resource_manager() {
    let rig = attached("tfs-idle-cap-gauge", 3);
    let core = &rig.core;
    for number in 1..=3 {
        assert!(core.detach(&run_of(number)).is_some());
    }
    let newest = heap_of(core, 3);
    core.trees.set_idle_cap(newest);
    // The bound of the spans of a tree the process derived, as a start sets it.
    let limits = Manager::builder()
        .budget(Resource::TreeSpans, 4_096, "memory")
        .build();
    core.use_limits(limits.clone());
    assert_eq!(core.trim_idle(), 2);
    core.report_tree_memory();
    let idle = limits.row(Resource::IdleTreeBytes);
    assert_eq!((idle.held, idle.budget), (newest, newest));
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 2);
    let spans = limits.row(Resource::TreeSpans);
    assert_eq!((spans.held, spans.budget), (0, 4_096));
}

/// Asserts that the core's report to the node leaves out the holders the process's resource
/// manager shows (`core/limits.rs`, `core/holders.rs`): after the idle trees are trimmed and the
/// core reports everything it bounds, the node shows no holder row of the attachments, the bytes
/// of the idle trees or the spans of a tree, and still shows those no resource row has: the bytes
/// only lookups attached, the bytes of every tree, the trees in memory, the tree numbers given
/// and the failures of the attachments.
#[test]
fn the_node_is_told_only_the_holders_no_resource_row_shows() {
    let rig = attached("tfs-idle-cap-no-twice", 3);
    let core = &rig.core;
    for number in 1..=3 {
        assert!(core.detach(&run_of(number)).is_some());
    }
    core.trees.set_idle_cap(heap_of(core, 3));
    assert_eq!(core.trim_idle(), 2);
    core.report_tree_lists();
    let text = rig.node.metrics();
    let holders: std::collections::BTreeSet<&str> = text
        .lines()
        .filter(|line| line.starts_with("tierstore_fs_holder_held{mount=\"mount-1\""))
        .filter_map(|line| line.split("holder=\"").nth(1))
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert_eq!(
        holders,
        std::collections::BTreeSet::from([
            "attach_failures",
            "implicit_tree_bytes",
            "tree_heap_bytes",
            "tree_numbers",
            "trees_in_memory",
        ])
    );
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

/// The inode number a lookup of `trees/<digest>` answers: the lookup attaches the tree with no run.
fn looked_up_ino(core: &Core, digest: &str) -> u64 {
    match core.lookup(ino::TREES, digest).unwrap() {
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
    assert_eq!(idle_bytes(core), all);
    core.trees.set_idle_cap(newest);
    assert_eq!(core.drop_idle(u64::MAX), 3);
    assert_eq!(in_memory(core), [4, 5, 6]);
    assert_eq!(core.implicit(), [4, 5, 6]);
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 3);
    assert_eq!(
        core.trees.counts.implicit_evicted.load(Ordering::Acquire),
        3
    );
    assert_eq!(idle_bytes(core), newest);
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

/// Asserts that, at a bound of zero, a tree a run has attached, a tree a request holds and a tree
/// named within the recent window keep their place (and their implicit attachment), and that the
/// others leave; and that each leaves once the run is detached, the request is done and the window
/// has passed.
#[test]
fn a_run_attached_tree_a_held_one_and_a_recent_one_stay_among_the_trees_a_lookup_attached() {
    let (rig, digests) = looked_up("tfs-idle-cap-implicit-stay", 5);
    let core = &rig.core;
    let _ = core.attach(&digests[0], "run-1").unwrap();
    stamp(core, 1, 10);
    stamp(core, 2, core.now());
    let held = core.tree(3).unwrap();
    stamp(core, 3, 30);
    core.trees.set_idle_cap(0);
    assert_eq!(core.trim_idle(), 2);
    assert_eq!(in_memory(core), [1, 2, 3]);
    assert_eq!(core.implicit(), [1, 2, 3]);
    drop(held);
    rig.clock.advance(Duration::from_millis(RECENT_MS + 1_000));
    assert_eq!(core.trim_idle(), 2);
    assert_eq!(in_memory(core), [1]);
    assert_eq!(core.implicit(), [1]);
    assert!(core.detach("run-1").is_some());
    assert_eq!(core.trim_idle(), 1);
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
    let _ = core.attach(&digest, "run-5").unwrap();
    core.count(ino::of(5, 0));
    assert!(core.detach("run-5").is_some());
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

/// Asserts that the spans a tree records count in the bytes of the bound, and that the node
/// is told the bytes only lookups attached, the trees taken out of them, the trees in memory and
/// their bytes.
#[test]
fn the_node_is_told_the_bytes_of_the_trees_a_lookup_attached_and_the_trees_in_memory() {
    let (rig, _) = looked_up("tfs-idle-cap-implicit-gauge", 3);
    let core = &rig.core;
    let loaded = core.trees.get(3).unwrap();
    assert_eq!(loaded.held_bytes(), loaded.tree.heap_bytes());
    drop(loaded);
    core.trees.set_idle_cap(heap_of(core, 3));
    assert_eq!(core.trim_idle(), 2);
    core.report_tree_memory();
    let newest = heap_of(core, 3).to_string();
    let family = "tierstore_fs_holder_held";
    assert_eq!(holder_line(&rig, family, "implicit_tree_bytes"), newest);
    assert_eq!(holder_line(&rig, family, "tree_heap_bytes"), newest);
    assert_eq!(holder_line(&rig, family, "trees_in_memory"), "1");
    let limit = "tierstore_fs_holder_limit";
    assert_eq!(holder_line(&rig, limit, "implicit_tree_bytes"), newest);
    assert_eq!(holder_line(&rig, limit, "trees_in_memory"), "0");
    let refused = "tierstore_fs_holder_refused_total";
    assert_eq!(holder_line(&rig, refused, "implicit_tree_bytes"), "2");
    assert_eq!(core.trees.counts.evicted.load(Ordering::Acquire), 2);
    assert_eq!(idle_bytes(core).to_string(), newest);
}

/// Asserts that a tree a lookup alone attached, under which an open failed, leaves for the bound
/// as one with no failure does: its attachment ends, the failure kept for it goes with it (it is
/// said on stderr, as the idle sweep says it), and the newer tree stays with its attachment.
#[test]
fn a_tree_a_lookup_attached_with_a_failure_leaves_with_its_failure() {
    let (rig, _) = looked_up("tfs-idle-cap-implicit-failed", 2);
    let core = &rig.core;
    core.record_failure(
        1,
        &crate::server::treefs::attach::Failure {
            path: "/f/one".to_owned(),
            digest: "ab".repeat(32),
            reason: "upstream 503".to_owned(),
        },
    );
    assert_eq!(core.state().attachments.failures_kept(), 1);
    core.trees.set_idle_cap(heap_of(core, 2));
    assert_eq!(core.trim_idle(), 1);
    assert_eq!(in_memory(core), [2]);
    assert_eq!(core.implicit(), [2]);
    assert_eq!(core.state().attachments.failures_kept(), 0);
    assert_eq!(
        core.trees.counts.implicit_evicted.load(Ordering::Acquire),
        1
    );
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
