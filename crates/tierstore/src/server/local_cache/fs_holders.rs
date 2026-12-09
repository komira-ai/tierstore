//! What the file system's core tells the cache of the holders it bounds by a count, for the cache's
//! `/metricz`: the threads of the control socket's connections, of the prefetches and of the
//! commits of renames, the failures a tree keeps for its attachments, the attachments of runs, the
//! trees in memory and the tree numbers given (`server/treefs/core/holders.rs`,
//! `server/treefs/core/idle_cap.rs`), and the tables of the put directory
//! (`server/treefs/put/bounds.rs`).
//!
//! The core reports one [`HolderReport`] whenever a holder's count or its refusals change:
//!
//! - `mount`: the id of the mount, the name it uses in its pins;
//! - `process`: the id of the mount process (its pid);
//! - `holder`: which holder;
//! - `held`: how many it holds now, and `limit`: the most it holds;
//! - `refused`: since that process started, how many it did not take (a prefetch not started, a
//!   failure counted and not kept, an attach refused; the control connections and the commits of
//!   renames wait at their bound instead, so theirs stays 0): a running total, so that a report that
//!   was lost loses nothing the next one carries.
//!
//! The node keeps, for each mount and holder, the gauges of the last report and a counter grown by
//! what the process's total grew by since its report before, and by the whole total of a process
//! it has not seen (or whose total went down), as `tree_lists` does, with the bound of
//! [`MOST_MOUNTS`] mounts. The report is advice: it reaches the cache's counts at once, on the
//! caller's thread.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use super::descriptors::MOST_MOUNTS;
use super::{LocalCache, locked};

/// The families, each with a `# TYPE` line, written out for `docs/metrics.md`.
const HELD: &str = "tierstore_fs_holder_held";
const LIMIT: &str = "tierstore_fs_holder_limit";
const REFUSED: &str = "tierstore_fs_holder_refused_total";

/// A holder the core bounds by a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::server) enum Holder {
    /// The failures a tree keeps for its attachments (`server/treefs/attach.rs`).
    AttachFailures,
    /// The attachments of runs, a tree each, that the mount keeps: `refused` counts the attaches
    /// refused at the limit (`server/treefs/attach.rs`).
    Attachments,
    /// The connections the control socket serves, a thread each (`server/treefs/control.rs`).
    ControlConnections,
    /// The bytes of the trees in memory that no run holds, those only a lookup attached included:
    /// `refused` counts the trees taken out of memory for the bound
    /// (`server/treefs/core/idle_cap.rs`).
    IdleTreeBytes,
    /// The bytes of the idle trees that only a lookup attached, which the bound of the idle trees
    /// counts: `refused` counts the trees taken out of memory with their attachment ended
    /// (`server/treefs/core/idle_cap.rs`).
    ImplicitTreeBytes,
    /// The prefetches that run, a thread each (`server/treefs/core/prefetch.rs`).
    PrefetchThreads,
    /// The commits of renames that run, a thread each (`server/treefs/put/space_rename.rs`).
    PutCommits,
    /// The committed names the put directory's store shows, `refused` counting those evicted for
    /// the bound (`server/treefs/put/bounds.rs`).
    PutCommitted,
    /// The directories the put directory told the kernel of, `refused` counting the new ones it
    /// did not tell of (`server/treefs/put/bounds.rs`).
    PutDirs,
    /// The directories the put directory let go of while the kernel may hold them and keeps a
    /// record of, so that a request by number tells of them again; `refused` counting every
    /// directory let go of (`server/treefs/put/let_go.rs`).
    PutDirsLetGo,
    /// The most entries one listing call of the put directory gave, `refused` counting the calls
    /// that stopped at the limit (`server/treefs/put/bounds.rs`).
    PutReaddirItems,
    /// The staged files of the put directory's store, `refused` counting the creates it refused
    /// (`server/treefs/put/bounds.rs`).
    PutStaged,
    /// The bytes of every tree in memory, which no limit holds (`limit` 0): what a run attaches is
    /// bounded by its attachments (`server/treefs/core/idle_cap.rs`).
    TreeHeapBytes,
    /// The tree numbers the table has given, against the numbers there are: none is taken back,
    /// for a number is an inode number the kernel may hold (`server/treefs/table.rs`).
    TreeNumbers,
    /// The most pinned blobs one tree in memory records, `refused` counting those not recorded
    /// (`server/treefs/core/loaded.rs`).
    TreePins,
    /// The most spans one tree in memory keeps, `refused` counting those not kept
    /// (`server/treefs/core/loaded.rs`).
    TreeSpans,
    /// The trees in memory, which no limit holds (`limit` 0)
    /// (`server/treefs/core/idle_cap.rs`).
    TreesInMemory,
}

impl Holder {
    /// The value of the `holder` label.
    pub(in crate::server) fn label(self) -> &'static str {
        match self {
            Self::AttachFailures => "attach_failures",
            Self::Attachments => "attachments",
            Self::ControlConnections => "control_connections",
            Self::IdleTreeBytes => "idle_tree_bytes",
            Self::ImplicitTreeBytes => "implicit_tree_bytes",
            Self::PrefetchThreads => "prefetch_threads",
            Self::PutCommits => "put_commits",
            Self::PutCommitted => "put_committed",
            Self::PutDirs => "put_dirs",
            Self::PutDirsLetGo => "put_dirs_let_go",
            Self::PutReaddirItems => "put_readdir_items",
            Self::PutStaged => "put_staged",
            Self::TreeHeapBytes => "tree_heap_bytes",
            Self::TreeNumbers => "tree_numbers",
            Self::TreePins => "tree_pins",
            Self::TreeSpans => "tree_spans",
            Self::TreesInMemory => "trees_in_memory",
        }
    }
}

/// What a mount reported of one holder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct HolderReport {
    /// The id of the mount.
    pub mount: String,
    /// The id of the mount process.
    pub process: u64,
    /// Which holder.
    pub holder: Holder,
    /// How many it holds now.
    pub held: u64,
    /// The most it holds.
    pub limit: u64,
    /// Since the process started: how many it did not take.
    pub refused: u64,
}

/// `name` as the value of a label: `\` and `"` escaped.
fn escaped(name: &str) -> String {
    name.replace('\\', "\\\\").replace('"', "\\\"")
}

/// What one mount reported of one holder.
#[derive(Debug, Default)]
struct Entry {
    held: u64,
    limit: u64,
    /// What the totals of its processes grew by, in all.
    refused: u64,
    /// The process of the last report and its total.
    last: Option<(u64, u64)>,
}

/// The reports of the mounts of one cache.
#[derive(Debug, Default)]
pub(super) struct Holders {
    entries: Mutex<BTreeMap<(String, Holder), Entry>>,
}

impl Holders {
    /// Takes the report: the gauges of its holder, and what the total of its process grew by
    /// added.
    fn reported(&self, report: HolderReport) {
        let mut entries = locked(&self.entries);
        let key = (report.mount, report.holder);
        if !entries.keys().any(|(mount, _)| *mount == key.0) {
            let mounts: std::collections::BTreeSet<&String> =
                entries.keys().map(|(mount, _)| mount).collect();
            if mounts.len() >= MOST_MOUNTS {
                return;
            }
        }
        let entry = entries.entry(key).or_default();
        entry.held = report.held;
        entry.limit = report.limit;
        let grew = match entry.last {
            Some((process, before)) if process == report.process && report.refused >= before => {
                report.refused - before
            }
            _ => report.refused,
        };
        entry.refused = entry.refused.saturating_add(grew);
        entry.last = Some((report.process, report.refused));
    }

    /// The three families in the Prometheus text format, the series in the order of the mounts'
    /// ids and the holders' labels.
    pub(super) fn render(&self) -> String {
        let entries = locked(&self.entries);
        let mut text = String::new();
        for (name, kind) in [(HELD, "gauge"), (LIMIT, "gauge"), (REFUSED, "counter")] {
            let _ = writeln!(text, "# TYPE {name} {kind}");
            let mut ordered: Vec<_> = entries.iter().collect();
            ordered.sort_by_key(|((mount, holder), _)| (mount.clone(), holder.label()));
            for ((mount, holder), entry) in ordered {
                let value = match name {
                    HELD => entry.held,
                    LIMIT => entry.limit,
                    _ => entry.refused,
                };
                let _ = writeln!(
                    text,
                    "{name}{{mount=\"{}\",holder=\"{}\"}} {value}",
                    escaped(mount),
                    holder.label()
                );
            }
        }
        text
    }
}

impl LocalCache {
    /// A mount reported one of the holders it bounds.
    pub(in crate::server) fn holder_reported(&self, report: HolderReport) {
        self.inner.starts.holders.reported(report);
    }
}

#[cfg(test)]
#[path = "fs_holders_tests.rs"]
mod tests;
