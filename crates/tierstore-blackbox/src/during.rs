//! A load on the mount while the node is switched, and what judges it: the parts of the cases
//! `fuse-handover`, `fuse-stalled`, `fuse-lost-reply` and `fuse-ways` (`crate::cases`, README.md)
//! that are not a case's order of steps.
//!
//! - [`calls`]: what one call of the load was and how it was answered, on the rig's clock, and the
//!   marks a switch leaves in the instances' logs;
//! - [`judge`]: every call against the bound of the contract and the answers it allows, and the
//!   windows of the switches (pure: the tests give it calls and windows);
//! - [`load`]: the lanes that make the calls, each a thread of its own, through a [`load::Target`]
//!   (the mount's files, or a test's);
//! - [`marks`]: the lines of the instances' logs that mark a hand-over, read as they are written;
//! - [`gauge`]: the kernel's count of the requests of the mount's FUSE connection that wait for an
//!   answer (`/sys/fs/fuse/connections/<n>/waiting`).
//!
//! [`Loads`] is what a case asks of its rig beyond [`crate::rig::Rig`]: the load started and
//! stopped, the marks, the gauge, and the old instance killed in the middle of a hand-over.

use std::path::PathBuf;
use std::time::Duration;

use crate::tree::Tree;

pub mod calls;
pub mod gauge;
pub mod judge;
pub mod load;
pub mod marks;

use calls::{Call, Mark};

/// The bound of the contract (README.md, "The mount during an update"): every request on the
/// mount is answered within it of its arrival, during a switch and after it. It is far below the
/// 60 s the job agent waits for a lookup of a source's directory before it marks the node's
/// provider down. It is not a flag: raising it is an edit of the contract. A load's stop gives a
/// lane this long to have its call answered.
pub const BOUND: Duration = Duration::from_secs(5);

/// What the load reads and writes ([`Loads::load_start`]).
#[derive(Clone, Debug)]
pub struct Plan {
    /// The lanes: the client threads that call at once for the whole run.
    pub lanes: usize,
    /// The mount point, whose root a lane stats.
    pub root: PathBuf,
    /// The trees mounted before the load (each the directory a Mount answered, and the tree):
    /// the lookups, reads and listings, and the handles opened at the start.
    pub held: Vec<(PathBuf, Tree)>,
    /// The tree whose fills the upstream stalls (`fuse-stalled`, `fuse-lost-reply`): its reads
    /// park in the node and may be answered with the error of the fill.
    pub cold: Option<(PathBuf, Tree)>,
    /// The directory of the put interface the load writes and commits in; none: no puts.
    pub put: Option<PathBuf>,
    /// The tree of the sources the load prepares and mounts as it runs, whose fresh paths under
    /// `mount-provider/` a lane looks up; none: no such lane.
    pub placer: Option<Tree>,
    /// The files opened before the switches and read through the whole run.
    pub handles: usize,
}

/// What a case of a load during a switch asks of its rig beyond [`crate::rig::Rig`] (module docs).
#[expect(
    async_fn_in_trait,
    reason = "the cases and the tests of this crate are its only callers, and none sends a future to another thread"
)]
pub trait Loads {
    /// The mount point of the node.
    fn mountpoint(&self) -> PathBuf;

    /// Starts the load of `plan`, and the reading of the instances' logs for their marks.
    ///
    /// # Errors
    /// Text: a handle could not be opened, or the load is running already.
    fn load_start(&mut self, plan: &Plan) -> Result<(), String>;

    /// Holds the load's lanes after the call each makes (`true`), or lets them go on (`false`).
    fn load_pause(&mut self, paused: bool);

    /// Stops the load: every call it made, a call that did not end with no answer.
    fn load_stop(&mut self) -> Vec<Call>;

    /// The marks read from the instances' logs and the rig's own (an exit, a kill), in order.
    fn marks(&mut self) -> Vec<Mark>;

    /// The count of the requests of the mount's FUSE connection that wait for an answer.
    ///
    /// # Errors
    /// Text: the connection or its count cannot be read.
    fn waiting(&mut self) -> Result<u64, String>;

    /// Kills the instance that is handing over (SIGKILL) while the hand-over runs, starts it
    /// again as its service manager does after a failure, with the descriptor its store kept,
    /// and waits until exactly one instance runs: what came of it, in words.
    ///
    /// # Errors
    /// Text: no hand-over runs, or no single instance runs within the rig's wait.
    async fn kill_in_hand_over(&mut self) -> Result<String, String>;
}
