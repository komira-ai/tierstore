//! The accounts as numbers, and their text on `/metricz`.

use crate::resource::Resource;

/// The family of the budget used of each resource.
pub const BUDGET: &str = "tierstore_resource_budget";
/// The family of what is held of each resource.
pub const HELD: &str = "tierstore_resource_held";
/// The family of what of `held` is in use.
pub const IN_USE: &str = "tierstore_resource_in_use";
/// The family of what of `held` is not in use.
pub const UNUSED: &str = "tierstore_resource_unused";
/// The family of the highest `in_use` seen.
pub const IN_USE_PEAK: &str = "tierstore_resource_in_use_peak";
/// The family of the requests that waited for a resource.
pub const WAITS: &str = "tierstore_resource_waits_total";
/// The family of the requests refused for want of a resource.
pub const REFUSALS: &str = "tierstore_resource_refusals_total";
/// The family of the carve-outs taken from a budget, by user.
pub const CARVED: &str = "tierstore_resource_carved";

/// The numbers of one resource at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The resource.
    pub resource: Resource,
    /// The budget used: the budget times this process's share, less the carve-outs.
    pub budget: u64,
    /// Where the budget was read.
    pub source: String,
    /// What is charged: reservations, leases and the external gauges.
    pub held: u64,
    /// What of `held` is in use.
    pub in_use: u64,
    /// `held` less `in_use`.
    pub unused: u64,
    /// The highest `in_use` seen.
    pub in_use_peak: u64,
    /// The requests that waited for the resource.
    pub waits: u64,
    /// The requests refused for want of the resource.
    pub refusals: u64,
    /// The carve-outs taken from the budget, all users.
    pub carved: u64,
}

/// The numbers of every exported resource (one that has an adopter), in the order of
/// [`Resource::ALL`], and the carve-outs as `(resource, user, amount)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// One row per exported resource.
    pub rows: Vec<Row>,
    /// The carve-outs, ordered by resource and user.
    pub carves: Vec<(Resource, &'static str, u64)>,
}

impl Snapshot {
    /// The families of the accounts in the text format of `/metricz`.
    pub fn render(&self) -> String {
        todo!("not built yet")
    }
}
