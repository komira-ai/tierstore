//! The tests of the crate, in the crate's own test binary, so that every function's branches are
//! covered by one binary.

mod charge;
mod lease;
mod render;
mod reserve;
mod resource;

use crate::{Manager, Resource};

/// What is held of `resource` now.
fn held(manager: &Manager, resource: Resource) -> u64 {
    manager.row(resource).held
}
