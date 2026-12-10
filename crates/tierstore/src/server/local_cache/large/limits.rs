//! The read path's part of the process's resource limits (`tierstore-limits`): its entry store
//! made to charge its entries on the process's manager, and the gauges of what those charges hold,
//! for `/metricz`; and the budget of `packs-v2/` beside the layout of the release before.

use std::path::Path;

use tierstore_entry::inproc::InProcStore;
use tierstore_journal::BootId;
use tierstore_limits::{HELD, IN_USE, IN_USE_PEAK, Manager, Resource, Row, UNUSED};

use super::stack::{LEGACY_DIRS, OPEN_MOST};

/// The resources the entries of the read path are charged: the descriptors and the memory each
/// open entry holds, and the cache's bytes of its cells and of the closed entries' files.
const RESOURCES: [Resource; 3] = [Resource::Descriptors, Resource::Memory, Resource::CacheDisk];

/// The gauges [`render`] shows of each of [`RESOURCES`]: the family, its help, and its value.
const GAUGES: [(&str, &str, fn(&Row) -> u64); 4] = [
    (
        HELD,
        "What is charged against each resource: reservations, leases and the gauges read at \
         this scrape.",
        |row| row.held,
    ),
    (
        IN_USE,
        "What of held cannot be let go. Exact for reservations, fixed leases and the entries a \
         holder holds; sampled at the last census for items held only through a reference count.",
        |row| row.in_use,
    ),
    (UNUSED, "Held less in_use: what could be let go.", |row| {
        row.unused
    }),
    (
        IN_USE_PEAK,
        "The highest in_use seen since start: the exact part at each change, the sampled part at \
         each census.",
        |row| row.in_use_peak,
    ),
];

/// The process's manager, the one the read path's entries are charged on.
pub(crate) fn process() -> Manager {
    crate::server::runtime::limits::manager().clone()
}

/// The entry store of the read path at `root`, in the boot `boot`, bounded by [`OPEN_MOST`] open
/// entries, charging its entries on `limits`.
///
/// # Errors
/// The store's own, named: `packs-v2/` could not be made.
pub(super) fn store(
    root: &Path,
    boot: Option<BootId>,
    limits: Manager,
) -> Result<InProcStore, String> {
    let store = InProcStore::new(root, boot).map_err(|error| format!("the new cache: {error}"))?;
    Ok(store.with_open_most(OPEN_MOST).with_limits(limits))
}

/// The gauges of what `manager` holds of each resource the read path's entries are charged:
/// `tierstore_resource_held`, `_in_use`, `_unused` and `_in_use_peak`, one sample per resource.
/// The budgets are the process's page's own (`server/limits.rs`).
pub(super) fn render(manager: &Manager) -> String {
    let rows = RESOURCES.map(|resource| manager.row(resource));
    let mut text = String::new();
    for (family, help, value) in GAUGES {
        text.push_str(&format!("# HELP {family} {help}\n# TYPE {family} gauge\n"));
        for row in &rows {
            let resource = row.resource;
            text.push_str(&format!(
                "{family}{{resource=\"{resource}\"}} {}\n",
                value(row)
            ));
        }
    }
    text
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
