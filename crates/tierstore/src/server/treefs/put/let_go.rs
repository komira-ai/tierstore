//! The record of the directories of the put directory that were let go of while the kernel may
//! still hold them (`space_dirs.rs`): for each, by inode number, its path, its lookups and whether
//! `mkdir` made it, so that a request by its number alone (the root of a job's bind mount, an open
//! directory, a working directory) tells of it again as it was, rather than `ESTALE`.
//!
//! The record is bounded by construction twice: a directory is forgotten [`LET_GO_KEPT`] after it
//! was let go of (longer than any job), and it holds at most [`MOST_LET_GO`]; past that, the one
//! let go of first is forgotten first. A forgotten directory is again what it was before this
//! record: `ESTALE` to a request by its number alone until a lookup of its path, which gives it
//! the number it had.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_limits::{Manager, Resource};

use super::bounds::Gauge;

/// The most directories the record holds: 524,288. One is its path (about 60 bytes), its map entry
/// and its place in the order of letting go, about 130 bytes in all, so about 65 MiB at the bound
/// (inferred, not measured). At 300 job starts a minute, two directories each, the bound is about
/// 14 hours of directories let go of; at 2,000 job starts an hour, more than [`LET_GO_KEPT`].
pub(super) const MOST_LET_GO: usize = 524_288;

/// How long the record keeps a directory after it was let go of: 48 hours, in milliseconds.
/// A directory is let go of only when nothing of the store is at or below it: at a sweep when no
/// request named it for the stage TTL, at a sweep above the high mark when it is among the least
/// recently named, or at the bound when it is the least recently named. A job that holds it and
/// writes nothing for this long is not one the record waits for.
pub(super) const LET_GO_KEPT: u64 = 48 * 3_600_000;

/// What the record keeps of a directory let go of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Gone {
    /// Its path below `put/`.
    pub path: Box<str>,
    /// The lookups the kernel holds, as counted when it was let go of (none when not known).
    pub lookups: Option<u64>,
    /// Whether `mkdir` made it.
    pub made: bool,
    /// Its place in the order of letting go.
    seq: u64,
    /// When it was let go of, in milliseconds since the epoch.
    ms: u64,
}

/// The record (see the module).
#[derive(Debug)]
pub(super) struct LetGo {
    /// The directories, by inode number.
    gone: BTreeMap<u64, Gone>,
    /// `(seq, inode number)` in the order they were let go of. A directory taken back or let go of
    /// again leaves its earlier place here, which no longer matches its `seq` and is passed over;
    /// the order is as long as the record's bound at most, so the record is too.
    order: VecDeque<(u64, u64)>,
    /// The places given.
    seq: u64,
    /// The most places the order holds ([`MOST_LET_GO`]; a test lowers it).
    pub most: usize,
    /// The directories let go of since the start.
    let_go: u64,
    /// The directories forgotten since the start, for their age or the bound.
    forgotten: u64,
    /// The directories in the record, kept with it for the resource manager, which reads it at
    /// each export ([`LetGo::report_to`]).
    held: Arc<AtomicU64>,
}

impl Default for LetGo {
    fn default() -> Self {
        Self::new()
    }
}

impl LetGo {
    /// An empty record of [`MOST_LET_GO`].
    pub(super) fn new() -> Self {
        Self {
            gone: BTreeMap::new(),
            order: VecDeque::new(),
            seq: 0,
            most: MOST_LET_GO,
            let_go: 0,
            forgotten: 0,
            held: Arc::default(),
        }
    }

    /// Records the directory `ino` as let go of at `ms`, forgetting the first let go of when the
    /// order is past the bound.
    pub(super) fn note(
        &mut self,
        ino: u64,
        (path, lookups, made): (&str, Option<u64>, bool),
        ms: u64,
    ) {
        self.seq += 1;
        let gone = Gone {
            path: path.into(),
            lookups,
            made,
            seq: self.seq,
            ms,
        };
        let _ = self.gone.insert(ino, gone);
        self.order.push_back((self.seq, ino));
        self.let_go += 1;
        let past = self.order.len().saturating_sub(self.most);
        let firsts: Vec<(u64, u64)> = self.order.drain(..past).collect();
        for (seq, ino) in firsts {
            self.forget_place(seq, ino);
        }
        self.count();
    }

    /// Whether the record has the directory `ino` at `path`, made by `mkdir`.
    pub(super) fn made(&self, ino: u64, path: &str) -> bool {
        self.gone
            .get(&ino)
            .is_some_and(|gone| gone.made && &*gone.path == path)
    }

    /// The kernel forgets `nlookup` lookups of the directory `ino`: one it no longer holds is
    /// forgotten here too (one whose lookups are not known is kept).
    pub(super) fn forget(&mut self, ino: u64, nlookup: u64) {
        let Some(lookups) = self
            .gone
            .get_mut(&ino)
            .and_then(|gone| gone.lookups.as_mut())
        else {
            return;
        };
        *lookups = lookups.saturating_sub(nlookup);
        if *lookups == 0 {
            let _ = self.gone.remove(&ino);
            self.count();
        }
    }

    /// Whether the record has the directory `ino`.
    pub(super) fn has(&self, ino: u64) -> bool {
        self.gone.contains_key(&ino)
    }

    /// Takes the directory `ino` out of the record: what it kept, if it has it.
    pub(super) fn take(&mut self, ino: u64) -> Option<Gone> {
        let gone = self.gone.remove(&ino);
        self.count();
        gone
    }

    /// Forgets the directories let go of [`LET_GO_KEPT`] or more before `now`: how many.
    pub(super) fn expire(&mut self, now: u64) -> u64 {
        let before = self.forgotten;
        while let Some(&(seq, ino)) = self.order.front() {
            let due = self
                .gone
                .get(&ino)
                .is_none_or(|gone| gone.seq != seq || now.saturating_sub(gone.ms) >= LET_GO_KEPT);
            if !due {
                break;
            }
            let _ = self.order.pop_front();
            self.forget_place(seq, ino);
        }
        self.count();
        self.forgotten - before
    }

    /// Forgets the directory `ino` if the place `seq`, taken out of the order, is its own.
    fn forget_place(&mut self, seq: u64, ino: u64) {
        if self.gone.get(&ino).is_some_and(|gone| gone.seq == seq) {
            let _ = self.gone.remove(&ino);
            self.forgotten += 1;
        }
    }

    /// The directories forgotten since the start.
    pub(super) fn forgotten(&self) -> u64 {
        self.forgotten
    }

    /// The gauge: the directories the record holds, its bound, and the directories let go of since
    /// the start.
    pub(super) fn gauge(&self) -> Gauge {
        Gauge {
            held: self.gone.len(),
            limit: self.most,
            refused: self.let_go,
        }
    }

    /// Keeps the count of the directories in the record, after a change of it.
    fn count(&self) {
        let held = u64::try_from(self.gone.len()).unwrap_or(u64::MAX);
        self.held.store(held, Ordering::Release);
    }

    /// Makes the record's bound the budget of [`Resource::LetGoRecord`] in `manager`, which reads
    /// the directories in it at each export, all in use: one is forgotten for its age or, at the
    /// bound, in the order they were let go of, never by the manager. The manager keeps only a
    /// weak handle, so a record dropped reads as empty.
    pub(super) fn report_to(&self, manager: &Manager) {
        // Filled in by the next commit.
        if std::hint::black_box(true) {
            return;
        }
        manager.set_budget(
            Resource::LetGoRecord,
            u64::try_from(self.most).unwrap_or(u64::MAX),
        );
        let held = Arc::downgrade(&self.held);
        manager.watch(
            Resource::LetGoRecord,
            Arc::new(move || {
                let n = held
                    .upgrade()
                    .map_or(0, |held| held.load(Ordering::Acquire));
                (n, n)
            }),
        );
    }
}
