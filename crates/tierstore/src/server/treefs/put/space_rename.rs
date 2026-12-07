//! The rename of the put directory: a `.part` name to another, a change of the name; to a final
//! name, the commit (see the module above). A frontend gives [`PutSpace::rename_with`] the answer
//! to send, which is called once, with the result:
//!
//! - what is decided at once (two directories, a name not there, `RENAME_NOREPLACE`, a rename of
//!   the name alone, a file still open) is answered on the calling thread;
//! - a commit, which waits for the release of the file's handle (FUSE sends it after the close
//!   returns, so it is another request) or for another commit of the file or key, and then
//!   uploads the file (up to the commit deadline), runs on a thread of its own, `fs-commit`, so
//!   that it holds none of the threads that serve the requests it waits for; if that thread cannot
//!   be made, it runs on the calling thread.
//!
//! A commit's thread answers its request itself, after the readers that read it may have stopped,
//! so the stop of the readers does not wait for it. A hand-over does ([`PutSpace::drain_commits`]):
//! the request is this process's to answer, the kernel does not send it again to the successor,
//! and the commit writes the journal and the stage, which the successor reads once it serves. Each
//! commit ends by its deadline (`fs.put.commit_deadline_secs`), the upload included; one that waits
//! for the release of its file ends at once, `EBUSY`, when the hand-over holds the space
//! ([`PutSpace::hold`]): the release goes to the successor and would never reach it. The uploads
//! that run when a hand-over begins are waited for first, while the readers still serve
//! ([`PutSpace::drain_uploads`]): an upload asks the node's cache until
//! its deadline, and while it does not answer (the tierstore restarting) a mount whose
//! readers had stopped would answer nothing until then.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use rustix::io::Errno;

use super::super::changes::Topic;
use super::super::commit::{HANDLE_OPEN, KEY_RUNNING};
use super::super::error::PutError;
use super::super::names::{PutDir, is_part};
use super::super::store::{Rename, StagedStore};
use super::PutSpace;
use crate::server::local_cache::attaches::commits::PutCommit;
use crate::server::local_cache::attaches::runs::RunOutcome;
use crate::server::local_cache::fs_holders::Holder;
use crate::server::treefs::locked;

/// The most commits whose thread runs at once, one `fs-commit` thread each (about 64 KB resident,
/// so 16 MB). A node uploads through 8 to 32 slots of its cache, so about a hundred commits at
/// once upload or wait for the cache; 256 is more than that with room for the commits that wait for
/// a release or another commit. A rename past it is never refused: it runs on the calling request's
/// thread, as one whose thread cannot be made does, so the threads stay bounded by the limit and the
/// requests that serve, and the rename waits for as long as it needs.
pub(super) const MOST_COMMITS: usize = 256;

/// The count of the commits whose thread runs, and what wakes a wait for none; and the uploads
/// that run, and what wakes a wait for their end.
pub(super) struct Commits {
    count: Mutex<usize>,
    idle: Condvar,
    uploads: Mutex<Uploads>,
    uploaded: Condvar,
    /// The most commits counted at once.
    limit: AtomicUsize,
}

impl Default for Commits {
    fn default() -> Self {
        Self {
            count: Mutex::new(0),
            idle: Condvar::new(),
            uploads: Mutex::new(Uploads::default()),
            uploaded: Condvar::new(),
            limit: AtomicUsize::new(MOST_COMMITS),
        }
    }
}

/// The uploads of the commits that run now, each by the number it was given when it began.
#[derive(Default)]
struct Uploads {
    /// The number the next upload is given.
    next: u64,
    /// The numbers of the uploads that have not ended.
    running: BTreeSet<u64>,
}

/// An upload of a commit, counted in [`Commits`] until it is dropped.
struct Uploading<'a>(&'a Commits, u64);

impl Commits {
    /// Counts an upload that begins now.
    fn upload(&self) -> Uploading<'_> {
        let mut uploads = locked(&self.uploads);
        let number = uploads.next;
        uploads.next = number.saturating_add(1);
        let _ = uploads.running.insert(number);
        Uploading(self, number)
    }
}

impl Drop for Uploading<'_> {
    fn drop(&mut self) {
        let _ = locked(&self.0.uploads).running.remove(&self.1);
        self.0.uploaded.notify_all();
    }
}

/// A commit counted in [`Commits`] until it is dropped: after its answer, or when its thread could
/// not be made.
struct Counted(Arc<Commits>);

impl Counted {
    /// Counts a commit that begins now, or none when the most are counted.
    fn begin(commits: &Arc<Commits>) -> Option<Self> {
        let mut count = locked(&commits.count);
        if *count >= commits.limit.load(Ordering::Acquire) {
            return None;
        }
        *count += 1;
        Some(Self(Arc::clone(commits)))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut count = locked(&self.0.count);
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.0.idle.notify_all();
        }
    }
}

/// A rename that passed the checks that need no wait.
#[derive(Debug)]
struct Plan {
    dir: PutDir,
    /// The path of the directory.
    parent: String,
    /// The `.part` name.
    name: String,
    /// The name it is renamed to.
    new: String,
    /// The key of the new name.
    key: String,
    /// The number of the staged file.
    id: u64,
    /// When the commit ends, on the clock, in milliseconds.
    deadline: u64,
}

impl PutSpace {
    /// Renames `name` of `parent` to `new` of `new_parent` and calls `done` with the result, once,
    /// on this thread or, for a commit that has to wait or upload, on the thread of its own that
    /// runs it. `noreplace` refuses a `new` that is there (`RENAME_NOREPLACE`).
    ///
    /// The result is `EPERM` for two directories or one not at or under a prefix, `EEXIST` for a
    /// `new` that is there with `noreplace`, `EBUSY` for a file still open, or still busy at the
    /// deadline, `EIO` when the upload did not finish by it, and the errnos of the store's rename
    /// and of the upload's answer.
    pub(in crate::server) fn rename_with<F>(
        self: &Arc<Self>,
        from: (u64, &str),
        to: (u64, &str),
        noreplace: bool,
        done: F,
    ) where
        F: FnOnce(Result<(), Errno>) + Send + 'static,
    {
        let plan = match self.plan(from, to, noreplace) {
            Ok(plan) => plan,
            Err(error) => return done(Err(error)),
        };
        let first = if is_part(&plan.new) {
            self.store
                .rename_part(&plan.dir, &plan.name, &plan.new)
                .map(|()| true)
        } else {
            self.store
                .probe_commit(&plan.dir, &plan.name, &plan.new)
                .map(|()| false)
        };
        match first {
            Ok(true) => done(Ok(())),
            Ok(false) => self.hand_off(plan, done),
            Err(PutError::Busy(why)) if self.waits_for(&plan, why) => self.hand_off(plan, done),
            Err(PutError::Busy(why)) => done(Err(Self::refuse(&plan, why))),
            Err(error) => done(Err(super::errno(&error))),
        }
    }

    /// The same, answered on the calling thread, which waits for as long as the rename does.
    #[cfg(test)]
    pub(in crate::server) fn rename(
        &self,
        from: (u64, &str),
        to: (u64, &str),
        noreplace: bool,
    ) -> Result<(), Errno> {
        let plan = self.plan(from, to, noreplace)?;
        self.run(&plan)
    }

    /// The checks of a rename that need no wait, and the deadline of a commit from now.
    fn plan(
        &self,
        (parent, name): (u64, &str),
        (new_parent, new): (u64, &str),
        noreplace: bool,
    ) -> Result<Plan, Errno> {
        if parent != new_parent {
            return Err(Errno::PERM);
        }
        let parent = self.dir_path(parent)?;
        let dir = self.writable(&parent)?;
        if noreplace && self.store.find(&dir, new).is_some() {
            return Err(Errno::EXIST);
        }
        let key =
            StagedStore::checked_names(&dir, name, new).map_err(|error| super::errno(&error))?;
        let (id, _) = self.store.find(&dir, name).ok_or(Errno::NOENT)?;
        let deadline = self
            .clock
            .now()
            .saturating_add(super::millis(self.deadline));
        Ok(Plan {
            dir,
            parent,
            name: name.to_owned(),
            new: new.to_owned(),
            key,
            id,
            deadline,
        })
    }

    /// Whether a rename that the store found busy for `why` is waited for: a file still open is
    /// not (only one being closed, whose release FUSE sends after the close returns), nor is a
    /// busy file waited for by a job that holds it open; another commit of the file or key is.
    fn waits_for(&self, plan: &Plan, why: &str) -> bool {
        why != HANDLE_OPEN || self.closing(plan.id)
    }

    /// Whether a commit busy for `why` waits for a release this process will not be sent: the
    /// space is held for a successor, which reads every request from the stop of the readers on.
    fn release_never_comes(&self, why: &str) -> bool {
        why == HANDLE_OPEN && self.held.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The answer for a rename refused as busy at once.
    fn refuse(plan: &Plan, why: &str) -> Errno {
        tracing::warn!(
            "tierstore fs: the commit of {}/{}: {why}",
            plan.parent,
            plan.new
        );
        Errno::BUSY
    }

    /// Runs the rename on a thread of its own, or on this one if that cannot be made or when
    /// [`MOST_COMMITS`] threads run: a rename is never refused for want of room.
    fn hand_off<F>(self: &Arc<Self>, plan: Plan, done: F)
    where
        F: FnOnce(Result<(), Errno>) + Send + 'static,
    {
        let Some(counted) = Counted::begin(&self.commits) else {
            self.report_commits();
            return done(self.run(&plan));
        };
        self.report_commits();
        // The job stays here until a thread takes it, so that a thread that is not made leaves it.
        let job = Arc::new(Mutex::new(Some((plan, done))));
        let (space, slot) = (Arc::clone(self), Arc::clone(&job));
        let spawned = if self.no_threads.load(std::sync::atomic::Ordering::Acquire) {
            Err(std::io::Error::other("no thread was made"))
        } else {
            std::thread::Builder::new()
                .name("fs-commit".to_owned())
                .spawn(move || {
                    // Counted until the answer is written.
                    let counted = counted;
                    let _ = locked(&slot)
                        .take()
                        .map(|(plan, done)| done(space.run(&plan)));
                    drop(counted);
                    space.report_commits();
                })
        };
        if let Err(error) = spawned {
            tracing::warn!(
                "tierstore fs: no thread for a commit, it runs on the request's: {error}"
            );
            let _ = locked(&job)
                .take()
                .map(|(plan, done)| done(self.run(&plan)));
            self.report_commits();
        }
    }

    /// Tells the node the commits that run on a thread of their own and their limit; none is
    /// refused.
    fn report_commits(&self) {
        let held = *locked(&self.commits.count);
        self.uploader.report_holder(
            Holder::PutCommits,
            (held, self.commits.limit.load(Ordering::Acquire)),
            0,
        );
    }

    /// Waits until every commit that runs on a thread of its own has answered its request: for a
    /// hand-over, before the state the successor reads is written. Each ends by its deadline.
    pub(in crate::server) fn drain_commits(&self) {
        #[cfg(test)]
        if *locked(&self.commits.count) > 0 {
            let hook = locked(&self.before_drain).clone();
            let _ = hook.map(|hook| hook());
        }
        let _idle = self
            .commits
            .idle
            .wait_while(locked(&self.commits.count), |count| *count > 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }

    /// Waits until every upload that runs now has ended, and not for one that begins later: a
    /// hand-over calls it before the readers stop, so that a request the mount is sent while an
    /// upload waits on the cache is answered. A commit that waits for the release of its file
    /// or for another commit is not waited for here, nor is the rest of a commit after its upload:
    /// [`PutSpace::drain_commits`] waits for those after the stop. Each upload ends by its deadline.
    pub(in crate::server) fn drain_uploads(&self) {
        let mark = locked(&self.commits.uploads).next;
        #[cfg(test)]
        if !locked(&self.commits.uploads).running.is_empty() {
            let hook = locked(&self.before_drain).clone();
            let _ = hook.map(|hook| hook());
        }
        let _ended = self
            .commits
            .uploaded
            .wait_while(locked(&self.commits.uploads), |uploads| {
                uploads.running.first().is_some_and(|first| *first < mark)
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }

    /// Makes the most commits that run on a thread of their own at once `limit`.
    #[cfg(test)]
    pub(in crate::server) fn limit_commits(&self, limit: usize) {
        self.commits.limit.store(limit, Ordering::Release);
    }

    /// The commits that run on a thread of their own and have not answered yet.
    #[cfg(test)]
    pub(in crate::server) fn commits_running(&self) -> usize {
        *locked(&self.commits.count)
    }

    /// Renames until it is done: waits while the file or the key is busy for a while, then
    /// uploads the file and records the answer. A commit that began its upload is reported, with
    /// its parts, for the cache's metrics (`local_cache/commits.rs`).
    fn run(&self, plan: &Plan) -> Result<(), Errno> {
        let started = self.clock.now();
        let mut waited = 0_u64;
        let commit = loop {
            let seen = self.changes.seen();
            #[cfg(test)]
            let _ = self.tries.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            match self.store.rename(&plan.dir, &plan.name, &plan.new) {
                Ok(Rename::Renamed) => return Ok(()),
                Ok(Rename::Commit(commit)) => break commit,
                Err(PutError::Busy(why)) => {
                    if !self.waits_for(plan, why) || self.release_never_comes(why) {
                        return Err(Self::refuse(plan, why));
                    }
                    let topic = if why == KEY_RUNNING {
                        Topic::Key(&plan.key)
                    } else {
                        Topic::File(plan.id)
                    };
                    #[cfg(test)]
                    {
                        let hook = locked(&self.before_wait).clone();
                        let _ = hook.map(|hook| hook());
                    }
                    let before = self.clock.now();
                    let woke = self
                        .changes
                        .wait(topic, seen, plan.deadline, self.clock.as_ref());
                    waited += self.clock.now().saturating_sub(before);
                    if !woke {
                        return Err(Self::refuse(plan, why));
                    }
                }
                Err(error) => {
                    // A commit that failed after it began has ended: tell the waits for it.
                    self.changes
                        .notify(&[Topic::File(plan.id), Topic::Key(&plan.key)]);
                    return Err(super::errno(&error));
                }
            }
        };
        let begun = self.clock.now();
        let uploading = self.commits.upload();
        let outcome = self.uploader.put(
            (commit.key(), commit.sha256(), commit.size()),
            &commit.path(),
            plan.deadline,
        );
        drop(uploading);
        let uploaded = self.clock.now();
        let finished = commit.finish(outcome).map_err(|error| super::errno(&error));
        let ended = self.clock.now();
        self.report_bounds();
        self.changes
            .notify(&[Topic::File(plan.id), Topic::Key(&plan.key)]);
        let hash = begun.saturating_sub(started).saturating_sub(waited);
        let (upload, record) = (
            uploaded.saturating_sub(begun),
            ended.saturating_sub(uploaded),
        );
        self.uploader.report(PutCommit {
            outcome: if finished.is_ok() {
                RunOutcome::Ok
            } else {
                RunOutcome::Failed
            },
            ms: ended.saturating_sub(started),
            parts: [waited, hash, upload, record],
        });
        finished
    }
}

#[cfg(test)]
#[path = "space_rename_tests.rs"]
mod tests;
