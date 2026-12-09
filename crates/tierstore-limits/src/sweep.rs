//! The sweep: for each resource above the high mark, let go of the least recently used items
//! that are not in use and free it, until it is at or below the low mark.

use crate::kind::{Kind, LetGo};
use crate::manager::Manager;
use crate::resource::Resource;

/// The thousandths of a budget above which the sweep lets go of items (and the pressure callback
/// is called once per crossing).
pub const HIGH_PERMILLE: u32 = 900;
/// The thousandths of a budget the sweep lets go of items down to.
pub const LOW_PERMILLE: u32 = 800;
/// The most items one pass of the sweep examines for one resource, so that a pass never costs
/// more than a bounded scan however many items are in use.
pub const SCAN_CAP: usize = 4096;

/// What one call of [`Manager::sweep`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// The items let go.
    pub let_go: u64,
    /// The items left on the list because they were in use: by [`Kind::in_use`], or taken into
    /// use before [`Kind::let_go`] ([`LetGo::Busy`]).
    pub skipped_in_use: u64,
    /// The items a kind kept though not in use ([`LetGo::Kept`], or no answer).
    pub kept: u64,
    /// The items examined, every pass together.
    pub examined: u64,
    /// For each resource a pass ran for, in the order of [`Resource::ALL`], what `held` fell by
    /// while its kinds let go of items.
    pub freed: Vec<(Resource, u64)>,
    /// The resources above the high mark the sweep backs off from: their pass freed nothing, or
    /// an earlier one did and nothing has changed since.
    pub stuck: Vec<Resource>,
}

impl Manager {
    /// Lets go of items to bring each resource above the high mark down to the low mark.
    pub fn sweep(&self) -> SweepReport {
        todo!()
    }
}
