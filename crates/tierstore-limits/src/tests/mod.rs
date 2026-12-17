//! The tests of the crate, in the crate's own test binary, so that every function's branches are
//! covered by one binary.

mod charge;
mod holds;
mod job;
mod lease;
mod list;
mod noted;
mod overlap;
mod pool;
mod queue;
mod queue_edges;
mod render;
mod reserve;
mod reserved_item;
mod resource;
mod room;
mod scale;
mod shed;
mod store;
mod sweep;
mod task;

use crate::{Manager, Resource};

/// What is held of `resource` now.
fn held(manager: &Manager, resource: Resource) -> u64 {
    manager.row(resource).held
}
