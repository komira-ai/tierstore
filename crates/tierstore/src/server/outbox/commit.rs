//! The group commit of the lanes (6.2): no timer; one round at a time, which syncs every lane
//! file written since the round before (one `fdatasync` per file, in parallel); a record written
//! while a round runs is in the next one, which starts as soon as the one before ends. The
//! writer of a `disk` record waits for the round that covers it, and the first such writer to
//! find no round running runs the next one itself, so one writer alone pays one sync and many
//! share one round.
//!
//! A sync that fails fails every writer of its round, and every later wait and record: after a
//! failed `fdatasync` the kernel may have dropped the file's dirty pages, so the device is not
//! trusted again until the process restarts (6.2). Every file of the round is synced even after
//! one fails, and the files whose sync failed are kept ([`GroupCommit::failed_files`]): the outbox
//! reads their records back (`node::lost`).

use std::collections::BTreeSet;
use std::io;
use std::sync::{Condvar, Mutex};

use super::files::{LaneFiles, LaneName};
use super::{LaneError, lock, wait};

/// The round of the group commit that makes a record's lane file durable: the record's writer
/// waits for it ([`GroupCommit::wait`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Round(pub(crate) u64);

/// The first round whose sync failed.
#[derive(Debug, Clone)]
struct Failure {
    round: u64,
    /// The first file whose sync failed, and why.
    file: LaneName,
    cause: String,
    /// Every file of the round whose sync failed.
    files: Vec<LaneName>,
}

impl Failure {
    fn error(&self) -> LaneError {
        LaneError::SyncFailed {
            file: self.file,
            cause: self.cause.clone(),
        }
    }
}

#[derive(Debug, Default)]
struct Rounds {
    /// The files written since the last round started: at most every lane file there is.
    dirty: BTreeSet<LaneName>,
    running: bool,
    /// The rounds started and finished; they finish in order.
    started: u64,
    finished: u64,
    failed: Option<Failure>,
    /// The callers waiting for the round running to end.
    waiting: usize,
}

/// The group commit of one outbox's lanes.
#[derive(Debug)]
pub(crate) struct GroupCommit {
    rounds: Mutex<Rounds>,
    ended: Condvar,
    /// The most threads a round syncs with: the number of lanes.
    workers: usize,
}

impl GroupCommit {
    /// A group commit that syncs with up to `workers` threads at once.
    pub(crate) fn new(workers: usize) -> Self {
        Self {
            rounds: Mutex::new(Rounds::default()),
            ended: Condvar::new(),
            workers: workers.max(1),
        }
    }

    /// Notes that `file` was written; returns the round that will make it durable: the next one
    /// to start.
    pub(crate) fn written(&self, file: LaneName) -> Round {
        let mut r = lock(&self.rounds);
        r.dirty.insert(file);
        Round(r.started + 1)
    }

    /// `Err` once a sync failed: no record is committed after that.
    pub(crate) fn check(&self) -> Result<(), LaneError> {
        lock(&self.rounds)
            .failed
            .as_ref()
            .map_or(Ok(()), |f| Err(f.error()))
    }

    /// The files whose sync failed in the round that failed: none while no sync failed.
    pub(crate) fn failed_files(&self) -> Vec<LaneName> {
        let rounds = lock(&self.rounds);
        rounds
            .failed
            .as_ref()
            .map(|f| f.files.clone())
            .unwrap_or_default()
    }

    /// The rounds that have finished.
    #[cfg(test)]
    pub(crate) fn finished(&self) -> u64 {
        lock(&self.rounds).finished
    }

    /// The files written that no round has started to sync yet.
    #[cfg(test)]
    pub(crate) fn dirty(&self) -> usize {
        lock(&self.rounds).dirty.len()
    }

    /// The callers waiting for the round running to end.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        lock(&self.rounds).waiting
    }

    /// Returns once every file written before the call is durable: the round that covers the
    /// last of them has finished, run here if none runs. With nothing written since the last
    /// round started, that is the round running, if one is, and no round at all otherwise. `Err`
    /// when a sync failed, now or before.
    pub(crate) fn sync_written<F: LaneFiles>(&self, files: &F) -> Result<(), LaneError> {
        let round = {
            let r = lock(&self.rounds);
            if !r.dirty.is_empty() {
                Round(r.started + 1)
            } else if r.running {
                Round(r.started)
            } else {
                return r.failed.as_ref().map_or(Ok(()), |f| Err(f.error()));
            }
        };
        self.wait(files, round)
    }

    /// Returns once `round` has made its files durable, running rounds while none runs; `Err`
    /// when `round`, or one before it, failed.
    pub(crate) fn wait<F: LaneFiles>(&self, files: &F, round: Round) -> Result<(), LaneError> {
        let mut r = lock(&self.rounds);
        loop {
            if let Some(f) = r.failed.as_ref().filter(|f| round.0 >= f.round) {
                return Err(f.error());
            }
            if r.finished >= round.0 {
                return Ok(());
            }
            if r.running {
                r.waiting += 1;
                r = wait(&self.ended, r);
                r.waiting -= 1;
                continue;
            }
            r.running = true;
            r.started += 1;
            let this = r.started;
            let batch: Vec<LaneName> = std::mem::take(&mut r.dirty).into_iter().collect();
            drop(r);
            let synced = sync_all(files, &batch, self.workers);
            r = lock(&self.rounds);
            r.running = false;
            r.finished = this;
            if let Some((file, e)) = synced.first() {
                r.failed.get_or_insert(Failure {
                    round: this,
                    file: *file,
                    cause: e.to_string(),
                    files: synced.iter().map(|(file, _)| *file).collect(),
                });
            }
            self.ended.notify_all();
        }
    }
}

/// Syncs every file of `batch`, on up to `workers` threads, the calling one among them; the
/// files whose sync failed, each with its failure, in the order of `batch`.
fn sync_all<F: LaneFiles>(
    files: &F,
    batch: &[LaneName],
    workers: usize,
) -> Vec<(LaneName, io::Error)> {
    let sync_part = |part: &[LaneName]| -> Vec<(LaneName, io::Error)> {
        part.iter()
            .filter_map(|&file| sync_one(files, file).err().map(|e| (file, e)))
            .collect()
    };
    let per = batch.len().div_ceil(workers).max(1);
    let mut parts = batch.chunks(per);
    let here = parts.next().unwrap_or_default();
    std::thread::scope(|scope| {
        let others: Vec<_> = parts
            .map(|part| scope.spawn(move || sync_part(part)))
            .collect();
        let mut failed = sync_part(here);
        for other in others {
            let done = other
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            failed.extend(done);
        }
        failed
    })
}

/// Syncs `file`; a sync that panics is a sync that failed, so the round ends, its writers and
/// every later one are answered with the failure, and none waits for a round that never ends.
fn sync_one<F: LaneFiles>(files: &F, file: LaneName) -> io::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| files.sync_data(file)))
        .unwrap_or_else(|_| Err(io::Error::other("the sync panicked")))
}
