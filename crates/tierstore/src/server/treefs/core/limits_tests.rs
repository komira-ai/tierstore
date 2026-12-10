//! What the core reports to the process's resource manager: each bound's budget, what it holds and
//! of that what is in use, read at the export, and the refusals and waits its bounds count.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tierstore_limits::{Manager, Resource, Row};

use super::FS_CORE;
use crate::server::treefs::core::fetched::Fetched;
use crate::server::treefs::core::loaded::Loaded;
use crate::server::treefs::core::read::FileBytes;
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Rig, open_cached, sample, until};
use crate::tree_manifest::TreeDigest;

/// A rig over the sample tree with a run attached (tree number 1), whose core reports to a
/// manager of its own.
fn reported(name: &str) -> (Rig, Manager) {
    let rig = Rig::new(name, sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.core.attach(&root, "run-1").unwrap();
    let limits = Manager::unlimited();
    rig.core.use_limits(limits.clone());
    (rig, limits)
}

/// The tree of the rig's attach read again, kept in the core's map as the tree `number`, with its
/// bounds on the spans and the pins at `spans` and `pins`.
fn kept(rig: &Rig, number: u64, (spans, pins): (usize, usize)) -> Arc<Loaded> {
    let loaded = rig.core.tree(1).unwrap();
    let tree = rig.core.read_tree(&loaded.digest, &Fetched::default());
    let fresh = Loaded::new(loaded.digest, tree.unwrap(), 0).with_bounds(spans, pins);
    rig.core.trees.keep(number, fresh)
}

/// A digest whose first byte is `first`.
fn digest(first: u8) -> TreeDigest {
    let mut bytes = [7_u8; 32];
    bytes[0] = first;
    TreeDigest::from_bytes(bytes)
}

/// A span of `file`.
fn span(file: &Arc<File>) -> FileBytes {
    FileBytes {
        file: Arc::clone(file),
        base: 7,
        size: 1,
    }
}

/// The budget, what is held and what is in use of `resource`.
fn numbers(limits: &Manager, resource: Resource) -> (u64, u64, u64) {
    let Row {
        budget,
        held,
        in_use,
        ..
    } = limits.row(resource);
    (budget, held, in_use)
}

/// Asserts that the spans' account is the bound of one tree, what the fullest tree in memory holds
/// (not the sum over the trees) and, of that, its spans whose pack file is open. Catches a sum
/// over the trees (which would pass the bound of one with two), the account of another tree than
/// the fullest, and spans of closed files counted as in use.
#[test]
fn tree_spans_rows_report_budget_held_in_use() {
    let (rig, limits) = reported("tfs-limits-spans");
    assert_eq!(numbers(&limits, Resource::TreeSpans), (65_536, 0, 0));
    let (fuller, other) = (kept(&rig, 70, (8, 8)), kept(&rig, 71, (8, 8)));
    let (open, closed) = (
        Arc::new(File::open(&rig.cache).unwrap()),
        Arc::new(File::open(&rig.cache).unwrap()),
    );
    for first in 0..2 {
        fuller.keep_span(&digest(first), &span(&open));
    }
    for first in 2..5 {
        fuller.keep_span(&digest(first), &span(&closed));
    }
    other.keep_span(&digest(9), &span(&open));
    assert_eq!(numbers(&limits, Resource::TreeSpans), (65_536, 5, 5));
    drop(closed);
    assert_eq!(numbers(&limits, Resource::TreeSpans), (65_536, 5, 2));
    assert_eq!(limits.row(Resource::TreeSpans).unused, 3);
}

/// Asserts that a tree's map of spans at its bound drops the spans of closed pack files before it
/// refuses a span, and that a span refused when no closed file is left is counted both by the
/// core and as a refusal of the manager, the spans of open files kept. Catches a refusal while
/// spans of closed files could make room, and a skip not told to the manager.
#[test]
fn spans_at_the_bound_drop_closed_file_spans_first_and_count_the_skip() {
    let (rig, limits) = reported("tfs-limits-spans-bound");
    let loaded = kept(&rig, 70, (4, 4));
    let (open, closed) = (
        Arc::new(File::open(&rig.cache).unwrap()),
        Arc::new(File::open(&rig.cache).unwrap()),
    );
    for first in 0..2 {
        loaded.keep_span(&digest(first), &span(&open));
        loaded.keep_span(&digest(first + 2), &span(&closed));
    }
    drop(closed);
    loaded.keep_span(&digest(4), &span(&open));
    let skipped = || rig.core.trees.counts.spans_skipped.load(Ordering::Acquire);
    assert_eq!((loaded.span_count(), skipped()), (3, 0));
    assert_eq!(limits.row(Resource::TreeSpans).refusals, 0);
    loaded.keep_span(&digest(5), &span(&open));
    loaded.keep_span(&digest(6), &span(&open));
    assert_eq!((loaded.span_count(), skipped()), (4, 1));
    assert_eq!(limits.row(Resource::TreeSpans).refusals, 1);
    for kept in [0, 1, 4, 5] {
        assert!(loaded.held_span(&digest(kept), 1).is_some(), "span {kept}");
    }
    assert!(loaded.held_span(&digest(6), 1).is_none());
}

/// Asserts that the pins' account is the bound of one tree and the most pins one tree in memory
/// holds, all in use. Catches a sum over the trees and pins counted as unused.
#[test]
fn tree_pins_rows_report_budget_held_in_use() {
    let (rig, limits) = reported("tfs-limits-pins");
    assert_eq!(numbers(&limits, Resource::TreePins), (262_144, 0, 0));
    let (fuller, other) = (kept(&rig, 70, (8, 8)), kept(&rig, 71, (8, 8)));
    for first in 0..3 {
        fuller.pinned.insert(digest(first));
    }
    other.pinned.insert(digest(9));
    assert_eq!(numbers(&limits, Resource::TreePins), (262_144, 3, 3));
}

/// Asserts that a pin a tree's full set does not record is counted by the core and as a refusal of
/// the manager, once for each, and a pin recorded already is not. Catches a skip that is not told
/// to the manager, or told for a pin the set has.
#[test]
fn pins_at_the_bound_are_counted_refused() {
    let (rig, limits) = reported("tfs-limits-pins-bound");
    let loaded = kept(&rig, 70, (2, 2));
    for first in [0, 1, 0, 2, 3] {
        loaded.pinned.insert(digest(first));
    }
    let skipped = rig.core.trees.counts.pins_skipped.load(Ordering::Acquire);
    assert_eq!((loaded.pinned.len(), skipped), (2, 2));
    assert_eq!(limits.row(Resource::TreePins).refusals, 2);
}

/// Asserts that the known directories' account is the map's bound and its entries, all in use, and
/// that a clear at the bound lowers what is held and is not a refusal. Catches a count kept apart
/// from the map (which a clear would not lower) and a clear told as a refusal.
#[test]
fn known_dirs_rows_report_budget_held_in_use() {
    let (rig, limits) = reported("tfs-limits-dirs");
    let dirs = &rig.core.dirs;
    let before = dirs.len() as u64;
    dirs.note(1_001, "a".to_owned());
    dirs.note(1_002, "a/b".to_owned());
    let held = before + 2;
    assert_eq!(numbers(&limits, Resource::KnownDirs), (65_536, held, held));
    dirs.limit_to(dirs.len());
    dirs.note(1_003, "c".to_owned());
    assert_eq!(numbers(&limits, Resource::KnownDirs), (65_536, 1, 1));
    assert_eq!(limits.row(Resource::KnownDirs).refusals, 0);
}

/// Asserts that the reads of trees' account is the permits and the reads that hold one, and that a
/// read that finds none counts one wait, and no refusal. Catches a permit given back but still
/// counted, and a wait not told to the manager.
#[test]
fn tree_reads_rows_report_budget_held_in_use() {
    let (rig, limits) = reported("tfs-limits-reads");
    let reads = &rig.core.tree_reads;
    let first = reads.enter();
    assert_eq!(numbers(&limits, Resource::TreeReads), (32, 1, 1));
    reads.limit_to(1);
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| drop(reads.enter()));
        until(|| reads.waiting() == 1);
        assert_eq!(limits.row(Resource::TreeReads).waits, 1);
        drop(first);
        waiter.join().unwrap();
    });
    let row = limits.row(Resource::TreeReads);
    assert_eq!((row.held, row.waits, row.refusals), (0, 1, 0));
}

/// Asserts that the idle trees' account is adopted, not doubled: its budget is the core's cap, what
/// it holds is the very sum the core tells the node in its own family (which the node's page has
/// once), none of it in use, and a tree taken out for the cap is not a refusal. Catches a second
/// sum that drifts from the core's, idle bytes counted as in use, and evictions told as refusals.
#[test]
fn idle_tree_bytes_rows_report_budget_held_in_use() {
    let (rig, limits) = reported("tfs-limits-idle");
    let core = &rig.core;
    assert_eq!(numbers(&limits, Resource::IdleTreeBytes), (4 << 30, 0, 0));
    assert!(core.detach("run-1").is_some());
    core.count(ino::of(1, 0));
    core.report_tree_memory();
    let text = rig.node.metrics();
    let want = "tierstore_fs_holder_held{mount=\"mount-1\",holder=\"idle_tree_bytes\"} ";
    let lines: Vec<&str> = text.lines().filter(|l| l.starts_with(want)).collect();
    assert_eq!(lines.len(), 1, "{text}");
    let told: u64 = lines[0][want.len()..].parse().unwrap();
    assert!(told > 0, "{text}");
    assert_eq!(
        numbers(&limits, Resource::IdleTreeBytes),
        (4 << 30, told, 0)
    );
    assert_eq!(limits.row(Resource::IdleTreeBytes).unused, told);
    // Past the window in which a tree just named is kept.
    rig.clock.advance(Duration::from_secs(3_600));
    core.trees.set_idle_cap(0);
    assert_eq!(core.trim_idle(), 1);
    core.report_tree_memory();
    let row = limits.row(Resource::IdleTreeBytes);
    assert_eq!((row.held, row.refusals), (0, 0));
}

/// Asserts that the files of the cache the core holds open are its carve-out of the descriptors,
/// the same number it tells the node, set at each look around: one file however many handles
/// share it, the elastic budget lowered by it, and given back when the last handle is released.
/// Catches a carve-out of handles rather than files, and one never lowered again.
#[test]
fn fs_core_descriptors_are_charged_and_match_the_carve_out() {
    let rig = Rig::new("tfs-limits-fds", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.core.attach(&root, "run-1").unwrap();
    let limits = Manager::builder()
        .budget(Resource::Descriptors, 1_000, "rlimit")
        .build();
    rig.core.use_limits(limits.clone());
    let core = &rig.core;
    let handles: Vec<u64> = (0..3)
        .map(|_| open_cached(core, ino::of(1, 3), false).unwrap())
        .collect();
    core.look_around();
    let carved = |limits: &Manager| -> Vec<(Resource, &str, u64)> { limits.snapshot().carves };
    assert_eq!(core.open_descriptors(), 1);
    assert_eq!(carved(&limits), [(Resource::Descriptors, FS_CORE, 1)]);
    assert_eq!(limits.row(Resource::Descriptors).budget, 999);
    for fh in handles {
        core.release(fh);
    }
    core.look_around();
    assert_eq!(carved(&limits), [(Resource::Descriptors, FS_CORE, 0)]);
    assert_eq!(limits.row(Resource::Descriptors).budget, 1_000);
}

/// Asserts that a core that reports to no manager counts nothing anywhere at its bounds, and that a
/// manager that outlives its core reads nothing of it. Catches a bound that needs a manager to work,
/// and a manager that keeps a core's tables alive or reads them after the core is gone.
#[test]
fn a_core_with_no_manager_and_a_manager_with_no_core_count_nothing() {
    let rig = Rig::new("tfs-limits-none", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.core.attach(&root, "run-1").unwrap();
    let loaded = kept(&rig, 70, (0, 0));
    loaded.pinned.insert(digest(1));
    loaded.keep_span(
        &digest(1),
        &span(&Arc::new(File::open(&rig.cache).unwrap())),
    );
    let reads = &rig.core.tree_reads;
    reads.limit_to(1);
    let first = reads.enter();
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| drop(reads.enter()));
        until(|| reads.waiting() == 1);
        drop(first);
        waiter.join().unwrap();
    });
    rig.core.look_around();
    let counts = &rig.core.trees.counts;
    assert_eq!(counts.spans_skipped.load(Ordering::Acquire), 1);
    assert_eq!(counts.pins_skipped.load(Ordering::Acquire), 1);
    drop(loaded);
    let (gone, limits) = reported("tfs-limits-gone");
    drop(gone);
    for resource in [
        Resource::TreeSpans,
        Resource::TreePins,
        Resource::IdleTreeBytes,
        Resource::KnownDirs,
        Resource::TreeReads,
    ] {
        let row = limits.row(resource);
        assert_eq!((row.held, row.in_use), (0, 0), "{resource}");
    }
}

/// Asserts that what the core reports is on `/metricz` as the manager renders it there: the
/// budget, held and in-use lines of the spans, the pins, the known directories, the reads of trees
/// and the idle trees' bytes under their `resource` labels, the refusals of the spans and the pins
/// the bounds skipped, and the core's open cache file as the carve-out `fs_core` that lowers the
/// budget of the descriptors. Catches an account counted in the manager but left off the page, a
/// resource under another label, and a carve-out not rendered.
#[test]
fn the_core_accounts_and_the_fs_core_carve_out_are_on_metricz() {
    let rig = Rig::new("tfs-limits-page", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.core.attach(&root, "run-1").unwrap();
    let limits = Manager::builder()
        .budget(Resource::Descriptors, 1_000, "rlimit")
        .build();
    rig.core.use_limits(limits.clone());
    let core = &rig.core;
    let handle = open_cached(core, ino::of(1, 3), false).unwrap();
    core.look_around();
    core.release(handle);
    let loaded = kept(&rig, 70, (4, 4));
    let open = Arc::new(File::open(&rig.cache).unwrap());
    for first in 0..5 {
        loaded.keep_span(&digest(first), &span(&open));
        loaded.pinned.insert(digest(first));
    }
    core.dirs.note(1_001, "a".to_owned());
    let dirs = core.dirs.len();
    let read = core.tree_reads.enter();
    assert!(core.detach("run-1").is_some());
    core.count(ino::of(1, 0));
    core.report_tree_memory();
    let idle = limits.row(Resource::IdleTreeBytes).held;
    assert!(idle > 0);
    let page = crate::server::runtime::limits::render(&limits);
    let lines = [
        "tierstore_resource_budget{resource=\"descriptors\"} 999".to_owned(),
        "tierstore_resource_carved{resource=\"descriptors\",user=\"fs_core\"} 1".to_owned(),
        "tierstore_resource_budget{resource=\"tree_spans\"} 65536".to_owned(),
        "tierstore_resource_held{resource=\"tree_spans\"} 4".to_owned(),
        "tierstore_resource_in_use{resource=\"tree_spans\"} 4".to_owned(),
        "tierstore_resource_refusals_total{resource=\"tree_spans\"} 1".to_owned(),
        "tierstore_resource_budget{resource=\"tree_pins\"} 262144".to_owned(),
        "tierstore_resource_held{resource=\"tree_pins\"} 4".to_owned(),
        "tierstore_resource_refusals_total{resource=\"tree_pins\"} 1".to_owned(),
        "tierstore_resource_budget{resource=\"known_dirs\"} 65536".to_owned(),
        format!("tierstore_resource_held{{resource=\"known_dirs\"}} {dirs}"),
        "tierstore_resource_budget{resource=\"tree_reads\"} 32".to_owned(),
        "tierstore_resource_held{resource=\"tree_reads\"} 1".to_owned(),
        "tierstore_resource_in_use{resource=\"tree_reads\"} 1".to_owned(),
        format!(
            "tierstore_resource_budget{{resource=\"idle_tree_bytes\"}} {}",
            4_u64 << 30
        ),
        format!("tierstore_resource_held{{resource=\"idle_tree_bytes\"}} {idle}"),
        "tierstore_resource_in_use{resource=\"idle_tree_bytes\"} 0".to_owned(),
    ];
    for line in lines {
        assert!(page.lines().any(|l| l == line), "{line}\n{page}");
    }
    drop(read);
}
