//! The attaches and detaches of runs, the requests of the control socket (`control.rs`), and how
//! long each took: what the mount tells the node for `tierstore_fs_run_attach_seconds`,
//! `tierstore_fs_run_attach_part_seconds` and `tierstore_fs_run_detach_seconds`
//! (`local_cache/runs.rs`).
//!
//! An attach is timed on the core's clock from its start to its answer, whatever the answer, and
//! split at the end of its read into three parts that add up to it: the read is the fetch (the
//! tree is read as a record, so no manifest is flattened after it: the flatten is 0), and the
//! append is the rest, to the answer. An attach refused before its read has no fetch and no
//! flatten. A detach is timed from its start to its answer. Each is sent to the
//! node when it ends, as a lookup's attach is (`core/implicit.rs`).

use std::path::PathBuf;
use std::sync::Arc;

use crate::server::local_cache::attaches::runs::{RunAttach, RunDetach, RunOutcome};
use crate::tree_manifest::TreeDigest;

use super::super::attach::{Detached, is_run};
use super::super::fills::Report;
use super::super::locked;
use super::{AttachError, Core, placed};

/// The parts of an attach that started at `start` and ended at `end`, by the end of its read
/// (`read`, none for an attach refused before it): fetch, flatten (always 0) and append, in
/// milliseconds, which add up to `end - start`.
fn parts(start: u64, end: u64, read: Option<u64>) -> [u64; 3] {
    let read = read.unwrap_or(start).clamp(start, end);
    [read - start, 0, end - read]
}

impl Core {
    /// Makes `run` use the tree `digest` (sixty-four hex digits): reads it, records the
    /// attachment, and gives the path the job is to be given. The node is told how long it took,
    /// and its parts (module docs).
    ///
    /// # Errors
    /// [`AttachError`]: why nothing was attached.
    pub(in crate::server::treefs) fn attach(
        self: &Arc<Self>,
        digest: &str,
        run: &str,
    ) -> Result<PathBuf, AttachError> {
        let start = self.now();
        let mut read = None;
        let attached = self.attach_timed(digest, run, &mut read);
        let end = self.now().max(start);
        let outcome = match attached {
            Ok(_) => RunOutcome::Ok,
            Err(_) => RunOutcome::Failed,
        };
        self.fills.report(Report::RunAttached(RunAttach {
            outcome,
            ms: end - start,
            parts: parts(start, end, read),
        }));
        attached
    }

    /// [`Core::attach`] but for its report: the end of its read is set in `read`.
    fn attach_timed(
        self: &Arc<Self>,
        digest: &str,
        run: &str,
        read: &mut Option<u64>,
    ) -> Result<PathBuf, AttachError> {
        let digest = TreeDigest::from_hex(digest)
            .filter(|digest| placed::placement_of(digest).is_none())
            .ok_or(AttachError::Digest)?;
        if !is_run(run) {
            return Err(AttachError::Run);
        }
        // A restore behind the serving adds the runs of the file: none is attached before it ends.
        self.wait_restored();
        if self.is_held() {
            return Err(AttachError::Replaced);
        }
        // Read before the lifecycle lock, as a lookup that attaches a tree reads it: a slow fill
        // holds up no attach, no detach and no lookup.
        let tree = self.read_ahead(&digest);
        *read = Some(self.now());
        let tree = tree.map_err(|why| AttachError::Tree(why.to_string()))?;
        let _lifecycle = locked(&self.lifecycle);
        if self.is_held() {
            return Err(AttachError::Replaced);
        }
        let number = self.table.number_of(&digest)?;
        if let Some(tree) = tree {
            let _ = self.keep(number, digest, tree);
            let _ = self.read_done(number);
        }
        let (added, snapshot) = {
            let mut state = self.state();
            match state.attachments.add(run, number, digest) {
                Ok(added) => (added, state.attachments.snapshot()),
                Err(full) => {
                    drop(state);
                    self.report_attachments();
                    return Err(AttachError::Attachments(full.0));
                }
            }
        };
        if let Err(error) = self.write_attachments(&snapshot) {
            if added {
                self.state().attachments.remove_one(run, number);
            }
            return Err(error.into());
        }
        Ok(self
            .settings
            .mountpoint
            .join("trees")
            .join(digest.to_string()))
    }

    /// Ends every attachment of `run`: what its attachments recorded (`Detached`), or none if it
    /// attached nothing. A tree no run has now and no lookup attached is given back, with no lock
    /// of the core's held but that of its set (`Core::free_tree`), unless a hand-over began
    /// (`Core::free_trees`), and leaves memory when the kernel forgets its inodes, or at the sweep
    /// once no request has named it for `fs.tree_idle_secs`. The node is told how long it took, and
    /// whether it ended any.
    pub(in crate::server::treefs) fn detach(&self, run: &str) -> Option<Detached> {
        let start = self.now();
        let detached = self.detach_run(run);
        let outcome = match detached {
            Some(_) => RunOutcome::Ok,
            None => RunOutcome::Failed,
        };
        let ms = self.now().saturating_sub(start);
        self.fills
            .report(Report::RunDetached(RunDetach { outcome, ms }));
        detached
    }

    /// [`Core::detach`] but for its report.
    fn detach_run(&self, run: &str) -> Option<Detached> {
        // A detach before the restore behind the serving ended would be undone by it.
        self.wait_restored();
        let (freed, detached, _freeing) = {
            let _lifecycle = locked(&self.lifecycle);
            if self.is_held() {
                return None;
            }
            let freeing = self.freeing();
            let (freed, detached, snapshot) = {
                let mut state = self.state();
                let stall_ms = state.attachments.stall_of(run);
                let trees = state.attachments.remove(run)?;
                let (mut failures, mut freed) = (Vec::new(), Vec::new());
                for (number, digest, mut failed) in trees {
                    failures.append(&mut failed);
                    if !state.attachments.is_attached(number) {
                        freed.push((number, digest));
                    }
                }
                let detached = Detached { failures, stall_ms };
                (freed, detached, state.attachments.snapshot())
            };
            let _ = self.write_attachments(&snapshot);
            (freed, detached, freeing)
        };
        self.free_trees(&freed);
        Some(detached)
    }
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
