//! The read path's part of the process's resource limits (`tierstore-limits`): its entry store
//! made to charge its entries on the process's manager, which adopts the resources they are
//! charged so that `/metricz` shows their accounts whole (`server/limits.rs`); and the budget of
//! `packs-v2/` beside the layout of the release before.

use std::path::Path;

use tierstore_entry::inproc::InProcStore;
use tierstore_journal::BootId;
use tierstore_limits::{Manager, Resource};

use super::stack::{LEGACY_DIRS, OPEN_MOST};

/// The resources the entries of the read path are charged: the descriptors and the memory each
/// open entry holds, and the cache's bytes of its cells and of the closed entries' files.
pub(super) const RESOURCES: [Resource; 3] =
    [Resource::Descriptors, Resource::Memory, Resource::CacheDisk];

/// The process's manager, the one the read path's entries are charged on.
pub(crate) fn process() -> Manager {
    crate::server::runtime::limits::manager().clone()
}

/// The entry store of the read path at `root`, in the boot `boot`, with no bound of its own on the
/// count of open entries ([`OPEN_MOST`]), charging its entries on `limits`, which adopts each of
/// [`RESOURCES`]: an open is bounded by the budgets of descriptors and memory of `limits`.
///
/// # Errors
/// The store's own, named: `packs-v2/` could not be made.
pub(super) fn store(
    root: &Path,
    boot: Option<BootId>,
    limits: Manager,
) -> Result<InProcStore, String> {
    let store = InProcStore::new(root, boot).map_err(|error| format!("the new cache: {error}"))?;
    for resource in RESOURCES {
        limits.adopt(resource);
    }
    Ok(store.with_open_most(OPEN_MOST).with_limits(limits))
}

/// `budget`, or half of it while the layout of the release before under `legacy` holds a file.
#[must_use]
pub(crate) fn overlap_budget(budget: u64, legacy: &Path) -> u64 {
    let overlap = LEGACY_DIRS
        .iter()
        .any(|dir| holds_a_file(&legacy.join(dir)));
    if overlap { budget / 2 } else { budget }
}

/// Whether `dir`, or a directory under it, holds anything that is not a directory. Links are
/// not followed.
fn holds_a_file(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            holds_a_file(&entry.path())
        } else {
            true
        }
    })
}
