//! The check of the directory that runs behind the serving after a cache that holds the directory
//! loaded the saved index (`saved_index`), in place of the scan the start no longer makes.
//!
//! The file may not hold everything the directory does: an object a fill of this process kept
//! after the last write and before a crash, or an entry by extents a range fill made then (a range
//! fill does not pass through `.stage/`, so the stamp of `.stage/` does not see it). The check
//! lists `obj/` and `extents-v1/`, and puts in the index each whole object and each usable entry by
//! extents that it does not hold, read as the scan reads them, so that the eviction counts and
//! removes them. Then it checks each loaded entry that no use checked yet, as the first use would
//! (`loaded`), so that what the file says wrongly leaves the index soon and not only at a use.
//!
//! It deletes no file: a file it finds that is not part of a whole object may be the middle of a
//! fill or a publish of this process (a data file linked before its object is in the index, an
//! entry by extents whose data file is made before its manifest), and the scan that a start runs
//! when the file is not loaded deletes such files. A start after a crash, which is what leaves
//! them, runs that scan: a fill under way at the crash changed `.stage/`.
//!
//! A name is put in the index only if, under the lock of the index, the index has no entry of it,
//! whole or by extents, no fill or put of it runs, and nothing removed it since the check began
//! (`Index::removed_since`, which notes a removal even of a name the index did not hold): a fill
//! that kept the name since is newer than what the check read, and a delete or an eviction since
//! took away what it read. The check stops when the cache no longer owns the directory.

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
        locked(&self.index).removed_since = Some(HashSet::new());
        let root = &self.config.path;
        'leaves: for leaf in layout::leaves(root) {
            for hex in layout::data_names(&leaf.path) {
                if !owns() {
                    done.stopped = true;
                    break 'leaves;
                }
                if self.knows(&hex) {
                    continue;
                }
                let found = layout::found_at(root, &hex).filter(|found| found.hex == hex);
                if let Some(found) = found
                    && self.add_found(Whole::from(found))
                {
                    done.added += 1;
                }
            }
        }
        if !done.stopped {
            for hex in extent_files::names(root) {
                if !owns() {
                    done.stopped = true;
                    break;
                }
                if self.knows(&hex) {
                    continue;
                }
                if let Some(found) = extent_files::found_at(root, &hex)
                    && self.add_extents(found)
                {
                    done.added_extents += 1;
                }
            }
        }
        if !done.stopped {
            let names = locked(&self.index).unverified_names();
            for hex in names {
                if !owns() {
                    done.stopped = true;
                    break;
                }
                match self.check_loaded(&hex) {
                    Checked::Good => done.checked += 1,
                    Checked::Bad => done.dropped += 1,
                    Checked::Nothing => {}
                }
            }
        }
        locked(&self.index).removed_since = None;
        tracing::info!(
            "tierstore: local cache at {}: checked the directory against the saved index in {} \
             ms: {} objects and {} entries by extents added, {} loaded entries checked, {} \
             dropped{}",
            root.display(),
            self.clock.now().saturating_sub(started),
            done.added,
            done.added_extents,
            done.checked,
            done.dropped,
            if done.stopped {
                "; stopped: the cache no longer holds the directory"
            } else {
                ""
            },
        );
        done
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
    fn add_found(&self, found: Whole) -> bool {
        // A fill or a put that runs puts the name in the index itself, with what it wrote.
        if locked(&self.flights).contains_key(&found.hex)
            || locked(&self.writers).contains_key(&found.hex)
        {
            return false;
        }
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

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod tests;
