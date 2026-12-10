//! The read path's part of the process's resource limits (`tierstore-limits`): the gauges of what
//! its entries hold, for `/metricz`. Nothing is charged yet, and nothing is shown.

use tierstore_limits::Manager;

/// The gauges of what `manager` holds of each resource the read path's entries are charged: none
/// yet.
pub(super) fn render(_manager: &Manager) -> String {
    String::new()
}
