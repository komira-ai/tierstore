//! What the ingest knows of the files of the jobs' directories, with no I/O in it: the digest each
//! committed name was declared with (by a `.part` name the watcher or a scan saw), when a
//! committed name with no declaration was first found, and the files whose put is running.

use std::collections::{BTreeMap, BTreeSet};

use super::GRACE_MS;
use super::bounds::Bounds;
use super::names::JobDir;
use crate::TreeDigest;

/// A file of a job's directory: the directory and the file's name.
pub(super) type FileId = (JobDir, String);

/// What is to be done with a committed file now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Put it, as bytes that must hash to this digest.
    Store(TreeDigest),
    /// Its put is running: nothing.
    Running,
    /// No digest was declared for it yet: look again later.
    Wait,
    /// No digest was declared for it within [`GRACE_MS`] of its first finding: refuse it.
    Refuse,
}

/// The state of the ingest.
///
/// It holds at most `per_job` names of a job's directory and `names` in all, declarations and
/// files waiting for one together ([`Bounds`]). A declaration or a first finding past a bound is
/// not recorded and is counted ([`Ledger::skipped`]): nothing is evicted, since forgetting a
/// declaration would have a valid file refused. The `.part` name and the committed file stay on
/// disk, and the next whole scan offers them again.
#[derive(Debug)]
pub(super) struct Ledger {
    per_job: usize,
    names: usize,
    /// The names not recorded for want of room.
    skipped: u64,
    /// The digest declared for each committed name.
    declared: BTreeMap<FileId, TreeDigest>,
    /// When (on the clock, in milliseconds) each committed file with no declaration was first found.
    undeclared: BTreeMap<FileId, u64>,
    /// The files whose put is running.
    running: BTreeSet<FileId>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self::within(&Bounds::default())
    }
}

/// How many names of `dir` `map` holds, counted up to `most`.
fn held_in<V>(map: &BTreeMap<FileId, V>, dir: &JobDir, most: usize) -> usize {
    map.range((dir.clone(), String::new())..)
        .take_while(|(id, _)| id.0 == *dir)
        .take(most)
        .count()
}

impl Ledger {
    /// An empty ledger that holds what `bounds` allow.
    pub(super) fn within(bounds: &Bounds) -> Self {
        Self {
            per_job: bounds.per_job,
            names: bounds.names,
            skipped: 0,
            declared: BTreeMap::new(),
            undeclared: BTreeMap::new(),
            running: BTreeSet::new(),
        }
    }

    /// Whether a name of `dir` that the ledger does not hold yet may be recorded: neither the
    /// directory nor the ledger is at its bound. Counts the name when not.
    fn room_for(&mut self, dir: &JobDir) -> bool {
        let held = self.declared.len() + self.undeclared.len();
        let of_dir = held_in(&self.declared, dir, self.per_job)
            + held_in(&self.undeclared, dir, self.per_job);
        let room = held < self.names && of_dir < self.per_job;
        if !room {
            self.skipped = self.skipped.saturating_add(1);
        }
        room
    }

    /// Records that `name` of `dir` must hash to `sha256` (the last declaration counts), and
    /// whether a committed file of that name was found waiting for it. A declaration of a name
    /// the ledger does not hold, with the ledger or the directory at its bound, is not recorded.
    pub(super) fn declare(&mut self, dir: &JobDir, name: &str, sha256: TreeDigest) -> bool {
        let id = (dir.clone(), name.to_owned());
        let waiting = self.undeclared.remove(&id).is_some();
        if waiting || self.declared.contains_key(&id) || self.room_for(dir) {
            let _ = self.declared.insert(id, sha256);
        }
        waiting
    }

    /// What to do with the committed file `id`, found at `now`; a file to put is marked running
    /// until [`Ledger::done`].
    pub(super) fn verdict(&mut self, id: &FileId, now: u64) -> Verdict {
        if self.running.contains(id) {
            return Verdict::Running;
        }
        if let Some(sha256) = self.declared.get(id) {
            let _ = self.running.insert(id.clone());
            return Verdict::Store(*sha256);
        }
        if !self.undeclared.contains_key(id) && !self.room_for(&id.0) {
            // Not recorded: it is looked at again at the next scan.
            return Verdict::Wait;
        }
        let first = *self.undeclared.entry(id.clone()).or_insert(now);
        if now.saturating_sub(first) >= GRACE_MS {
            let _ = self.undeclared.remove(id);
            Verdict::Refuse
        } else {
            Verdict::Wait
        }
    }

    /// The put of `id` ended: with `forget`, the file is gone (stored or refused) and its
    /// declaration with it; without, it is kept to be put again.
    pub(super) fn done(&mut self, id: &FileId, forget: bool) {
        let _ = self.running.remove(id);
        if forget {
            let _ = self.declared.remove(id);
        }
    }

    /// Forgets every running put: their run ended, and its puts with it.
    pub(super) fn drop_running(&mut self) {
        self.running.clear();
    }

    /// Whether a put of a file of `dir` is running.
    pub(super) fn busy(&self, dir: &JobDir) -> bool {
        self.running.iter().any(|(of, _)| of == dir)
    }

    /// Keeps only what concerns the directories of `live` (the directories a whole scan found), and
    /// the files whose put is running. An entry of a file that went from a live directory stays
    /// until its directory goes: a few names of each job at most.
    pub(super) fn keep_only(&mut self, live: &BTreeSet<JobDir>) {
        let running = &self.running;
        let kept = |id: &FileId| live.contains(&id.0) || running.contains(id);
        self.declared.retain(|id, _| kept(id));
        self.undeclared.retain(|id, _| kept(id));
    }

    /// The number of names not recorded for want of room so far.
    pub(super) fn skipped(&self) -> u64 {
        self.skipped
    }

    /// The number of declarations held, and of undeclared files waiting.
    pub(super) fn sizes(&self) -> (usize, usize) {
        (self.declared.len(), self.undeclared.len())
    }
}
