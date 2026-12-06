//! The check of the directory that runs behind the serving after a cache that holds the directory
//! loaded the saved index (`saved_index`), in place of the scan the start no longer makes.
//!
//! The file may not hold everything the directory does: an object a fill of this process kept
//! after the last write and before a crash, or an entry by extents a range fill made then (a range
//! fill does not pass through `.stage/`, so the stamp of `.stage/` does not see it). The check
//! lists `obj/` and `extents-v1/`, and puts in the index each whole object and each usable entry by
//! extents that it does not hold, read as the scan reads them (an object of an earlier release that
//! is no more kept is not one: see `layout::found_at`), so that the eviction counts and removes
//! them. Then it checks each loaded entry that no use checked yet, as the first use would
//! (`loaded`), so that what the file says wrongly leaves the index soon and not only at a use.
//!
//! It deletes no file: a file it finds that is not part of a whole object may be the middle of a
//! fill or a publish of this process (a data file linked before its object is in the index, an
//! entry by extents whose data file is made before its manifest), and the scan that a start runs
//! when the file is not loaded deletes such files. A start after a crash, which is what leaves
//! them, runs that scan: a fill under way at the crash changed `.stage/`.
//!
//! A name is put in the index only if, under the lock of the index, the index has no entry of it,
//! whole or by extents, and nothing removed it since the check began (`Index::removed_since`,
//! which notes a removal even of a name the index did not hold): a fill that kept the name since
//! is newer than what the check read, one that keeps it later replaces it, and a delete or an
//! eviction since took away what it read. The check stops when the cache no longer owns the directory.

use std::collections::HashSet;

use super::extents::files as extent_files;
use super::extents::table::Object;
use super::layout::{self, Whole};
use super::loaded::Checked;
use super::{Inner, locked};

/// What a check of the directory did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reconciled {
    /// The whole objects it put in the index.
    pub added: usize,
    /// The entries by extents it put in the index.
    pub added_extents: usize,
    /// The loaded entries it checked and found good.
    pub checked: usize,
    /// The loaded entries it checked and found not to be what the file said.
    pub dropped: usize,
    /// Whether it stopped because the cache no longer owns the directory.
    pub stopped: bool,
}

impl Inner {
    /// The check (see the module docs), on a thread that may block. A cache that does not hold the
    /// directory checks nothing.
    pub(super) fn reconcile(&self) -> Reconciled {
        if !self.read_write() {
            return Reconciled::default();
        }
        let generation = self.generation();
        self.reconcile_while(&|| self.owns(generation))
    }

    /// The check, which stops as soon as `owns` says no: asked before each name it reads.
    pub(super) fn reconcile_while(&self, owns: &dyn Fn() -> bool) -> Reconciled {
        let mut done = Reconciled::default();
        let started = self.clock.now();
        let root = &self.config.path;
        // What was loaded is taken first: an entry the check adds is checked as it is read.
        let loaded = {
            let mut index = locked(&self.index);
            index.removed_since = Some(HashSet::new());
            index.unverified_names()
        };
        let objects = layout::leaves(root)
            .into_iter()
            .flat_map(|leaf| layout::data_names(&leaf.path))
            .map(Step::Object);
        let extents = extent_files::names(root).into_iter().map(Step::Extents);
        let steps = objects
            .chain(extents)
            .chain(loaded.into_iter().map(Step::Loaded));
        for step in steps {
            if !owns() {
                done.stopped = true;
                break;
            }
            self.step(step, &mut done);
        }
        locked(&self.index).removed_since = None;
        let stopped = if done.stopped {
            "; stopped: the cache no longer holds the directory"
        } else {
            ""
        };
        let line = format!(
            "tierstore: local cache at {}: checked the directory against the saved index in {} \
             ms: {} objects and {} entries by extents added, {} loaded entries checked, {} \
             dropped{stopped}",
            root.display(),
            self.clock.now().saturating_sub(started),
            done.added,
            done.added_extents,
            done.checked,
            done.dropped,
        );
        tracing::info!("{line}");
        done
    }

    /// One step of the check, counted in `done`.
    fn step(&self, step: Step, done: &mut Reconciled) {
        let root = &self.config.path;
        match step {
            Step::Object(hex) if !self.knows(&hex) => {
                let found = layout::found_at(root, &hex).filter(|found| found.hex == hex);
                let added = found.is_some_and(|found| self.add_found(Whole::from(found)));
                done.added += usize::from(added);
            }
            Step::Extents(hex) if !self.knows(&hex) => {
                let found = extent_files::found_at(root, &hex);
                let added = found.is_some_and(|found| self.add_extents(found));
                done.added_extents += usize::from(added);
            }
            Step::Loaded(hex) => match self.check_loaded(&hex) {
                Checked::Good => done.checked += 1,
                Checked::Bad => done.dropped += 1,
                Checked::Nothing => {}
            },
            Step::Object(_) | Step::Extents(_) => {}
        }
    }

    /// Whether the index has an entry of `hex`, whole or by extents.
    fn knows(&self, hex: &str) -> bool {
        let index = locked(&self.index);
        index.get(hex).is_some() || index.partials.get(hex).is_some()
    }

    /// Whether the index has `hex` now, whole or by extents, or something removed it since the
    /// check began: what keeps the check from putting what it read of `hex` in the index.
    fn passed_over(&self, hex: &str, index: &super::index::Index) -> bool {
        index.get(hex).is_some()
            || index.partials.get(hex).is_some()
            || index
                .removed_since
                .as_ref()
                .is_some_and(|removed| removed.contains(hex))
    }

    /// Puts the object the check read in the index, unless it is passed over; says whether it did.
    /// A fill or a keep of the name that runs needs no look of its own: one that put its entry in
    /// the index first is newer and stays, and one that puts it after replaces what the check put.
    fn add_found(&self, found: Whole) -> bool {
        let mut index = locked(&self.index);
        if self.passed_over(&found.hex, &index) {
            return false;
        }
        index.insert_found(found);
        true
    }

    /// Puts the entry by extents the check read in the index, unless it is passed over; says
    /// whether it did. A range fill makes its entry in the index before it writes a file, so an
    /// entry that is not in the index has no fill.
    fn add_extents(&self, found: extent_files::Found) -> bool {
        let mut index = locked(&self.index);
        if self.passed_over(&found.hex, &index) {
            return false;
        }
        let sidecar = found.sidecar;
        let object = Object {
            key: sidecar.key,
            size: sidecar.size,
            tag: sidecar.tag,
            modified: sidecar.modified,
        };
        index.extent_found(&found.hex, object, found.map);
        true
    }
}

/// One name the check reads: a data file of `obj/`, one of `extents-v1/`, or an entry loaded from
/// the saved index.
enum Step {
    Object(String),
    Extents(String),
    Loaded(String),
}

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod tests;
