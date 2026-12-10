//! What an open entry of an [`InProcStore`](super::InProcStore) is charged on the process's one
//! resource manager (`tierstore-limits`). Not charged yet: the descriptors an entry holds and the
//! memory of its cells are named here, for the tests of the charge to come.

use tierstore_fetch_api::page::StatePageLayout;

/// The descriptors an open entry holds. On Linux three: its data file read-write (locked), the
/// read-only descriptor of its data file it passes to mounts, and its state memfd.
#[cfg(target_os = "linux")]
pub const FDS_PER_ENTRY: u64 = 3;

/// The descriptors an open entry holds. On macOS one: its data file, read-write and locked; its
/// cells are on the heap and it passes no descriptor.
#[cfg(not(target_os = "linux"))]
pub const FDS_PER_ENTRY: u64 = 1;

/// The memory an open entry of `layout` holds for its cells: not counted yet.
#[must_use]
pub fn memory_of(_layout: &StatePageLayout) -> u64 {
    0
}

/// The charge of one open entry: none yet.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct Charged;

#[cfg(test)]
impl Charged {
    /// Runs `f` when the charge is about to be released: never, as nothing is charged yet.
    #[cfg(test)]
    pub(crate) fn on_release(&self, f: impl FnOnce() + Send + 'static) {
        drop(f);
    }
}
