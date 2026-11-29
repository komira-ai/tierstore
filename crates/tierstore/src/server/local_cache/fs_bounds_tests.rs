//! What the core reports of its bounded maps and permits, as the cache counts and renders it: the
//! gauges taking the last report, the counters adding what each process's totals grew by, the
//! families in the order of the mounts, and the bound on the mounts.

use super::{FsBounds, MOST_MOUNTS};
use crate::server::local_cache::testing::Rig;

fn report(mount: &str, process: u64, gauges: [u64; 3], totals: [u64; 3]) -> FsBounds {
    FsBounds {
        mount: mount.to_owned(),
        process,
        gauges,
        totals,
    }
}

/// The lines of the six families in the cache's `/metricz` text.
fn families(rig: &Rig) -> Vec<String> {
    rig.cache
        .metrics()
        .lines()
        .filter(|line| {
            [
                "tierstore_fs_known_dirs",
                "tierstore_fs_tree_read_counts",
                "tierstore_fs_tree_reads_",
            ]
            .iter()
            .any(|name| line.contains(name))
        })
        .map(str::to_owned)
        .collect()
}

/// Asserts the six families exactly: each with its `# TYPE` line before any mount reported, then
/// the gauges of each mount's last report and its counters, the mounts in the order of their ids,
/// a label value escaped.
#[test]
fn the_families_render_each_mount_in_the_order_of_their_ids() {
    let rig = Rig::new("fs-holds-render");
    assert_eq!(
        families(&rig),
        [
            "# TYPE tierstore_fs_known_dirs gauge",
            "# TYPE tierstore_fs_tree_read_counts gauge",
            "# TYPE tierstore_fs_tree_reads_running gauge",
            "# TYPE tierstore_fs_known_dirs_cleared_total counter",
            "# TYPE tierstore_fs_tree_read_counts_cleared_total counter",
            "# TYPE tierstore_fs_tree_reads_refused_total counter",
        ]
    );
    rig.cache
        .fs_bounds_reported(report("z\"", 1, [2, 3, 4], [5, 6, 7]));
    rig.cache
        .fs_bounds_reported(report("a", 2, [1, 0, 2], [0, 1, 0]));
    assert_eq!(
        families(&rig),
        [
            "# TYPE tierstore_fs_known_dirs gauge",
            "tierstore_fs_known_dirs{mount=\"a\"} 1",
            "tierstore_fs_known_dirs{mount=\"z\\\"\"} 2",
            "# TYPE tierstore_fs_tree_read_counts gauge",
            "tierstore_fs_tree_read_counts{mount=\"a\"} 0",
            "tierstore_fs_tree_read_counts{mount=\"z\\\"\"} 3",
            "# TYPE tierstore_fs_tree_reads_running gauge",
            "tierstore_fs_tree_reads_running{mount=\"a\"} 2",
            "tierstore_fs_tree_reads_running{mount=\"z\\\"\"} 4",
            "# TYPE tierstore_fs_known_dirs_cleared_total counter",
            "tierstore_fs_known_dirs_cleared_total{mount=\"a\"} 0",
            "tierstore_fs_known_dirs_cleared_total{mount=\"z\\\"\"} 5",
            "# TYPE tierstore_fs_tree_read_counts_cleared_total counter",
            "tierstore_fs_tree_read_counts_cleared_total{mount=\"a\"} 1",
            "tierstore_fs_tree_read_counts_cleared_total{mount=\"z\\\"\"} 6",
            "# TYPE tierstore_fs_tree_reads_refused_total counter",
            "tierstore_fs_tree_reads_refused_total{mount=\"a\"} 0",
            "tierstore_fs_tree_reads_refused_total{mount=\"z\\\"\"} 7",
        ]
    );
}

/// Asserts that each counter adds what the total of a process grew by since its report before,
/// the whole total of a process not seen before or whose total went down, and that the gauges are
/// the last report's.
#[test]
fn each_counter_adds_what_each_processs_total_grew_by() {
    let rig = Rig::new("fs-holds-counters");
    let refused = |rig: &Rig| -> String {
        families(rig)
            .into_iter()
            .find(|line| line.starts_with("tierstore_fs_tree_reads_refused_total{"))
            .and_then(|line| line.rsplit(' ').next().map(str::to_owned))
            .unwrap()
    };
    let steps = [
        (1, 2, "2"),
        (1, 5, "5"),
        (2, 1, "6"),
        (1, 6, "7"),
        (2, 0, "7"),
    ];
    for (process, total, want) in steps {
        rig.cache
            .fs_bounds_reported(report("m", process, [process, 0, 0], [0, 0, total]));
        assert_eq!(refused(&rig), want, "{process} {total}");
    }
    assert!(
        families(&rig).contains(&"tierstore_fs_known_dirs{mount=\"m\"} 2".to_owned()),
        "the gauge is the last report's"
    );
}

/// Asserts that a mount past the bound on the mounts is not kept, and one already kept still is.
#[test]
fn mounts_past_the_bound_are_not_kept() {
    let rig = Rig::new("fs-holds-mounts");
    for at in 0..=MOST_MOUNTS {
        rig.cache
            .fs_bounds_reported(report(&format!("m{at:03}"), 1, [1, 0, 0], [0, 0, 0]));
    }
    let kept = families(&rig)
        .iter()
        .filter(|line| line.starts_with("tierstore_fs_known_dirs{"))
        .count();
    assert_eq!(kept, MOST_MOUNTS);
    rig.cache
        .fs_bounds_reported(report("m000", 1, [9, 0, 0], [0, 0, 0]));
    assert!(families(&rig).contains(&"tierstore_fs_known_dirs{mount=\"m000\"} 9".to_owned()));
}
