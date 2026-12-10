//! The read path's part of the process's resource limits (`tierstore-limits`): the gauges of what
//! its entries hold, for `/metricz` (nothing is charged yet, and nothing is shown); and the budget
//! of `packs-v2/` beside the layout of the release before.

use std::path::Path;

#[cfg(test)]
use tierstore_limits::Manager;

use super::stack::LEGACY_DIRS;

/// The gauges of what `manager` holds of each resource the read path's entries are charged: none
/// yet.
#[cfg(test)]
pub(super) fn render(_manager: &Manager) -> String {
    String::new()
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
