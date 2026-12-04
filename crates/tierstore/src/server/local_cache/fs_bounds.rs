//! What the file system's core tells the cache of the maps, permits and buffers it bounds, for the
//! cache's `/metricz`: the directories it knows by inode number, the buffers of its pool of READ
//! replies held now, the read counts it keeps for its log lines, and the reads of trees of
//! manifests that run and that wait for a permit now, and what each bound has done since the
//! process started (`server/treefs/core/bounded.rs`).
//!
//! The core reports, at each look for idle trees, a [`FsBounds`]:
//!
//! - `mount`: the id of the mount, the name it uses in its pins;
//! - `process`: the id of the mount process (its pid);
//! - `gauges`: the directories known, the buffers of the pool of READ replies held, the read
//!   counts kept and the reads of trees of manifests running and waiting for a permit now;
//! - `totals`: since that process started, the times the map of directories was cleared at its
//!   bound, the READs that waited for a buffer of the pool, and the times the map of read counts
//!   was cleared: running totals, so that a report lost loses nothing the next one carries.
//!
//! The node keeps, for each mount, the gauges of the last report and the counters, each grown by
//! what the process's total grew by since its report before, and by the whole total of a process
//! it has not seen (or whose total went down), as the tree lists are (`local_cache/tree_lists.rs`),
//! with the same bounds: [`PROCESSES`] processes a mount and [`MOST_MOUNTS`] mounts.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use super::descriptors::{MOST_MOUNTS, PROCESSES};
use super::{LocalCache, locked};

/// The families, in the order of the gauges and then of the totals of a report.
const GAUGES: [&str; 5] = [
    "tierstore_fs_known_dirs",
    "tierstore_fs_read_buffers_in_use",
    "tierstore_fs_tree_read_counts",
    "tierstore_fs_tree_reads_running",
    "tierstore_fs_tree_reads_waiting",
];
const COUNTERS: [&str; 3] = [
    "tierstore_fs_known_dirs_cleared_total",
    "tierstore_fs_read_buffer_waits_total",
    "tierstore_fs_tree_read_counts_cleared_total",
];

/// What a mount holds in the maps and permits that are bounded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::server) struct FsBounds {
    /// The id of the mount.
    pub mount: String,
    /// The id of the mount process.
    pub process: u64,
    /// The directories known, the buffers of the pool of READ replies held, the read counts kept,
    /// the reads of trees of manifests running and waiting for a permit.
    pub gauges: [u64; 5],
    /// Since the process started: the clears of the map of directories, the READs that waited for
    /// a buffer, and the clears of the map of read counts.
    pub totals: [u64; 3],
}

/// `name` as the value of a label: `\` and `"` escaped.
fn escaped(name: &str) -> String {
    name.replace('\\', "\\\\").replace('"', "\\\"")
}

/// What one mount reported.
#[derive(Debug, Default)]
struct Mount {
    /// The gauges of the last report.
    gauges: [u64; 5],
    /// What the totals of its processes grew by, in all.
    counters: [u64; 3],
    /// The last totals of each of its latest processes, the latest last.
    processes: Vec<(u64, [u64; 3])>,
}

/// The reports of the mounts of one cache.
#[derive(Debug, Default)]
pub(super) struct Bounds {
    mounts: Mutex<BTreeMap<String, Mount>>,
}

impl Bounds {
    /// Takes the report: the gauges of its mount, and what the totals of its process grew by
    /// added (module docs).
    fn reported(&self, report: FsBounds) {
        let mut mounts = locked(&self.mounts);
        if !mounts.contains_key(&report.mount) && mounts.len() >= MOST_MOUNTS {
            return;
        }
        let mount = mounts.entry(report.mount).or_default();
        mount.gauges = report.gauges;
        let seen = mount
            .processes
            .iter()
            .position(|(process, _)| *process == report.process);
        let before = seen.map(|at| mount.processes.remove(at).1);
        for (at, now) in report.totals.into_iter().enumerate() {
            let grew = match before {
                Some(before) if now >= before[at] => now - before[at],
                _ => now,
            };
            mount.counters[at] = mount.counters[at].saturating_add(grew);
        }
        mount.processes.push((report.process, report.totals));
        if mount.processes.len() > PROCESSES {
            let _ = mount.processes.remove(0);
        }
    }

    /// The families in the Prometheus text format, the mounts in the order of their ids.
    pub(super) fn render(&self) -> String {
        let mounts = locked(&self.mounts);
        let mut text = String::new();
        for (kind, names) in [("gauge", &GAUGES[..]), ("counter", &COUNTERS[..])] {
            for (at, name) in names.iter().enumerate() {
                let _ = writeln!(text, "# TYPE {name} {kind}");
                for (id, mount) in mounts.iter() {
                    let value = if kind == "gauge" {
                        mount.gauges[at]
                    } else {
                        mount.counters[at]
                    };
                    let _ = writeln!(text, "{name}{{mount=\"{}\"}} {value}", escaped(id));
                }
            }
        }
        text
    }
}

impl LocalCache {
    /// A mount reported the maps and permits it bounds.
    pub(in crate::server) fn fs_bounds_reported(&self, report: FsBounds) {
        self.inner.starts.fs_bounds.reported(report);
    }
}

#[cfg(test)]
#[path = "fs_bounds_tests.rs"]
mod tests;
