//! The bounds of the tables the put directory keeps in memory, and what it tells the node of
//! them (`local_cache/fs_holders.rs`, the `put_*` holders).
//!
//! - [`MOST_READDIR_ITEMS`]: the entries one READDIR or READDIRPLUS call lists.
//! - [`MOST_STAGED`]: the staged files of the store, each with an open descriptor (the budget of
//!   the store's manager, `store_limits.rs`).
//! - [`MOST_COMMITTED`]: the committed names the store shows until their TTL (likewise).
//! - [`MOST_PUT_DIRS`]: the directories the kernel was told of.
//!
//! Each is a constant of the release, not a key of the file. At a bound nothing is dropped
//! silently: a listing stops at a short page that is not the end, a create is refused with the
//! errno of the directory's own quota (`EDQUOT`), a commit evicts the oldest committed names (one
//! and a small batch more), and a new directory lets go of the least recently named that may go
//! (likewise), or, when none may, is told `ENOENT` (a `mkdir`, `EDQUOT`); each is counted.

#[cfg(any(target_os = "linux", test))]
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[cfg(any(target_os = "linux", test))]
use tierstore_limits::Resource;

#[cfg(any(target_os = "linux", test))]
use super::store::Table;

/// The most entries, `.` and `..` included, one call of `readdir` gives: 4096. An entry is a name
/// of up to 255 bytes and its attributes (about 400 bytes with the copy of the store's listing,
/// inferred), so a page is at most about 1.6 MiB however many names the directory has. A kernel
/// reply holds far fewer (a 128 KiB reply is about 1,000 entries of 120 bytes); a call that stops at
/// the bound gives a short page that is not the end, and the kernel asks again from the last
/// position it was given.
#[cfg(any(target_os = "linux", test))]
pub(super) const MOST_READDIR_ITEMS: usize = 4096;

/// The most staged files the store holds: 131,072. Each is an entry in four maps and one open
/// descriptor (the unit allows 1,048,576, so this is an eighth of them), about 500 bytes of heap
/// (65 MiB in all, inferred). A healthy job commits or removes its files within minutes, so a node
/// that takes 300 job starts a minute holds a few tens of thousands at the most; a runaway that
/// stages and never ends a file reaches the bound in minutes, not in the 12 hours of the stage TTL.
/// It is the budget of staged files of the store's manager unless the process carved fewer
/// descriptors out for them (an eighth of its descriptors, `server/limits.rs`). Past it a create is
/// refused with the errno `max_dir_files` gives (`EDQUOT`) and a text that names the budget, what
/// is held and what was needed, before a file or a journal line is written, and a file's end (an
/// unlink, a commit, the sweep) makes room. A start keeps every staged file it finds, over the
/// budget if they are more.
pub(super) const MOST_STAGED: usize = 131_072;

/// The most committed names the store holds: 262,144. A committed name stays 10 minutes
/// (`fs.put.committed_ttl_secs`), so 300 job starts a minute leave the names of 3,000 jobs, at about
/// 87 names each (an assumption, not a measure: the count of a job's files is the job's); each is a
/// small entry (about 300 bytes, 80 MiB in all, inferred). It is the budget of committed names of
/// the store's manager: past it a commit first evicts the oldest committed names (one and a small
/// batch more, never below 80% of it), which a lookup then answers as ones that expired
/// (`ENOENT`); no commit is refused for it. A sweep that finds more than 90% of it evicts the
/// oldest down to 80%.
pub(super) const MOST_COMMITTED: usize = 262_144;

/// The most directories the kernel is told of at once: 65,536, each about 200 bytes with the order
/// of its last naming (13 MiB in all, inferred). The kernel sends a FORGET for a directory only
/// when it evicts it, which a node with free memory may never do, so the table does not wait for
/// one: a new directory past the bound lets go of the least recently named directories (one and a
/// small batch more) whose answer stays the same without them (nothing of the store at or below it,
/// not the prefix or above it; `space_dirs.rs`), and a sweep lets go of those no request named for
/// the stage TTL. A directory let go of is kept in a record of its own (`let_go.rs`, bounded by 48
/// hours and 524,288 directories), from which a request by its number or a lookup of its path tells
/// of it again as it was, under the number it had. Only when no directory may go is a lookup of a
/// new one answered that the name is not there (`ENOENT`), a `mkdir` `EDQUOT`; a directory already
/// told of is never refused. The bound is the backstop of a burst between two sweeps: a sweep that
/// finds the table above its high mark ([`PUT_DIRS_HIGH_PERCENT`]) first lets go of the least
/// recently named directories that may go, however far back, down to its low mark
/// ([`PUT_DIRS_LOW_PERCENT`]).
#[cfg(any(target_os = "linux", test))]
pub(super) const MOST_PUT_DIRS: usize = 65_536;

/// The share of the directories' bound, in percent, above which a sweep lets go of the least
/// recently named directories that may go (`space_dirs.rs`): 90, so 58,982 of [`MOST_PUT_DIRS`].
/// The table keeps room below its bound this way, so that a job start between two sweeps neither
/// lets go of a directory under the lock nor finds the bound with none that may go.
#[cfg(any(target_os = "linux", test))]
pub(super) const PUT_DIRS_HIGH_PERCENT: usize = 90;

/// The share of the directories' bound, in percent, that a sweep above the high mark
/// ([`PUT_DIRS_HIGH_PERCENT`]) brings the table down to: 80, so 52,428 of [`MOST_PUT_DIRS`].
#[cfg(any(target_os = "linux", test))]
pub(super) const PUT_DIRS_LOW_PERCENT: usize = 80;

/// What one bounded table holds now.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Gauge {
    /// What it holds.
    pub held: usize,
    /// The most it holds.
    pub limit: usize,
    /// Since the start: how many it did not take or took out.
    pub refused: u64,
}

/// What the listings of a put directory held: the most entries one call gave, and the calls that
/// stopped at the limit.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
pub(super) struct Listings {
    /// The most entries a call gives ([`MOST_READDIR_ITEMS`]; a test lowers it, through the
    /// shared space).
    limit: AtomicUsize,
    most: AtomicUsize,
    cut: AtomicU64,
}

#[cfg(any(target_os = "linux", test))]
impl Listings {
    /// Listings that give at most [`MOST_READDIR_ITEMS`] entries a call, none given yet.
    pub(super) fn new() -> Self {
        Self {
            limit: AtomicUsize::new(MOST_READDIR_ITEMS),
            most: AtomicUsize::new(0),
            cut: AtomicU64::new(0),
        }
    }

    /// The most entries a call gives.
    pub(super) fn limit(&self) -> usize {
        self.limit.load(Ordering::Acquire)
    }

    /// Sets the most entries a call gives, for the tests that reach it.
    #[cfg(test)]
    pub(super) fn set_limit(&self, limit: usize) {
        self.limit.store(limit, Ordering::Release);
    }

    /// Notes a call that gave `items` entries, and `cut` if it stopped at the limit. Gives whether
    /// the gauge changed.
    pub(super) fn noted(&self, items: usize, cut: bool) -> bool {
        let before = self.most.fetch_max(items, Ordering::AcqRel);
        if cut {
            let _ = self.cut.fetch_add(1, Ordering::AcqRel);
        }
        cut || items > before
    }

    /// The gauge: the most entries one call gave, its limit, and the calls that were cut.
    pub(super) fn gauge(&self) -> Gauge {
        Gauge {
            held: self.most.load(Ordering::Acquire),
            limit: self.limit(),
            refused: self.cut.load(Ordering::Acquire),
        }
    }
}

#[cfg(any(target_os = "linux", test))]
impl Table {
    /// What the staged files hold now: the manager's numbers; `refused` counts the creates
    /// refused for the budget.
    pub(super) fn staged_gauge(&self) -> Gauge {
        let row = self.limits.row(Resource::StagedFiles);
        Gauge {
            held: usize::try_from(row.held).unwrap_or(usize::MAX),
            limit: usize::try_from(row.budget).unwrap_or(usize::MAX),
            refused: row.refusals,
        }
    }

    /// What the committed names hold now; `refused` counts those evicted for the budget.
    pub(super) fn committed_gauge(&self) -> Gauge {
        let row = self.limits.row(Resource::CommittedNames);
        Gauge {
            held: usize::try_from(row.held).unwrap_or(usize::MAX),
            limit: usize::try_from(row.budget).unwrap_or(usize::MAX),
            refused: self.committed_evicted,
        }
    }
}
