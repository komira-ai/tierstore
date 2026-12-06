//! What the core reports of its bounded maps, permits and buffers, as the cache counts and renders it: the
//! gauges taking the last report, the counters adding what each process's totals grew by, the
//! families in the order of the mounts, and the bound on the mounts.

use super::{FsBounds, MOST_MOUNTS, PROCESSES};
use crate::server::local_cache::testing::Rig;

fn report(mount: &str, process: u64, gauges: [u64; 5], totals: [u64; 3]) -> FsBounds {
    FsBounds {
        mount: mount.to_owned(),
        process,
        gauges,
        totals,
    }
}

/// The lines of the families of the core's bounds in the cache's `/metricz` text.
fn families(rig: &Rig) -> Vec<String> {
    rig.cache
        .metrics()
        .lines()
        .filter(|line| {
            [
                "tierstore_fs_known_dirs",
                "tierstore_fs_read_buffer",
                "tierstore_fs_tree_read_counts",
                "tierstore_fs_tree_reads_",
            ]
            .iter()
            .any(|name| line.contains(name))
        })
        .map(str::to_owned)
        .collect()
}

/// Asserts the families exactly: each with its `# TYPE` line before any mount reported, then
/// the gauges of each mount's last report and its counters, the mounts in the order of their ids,
/// a label value escaped.
#[test]
fn the_families_render_each_mount_in_the_order_of_their_ids() {
    let rig = Rig::new("fs-holds-render");
    assert_eq!(
        families(&rig),
        [
            "# TYPE tierstore_fs_known_dirs gauge",
            "# TYPE tierstore_fs_read_buffers_in_use gauge",
            "# TYPE tierstore_fs_tree_read_counts gauge",
            "# TYPE tierstore_fs_tree_reads_running gauge",
            "# TYPE tierstore_fs_tree_reads_waiting gauge",
            "# TYPE tierstore_fs_known_dirs_cleared_total counter",
            "# TYPE tierstore_fs_read_buffer_waits_total counter",
            "# TYPE tierstore_fs_tree_read_counts_cleared_total counter",
        ]
    );
    rig.cache
        .fs_bounds_reported(report("z\"", 1, [2, 8, 3, 4, 7], [5, 9, 6]));
    rig.cache
        .fs_bounds_reported(report("a", 2, [1, 3, 0, 2, 0], [0, 4, 1]));
    assert_eq!(
        families(&rig),
        [
            "# TYPE tierstore_fs_known_dirs gauge",
            "tierstore_fs_known_dirs{mount=\"a\"} 1",
            "tierstore_fs_known_dirs{mount=\"z\\\"\"} 2",
            "# TYPE tierstore_fs_read_buffers_in_use gauge",
            "tierstore_fs_read_buffers_in_use{mount=\"a\"} 3",
            "tierstore_fs_read_buffers_in_use{mount=\"z\\\"\"} 8",
            "# TYPE tierstore_fs_tree_read_counts gauge",
            "tierstore_fs_tree_read_counts{mount=\"a\"} 0",
            "tierstore_fs_tree_read_counts{mount=\"z\\\"\"} 3",
            "# TYPE tierstore_fs_tree_reads_running gauge",
            "tierstore_fs_tree_reads_running{mount=\"a\"} 2",
            "tierstore_fs_tree_reads_running{mount=\"z\\\"\"} 4",
            "# TYPE tierstore_fs_tree_reads_waiting gauge",
            "tierstore_fs_tree_reads_waiting{mount=\"a\"} 0",
            "tierstore_fs_tree_reads_waiting{mount=\"z\\\"\"} 7",
            "# TYPE tierstore_fs_known_dirs_cleared_total counter",
            "tierstore_fs_known_dirs_cleared_total{mount=\"a\"} 0",
            "tierstore_fs_known_dirs_cleared_total{mount=\"z\\\"\"} 5",
            "# TYPE tierstore_fs_read_buffer_waits_total counter",
            "tierstore_fs_read_buffer_waits_total{mount=\"a\"} 4",
            "tierstore_fs_read_buffer_waits_total{mount=\"z\\\"\"} 9",
            "# TYPE tierstore_fs_tree_read_counts_cleared_total counter",
            "tierstore_fs_tree_read_counts_cleared_total{mount=\"a\"} 1",
            "tierstore_fs_tree_read_counts_cleared_total{mount=\"z\\\"\"} 6",
        ]
    );
}

/// Asserts that each counter adds what the total of a process grew by since its report before,
/// the whole total of a process not seen before or whose total went down, and that the gauges are
/// the last report's.
#[test]
fn each_counter_adds_what_each_processs_total_grew_by() {
    let rig = Rig::new("fs-holds-counters");
    let cleared = |rig: &Rig| -> String {
        families(rig)
            .into_iter()
            .find(|line| line.starts_with("tierstore_fs_tree_read_counts_cleared_total{"))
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
            .fs_bounds_reported(report("m", process, [process, 0, 0, 0, 0], [0, 0, total]));
        assert_eq!(cleared(&rig), want, "{process} {total}");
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
            .fs_bounds_reported(report(&format!("m{at:03}"), 1, [1, 0, 0, 0, 0], [0, 0, 0]));
    }
    let kept = families(&rig)
        .iter()
        .filter(|line| line.starts_with("tierstore_fs_known_dirs{"))
        .count();
    assert_eq!(kept, MOST_MOUNTS);
    rig.cache
        .fs_bounds_reported(report("m000", 1, [9, 0, 0, 0, 0], [0, 0, 0]));
    assert!(families(&rig).contains(&"tierstore_fs_known_dirs{mount=\"m000\"} 9".to_owned()));
}

/// Asserts that a mount keeps the last totals of its latest processes only: a process the node
/// stopped keeping, past the bound on the processes of a mount, counts its whole total again when
/// it reports.
#[test]
fn a_process_past_the_bound_of_a_mount_counts_its_whole_total_again() {
    let rig = Rig::new("fs-holds-processes");
    let cleared = |rig: &Rig| -> String {
        families(rig)
            .into_iter()
            .find(|line| line.starts_with("tierstore_fs_tree_read_counts_cleared_total{"))
            .and_then(|line| line.rsplit(' ').next().map(str::to_owned))
            .unwrap()
    };
    let processes = u64::try_from(PROCESSES).unwrap();
    for process in 1..=processes + 1 {
        rig.cache
            .fs_bounds_reported(report("m", process, [0, 0, 0, 0, 0], [0, 0, 1]));
    }
    assert_eq!(cleared(&rig), (processes + 1).to_string());
    rig.cache
        .fs_bounds_reported(report("m", 1, [0, 0, 0, 0, 0], [0, 0, 1]));
    assert_eq!(cleared(&rig), (processes + 2).to_string());
}
