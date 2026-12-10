//! The lines said on stderr about the requests that failed with `EIO`, and the count of those not
//! said.
//!
//! A herd of jobs can meet one failure many times at once: every open of a header whose blob
//! cannot be had. So the lines about one tree and one kind of request ([`Failing`]) are said at
//! most once in [`SAY_EVERY_MS`] on the core's clock, each with the count of the failures since the
//! line before that were not said. That count is never lost: the sweep for idle trees
//! (`core/implicit.rs`, every quarter of `fs.tree_idle_secs`, at least a second and at most a
//! minute apart) says the count of every tree whose last line is [`SAY_EVERY_MS`] old, and a tree
//! that leaves memory says its counts as it leaves ([`Lines::unsaid`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::tree_manifest::{EntryKind, TreeDigest, TreeEntry};

use crate::server::local_cache::descriptors::Descriptors;

use super::super::fills::Report;
use super::super::ino;
use super::super::locked;
use super::super::tree::Tree;
use super::{Core, Errno, Loaded};

/// The least time between two lines about the failures of one tree and kind, in milliseconds.
pub(in crate::server::treefs) const SAY_EVERY_MS: u64 = 10_000;

/// What kind of request failed: the lines of each kind are counted apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::server::treefs) enum Failing {
    /// An open of a file: its bytes could not be had (`core/blob.rs`).
    Open,
    /// A read of a file that is open: the cache file could not be read.
    Read,
    /// A read of a tree into memory, or of the table of tree numbers (`core/memory.rs`).
    Tree,
    /// Any other request: a listing, a lookup, a fault the code does not expect.
    Other,
    /// A tree list mapped past `fs.tree_list_ram_bytes` (`core/lists.rs`).
    Lists,
}

impl Failing {
    /// The words of `count` failures of this kind, for the count of those not said.
    fn words(self, count: u64) -> String {
        let (one, many) = match self {
            Self::Open => ("failed open", "failed opens"),
            Self::Read => ("failed read of an open file", "failed reads of open files"),
            Self::Tree => ("failed read", "failed reads"),
            Self::Other => ("other failed request", "other failed requests"),
            Self::Lists => (
                "tree list mapped past the cap",
                "tree lists mapped past the cap",
            ),
        };
        format!("{count} more {}", if count == 1 { one } else { many })
    }
}

/// The line kept of one tree and kind: when it was last said, the failures not said since, and
/// the digest of the tree where it is known.
#[derive(Debug, Default)]
struct Said {
    log: FailLog,
    digest: Option<TreeDigest>,
}

/// The lines of every tree and kind that failed lately, by tree number (0: no tree) and kind.
#[derive(Debug, Default)]
pub(in crate::server::treefs) struct Lines(Mutex<HashMap<(u64, Failing), Said>>);

impl Lines {
    /// Counts one more failure of `what` in the tree `number` (of `digest`, where known) at `now`;
    /// whether to say it, with how many before it were not said (see [`FailLog::failed`]).
    pub(in crate::server::treefs) fn failed(
        &self,
        (number, what): (u64, Failing),
        digest: Option<&TreeDigest>,
        now: u64,
    ) -> Option<u64> {
        let mut lines = locked(&self.0);
        let said = lines.entry((number, what)).or_default();
        if said.digest.is_none() {
            said.digest = digest.copied();
        }
        said.log.failed(now)
    }

    /// [`Lines::failed`] of a failure that is said whatever the time: the first of its file
    /// (`pages.rs`). Where `failed` would say it, it is the line of the interval, with how many
    /// before it were not said; else it is said with none, and counts neither as said nor as not
    /// said.
    pub(in crate::server::treefs) fn failed_first(
        &self,
        key: (u64, Failing),
        digest: Option<&TreeDigest>,
        now: u64,
    ) -> u64 {
        let mut lines = locked(&self.0);
        let said = lines.entry(key).or_default();
        if said.digest.is_none() {
            said.digest = digest.copied();
        }
        said.log.failed_first(now)
    }

    /// The lines of the failures not said: of the tree `only` whatever the time, or, with none, of
    /// every tree whose last line was said [`SAY_EVERY_MS`] or more before `now`. A tree whose
    /// count is said here has its next failure said at once, as if it had none before; so does a
    /// tree with nothing left to say whose last line is that old, which is forgotten.
    pub(in crate::server::treefs) fn unsaid(&self, now: u64, only: Option<u64>) -> Vec<String> {
        let mut out = Vec::new();
        let mut lines = locked(&self.0);
        lines.retain(|&(number, what), said| {
            let due = match only {
                Some(only) => number == only,
                None => said.log.quiet_for(now) >= SAY_EVERY_MS,
            };
            if !due {
                return true;
            }
            let unsaid = said.log.take_unsaid();
            if unsaid > 0 {
                out.push(line((number, what), said.digest.as_ref(), unsaid));
            }
            false
        });
        out.sort();
        out
    }

    /// The trees and kinds that have a line kept.
    #[cfg(test)]
    pub(in crate::server::treefs) fn kept(&self) -> usize {
        locked(&self.0).len()
    }
}

/// The line that says `unsaid` failures of `what` in the tree `number`, of `digest` where known.
fn line((number, what): (u64, Failing), digest: Option<&TreeDigest>, unsaid: u64) -> String {
    let tree = match (number, digest) {
        (0, _) => String::new(),
        (number, Some(digest)) => format!(" of the tree {digest} (number {number})"),
        (number, None) => format!(" of the tree number {number}"),
    };
    format!(
        "tierstore fs: {}{tree} since the last line, not said",
        what.words(unsaid)
    )
}

/// The lines said about the failures of one tree and kind: when the last was said, and how many
/// failures came since.
#[derive(Debug, Default)]
pub(in crate::server::treefs) struct FailLog {
    said: Option<u64>,
    unsaid: u64,
}

impl FailLog {
    /// Counts one more failure at `now`; whether to say it, and how many failures before it were
    /// not said, if none was said in the last [`SAY_EVERY_MS`].
    pub(in crate::server::treefs) fn failed(&mut self, now: u64) -> Option<u64> {
        if self
            .said
            .is_some_and(|said| now.saturating_sub(said) < SAY_EVERY_MS)
        {
            self.unsaid += 1;
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.unsaid))
    }

    /// [`FailLog::failed`] of a failure that is said whatever the time: how many failures before
    /// it were not said, if it is the line of the interval; else none, and it is not counted.
    pub(in crate::server::treefs) fn failed_first(&mut self, now: u64) -> u64 {
        self.failed(now).unwrap_or_else(|| {
            self.unsaid -= 1;
            0
        })
    }

    /// How long before `now` the last line was said; all of `now` if none was.
    pub(in crate::server::treefs) fn quiet_for(&self, now: u64) -> u64 {
        now.saturating_sub(self.said.unwrap_or(0))
    }

    /// The failures not said, which are not counted from now on.
    pub(in crate::server::treefs) fn take_unsaid(&mut self) -> u64 {
        std::mem::take(&mut self.unsaid)
    }
}

impl Core {
    /// Says the line `line` of a failure of `what` in the tree `number` (0: of no tree), of
    /// `digest` where known, at warn, once in [`SAY_EVERY_MS`] for a tree and kind, with the count
    /// of those not said before it; the line is made only if it is said.
    pub(in crate::server::treefs) fn say_failed(
        &self,
        (number, what): (u64, Failing),
        digest: Option<&TreeDigest>,
        line: &dyn Fn() -> String,
    ) {
        if let Some(unsaid) = self.lines.failed((number, what), digest, self.now()) {
            let more = match unsaid {
                0 => String::new(),
                n => format!("; {} since the last line", what.words(n)),
            };
            tracing::warn!("{}{more}", line());
        }
    }

    /// What the thread that detaches idle trees does at each look besides (`core/implicit.rs`):
    /// tells the node how many files of the cache this process holds open and how many opens
    /// failed for lack of descriptors since it started (`descriptors`, for the node's metrics: a
    /// total, so a report lost loses nothing the next one carries; the files open are also the
    /// core's carve-out of the process's descriptors, `Core::charge_descriptors`), and how long its opens took and
    /// how many wait now (`opens`, `core/opens.rs`, totals too), how long the requests of its
    /// frontend took if one was answered since the last look (`requests`, `core/requests.rs`,
    /// totals too), and the tree lists it holds mapped (`treelists`, `core/lists.rs`, the
    /// releases totals too), says the counts of failures
    /// not said whose last line is [`SAY_EVERY_MS`] old, and says the trees in memory if they
    /// changed (`Core::say_memory`, `core/memory.rs`).
    pub(in crate::server::treefs) fn look_around(&self) {
        let held = self.open_descriptors() as u64;
        self.charge_descriptors(held);
        let report = Descriptors {
            mount: self.settings.mount_id.clone(),
            process: u64::from(std::process::id()),
            held,
            short: self.open_files.short(),
        };
        self.fills.report(Report::Descriptors(report));
        self.report_opens();
        self.report_requests();
        self.report_tree_lists();
        self.report_bounds();
        for line in self.lines.unsaid(self.now(), None) {
            tracing::warn!("{line}");
        }
        self.say_memory();
    }
}

impl Core {
    /// What a read of the file `ino` at `offset` that failed for `why` is answered: `EIO`, said on
    /// stderr at warn, once in [`SAY_EVERY_MS`] for a tree (`core/said.rs`), with the tree, the
    /// path of the file in it, its blob and where it is read from, where the tree is in memory
    /// (and, for an entry of a lazy tree, was told of), and the inode alone where it is not. The
    /// kernel is told to drop what it kept of the file (`pages.rs`), and the first such read of
    /// the file since this process last vouched for its pages is said whatever the tree's other
    /// lines: a read that could not be answered whole, short or of bytes that cannot be had, is
    /// said once for every file it touched.
    pub(in crate::server::treefs) fn unreadable(&self, ino: u64, offset: u64, why: &str) -> Errno {
        let found = self.entry_in_memory(ino);
        // An entry of a lazy tree that no tree in memory was told of names no tree: number 0.
        let unknown = if ino::is_lazy(ino) {
            0
        } else {
            ino::split(ino).0
        };
        let number = found.as_ref().map_or(unknown, |(_, number, _)| *number);
        let digest = found.as_ref().map(|(loaded, _, _)| loaded.digest);
        let key = (number, Failing::Read);
        let unsaid = if self.pages.doubt(ino) {
            self.lines.failed_first(key, digest.as_ref(), self.now())
        } else {
            let Some(unsaid) = self.lines.failed(key, digest.as_ref(), self.now()) else {
                return Errno::Io;
            };
            unsaid
        };
        let more = match unsaid {
            0 => String::new(),
            1 => "; 1 more failed read of an open file of this tree since the last line".to_owned(),
            n => format!("; {n} more failed reads of open files of this tree since the last line"),
        };
        let file = self.file_at(ino, offset, found.as_ref());
        tracing::warn!("tierstore fs: cannot read {file}: {why}{more}");
        Errno::Io
    }

    /// The file `ino` at `offset`, as a line names it: its path in its tree, the tree, and its
    /// blob and where it is read from, where `found` has it; else the inode.
    fn file_at(
        &self,
        ino: u64,
        offset: u64,
        found: Option<&(Arc<Loaded>, u64, TreeEntry)>,
    ) -> String {
        let file = found.and_then(|(loaded, number, entry)| {
            let EntryKind::File {
                digest: blob,
                size,
                source,
                ..
            } = &entry.kind
            else {
                return None;
            };
            let from = source.as_ref().map_or_else(
                || format!("{}{blob}", self.fills.objects()),
                |source| format!("{} @ {}", source.key, source.offset),
            );
            Some(format!(
                "{} in the tree {} (number {number}) at {offset}: the blob {blob} of {size} bytes \
                 from {from}",
                entry_path(&loaded.tree, entry),
                loaded.digest,
            ))
        });
        file.unwrap_or_else(|| format!("the inode {ino} at {offset}"))
    }
}

/// The path of `entry` in `tree`, from the root: an entry of a lazy tree is named by its path
/// (`core/lazy.rs`).
pub(super) fn entry_path(tree: &Tree, entry: &TreeEntry) -> String {
    match tree.lazily() {
        Some(_) => entry.name.to_string(),
        None => path_of(tree, entry.index),
    }
}

/// The path of the entry `index` in its tree, from the root: `/a/b/c`.
pub(in crate::server::treefs) fn path_of(tree: &Tree, index: u32) -> String {
    let mut names = Vec::new();
    let mut at = tree.entry(index);
    while let Some(entry) = at {
        if entry.parent.is_some() {
            names.push(entry.name.to_string());
        }
        at = entry.parent.and_then(|parent| tree.entry(parent));
    }
    names.reverse();
    format!("/{}", names.join("/"))
}

#[cfg(test)]
#[path = "said_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "said_core_tests.rs"]
mod core_tests;
