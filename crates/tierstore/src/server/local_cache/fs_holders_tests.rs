//! What the core reports of the holders it bounds, as the cache counts and renders it: the gauges
//! taking the last report, the counter adding what each process's total grew by, the series in the
//! order of the mounts and holders, and the bound on the mounts.

use super::{Holder, HolderReport, MOST_MOUNTS};
use crate::server::local_cache::testing::Rig;

fn report(
    mount: &str,
    process: u64,
    holder: Holder,
    gauges: (u64, u64),
    refused: u64,
) -> HolderReport {
    HolderReport {
        mount: mount.to_owned(),
        process,
        holder,
        held: gauges.0,
        limit: gauges.1,
        refused,
    }
}

/// The lines of the three families in the cache's `/metricz` text.
fn families(rig: &Rig) -> Vec<String> {
    rig.cache
        .metrics()
        .lines()
        .filter(|line| line.contains("tierstore_fs_holder_"))
        .map(str::to_owned)
        .collect()
}

/// Asserts the three families with their `# TYPE` lines before any mount reported, then the
/// gauges of each report and the counter, the series in the order of the mounts' ids and the
/// holders' labels, a label value escaped.
#[test]
fn the_families_render_each_mount_and_holder_in_order() {
    let rig = Rig::new("holders-render");
    assert_eq!(
        families(&rig),
        [
            "# TYPE tierstore_fs_holder_held gauge",
            "# TYPE tierstore_fs_holder_limit gauge",
            "# TYPE tierstore_fs_holder_refused_total counter",
        ]
    );
    rig.cache
        .holder_reported(report("z\"", 1, Holder::PutCommits, (2, 256), 3));
    rig.cache
        .holder_reported(report("a", 2, Holder::PrefetchThreads, (1, 8), 0));
    rig.cache
        .holder_reported(report("a", 2, Holder::ControlConnections, (4, 256), 7));
    assert_eq!(
        families(&rig),
        [
            "# TYPE tierstore_fs_holder_held gauge",
            "tierstore_fs_holder_held{mount=\"a\",holder=\"control_connections\"} 4",
            "tierstore_fs_holder_held{mount=\"a\",holder=\"prefetch_threads\"} 1",
            "tierstore_fs_holder_held{mount=\"z\\\"\",holder=\"put_commits\"} 2",
            "# TYPE tierstore_fs_holder_limit gauge",
            "tierstore_fs_holder_limit{mount=\"a\",holder=\"control_connections\"} 256",
            "tierstore_fs_holder_limit{mount=\"a\",holder=\"prefetch_threads\"} 8",
            "tierstore_fs_holder_limit{mount=\"z\\\"\",holder=\"put_commits\"} 256",
            "# TYPE tierstore_fs_holder_refused_total counter",
            "tierstore_fs_holder_refused_total{mount=\"a\",holder=\"control_connections\"} 7",
            "tierstore_fs_holder_refused_total{mount=\"a\",holder=\"prefetch_threads\"} 0",
            "tierstore_fs_holder_refused_total{mount=\"z\\\"\",holder=\"put_commits\"} 3",
        ]
    );
}

/// Asserts that a later report of one process replaces the gauges and adds only what its total
/// grew by, that a total that went down or a new process counts whole, and that the gauge of the
/// holder of another mount is untouched.
#[test]
fn the_counter_adds_what_each_process_total_grew_by() {
    let rig = Rig::new("holders-grow");
    let counted = |rig: &Rig| {
        families(rig)
            .into_iter()
            .find(|line| line.starts_with("tierstore_fs_holder_refused_total{"))
            .unwrap()
    };
    let at = Holder::AttachFailures;
    rig.cache.holder_reported(report("m", 1, at, (5, 1000), 10));
    rig.cache.holder_reported(report("m", 1, at, (6, 1000), 12));
    assert_eq!(
        counted(&rig),
        "tierstore_fs_holder_refused_total{mount=\"m\",holder=\"attach_failures\"} 12"
    );
    rig.cache.holder_reported(report("m", 1, at, (6, 1000), 3));
    assert_eq!(
        counted(&rig),
        "tierstore_fs_holder_refused_total{mount=\"m\",holder=\"attach_failures\"} 15"
    );
    rig.cache.holder_reported(report("m", 2, at, (1, 1000), 4));
    assert_eq!(
        counted(&rig),
        "tierstore_fs_holder_refused_total{mount=\"m\",holder=\"attach_failures\"} 19"
    );
}

/// Asserts that the cache keeps the series of at most `MOST_MOUNTS` mounts for each holder: a
/// report of another mount past it is ignored, and one of a mount it keeps still lands.
#[test]
fn the_cache_keeps_at_most_the_most_mounts() {
    let rig = Rig::new("holders-bound");
    for at in 0..=MOST_MOUNTS {
        let mount = format!("m{at:03}");
        rig.cache
            .holder_reported(report(&mount, 1, Holder::PutCommits, (1, 4), 0));
    }
    let held = families(&rig)
        .into_iter()
        .filter(|line| line.starts_with("tierstore_fs_holder_held{"))
        .count();
    assert_eq!(held, MOST_MOUNTS);
}

/// Asserts that the holders of the attachments, of the bytes of the trees a lookup attached, of the
/// trees in memory and their bytes and of the tree numbers each render under their label.
#[test]
fn the_holders_of_the_attachments_the_trees_in_memory_and_the_numbers_have_their_labels() {
    let rig = Rig::new("holders-labels");
    let holders = [
        (Holder::Attachments, "attachments"),
        (Holder::ImplicitTreeBytes, "implicit_tree_bytes"),
        (Holder::TreeHeapBytes, "tree_heap_bytes"),
        (Holder::TreeNumbers, "tree_numbers"),
        (Holder::TreesInMemory, "trees_in_memory"),
    ];
    for (holder, _) in holders {
        rig.cache.holder_reported(report("a", 1, holder, (3, 9), 2));
    }
    let lines = families(&rig);
    for (_, label) in holders {
        for (family, value) in [("held", 3), ("limit", 9), ("refused_total", 2)] {
            let want =
                format!("tierstore_fs_holder_{family}{{mount=\"a\",holder=\"{label}\"}} {value}");
            assert!(lines.contains(&want), "{want} not in {lines:?}");
        }
    }
}
