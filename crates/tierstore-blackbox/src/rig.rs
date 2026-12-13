//! What a case asks of the node under test and of its upstream: the agent's three calls, a read of
//! a tree through the mount, files of the mount held open, a stand-in job run in it as a farm job's
//! process, what the node shows from outside (its placements on disk, its resident memory, its
//! queue gauges, whether it runs, the requests it sent upstream), and what the rig does to it
//! (writes trees into the upstream, stalls or fails the upstream, kills and starts the node again,
//! fills its disk), with the rig's clock. [`Live`](crate::live::Live) is the rig of a running node; the
//! cases' tests have a rig of their own, whose clock moves when a case pauses.

use std::path::{Path, PathBuf};
use std::time::Duration;

use objstore_s3::s3::fake::Serving;
use tierstore_trees_api::provider::v1::Source;

use crate::job::{Job, Seen};
use crate::metrics::Gauges;
use crate::provider::Refusal;
use crate::tree::{Tree, TreeFault};

/// A way tierstore is switched from one process to another (the case `switch`): what the hosts'
/// updates, restarts and crashes do to the two units `tierstore@a` and `tierstore@b`, whose
/// descriptor stores keep the FUSE device for as long as systemd keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// The update hook: the other instance is started while the live one runs; the live one
    /// hands its sockets and mount over and exits by itself with status 0. Its store is dropped
    /// with the unit's stop.
    HandOver,
    /// `systemctl restart`: SIGTERM, the wait for the exit, and the same instance started again
    /// with the descriptors its store kept.
    Restart,
    /// A crash and the restart after it: SIGKILL, and the same instance started again with the
    /// descriptors its store kept.
    Crash,
    /// hostkeeper's force: `systemctl stop` of each running instance, which drops its store, then
    /// both instances started at once (no start marker holds either back).
    Force,
    /// As [`Switch::Force`], with only the live instance started again.
    ForceOne,
}

impl Switch {
    /// Every way, in the order the case runs them.
    pub const ALL: [Switch; 5] = [
        Switch::HandOver,
        Switch::Restart,
        Switch::Crash,
        Switch::Force,
        Switch::ForceOne,
    ];

    /// The way's name, as a report prints it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Switch::HandOver => "hand-over",
            Switch::Restart => "restart",
            Switch::Crash => "crash",
            Switch::Force => "force",
            Switch::ForceOne => "force-one",
        }
    }

    /// Whether the way keeps the unit's descriptor store, and with it the mount a job holds.
    #[must_use]
    pub fn keeps_the_mount(self) -> bool {
        !matches!(self, Switch::Force | Switch::ForceOne)
    }
}

/// The rig of a case (module docs). Errors other than the provider's are text: they end the case.
#[expect(
    async_fn_in_trait,
    reason = "the cases and the tests of this crate are its only callers, and none sends a future to another thread"
)]
pub trait Rig {
    /// The agent's Prepare of `source` with the tree whose list is `tree`.
    async fn prepare(&mut self, source: &Source, tree: &str) -> Result<(), Refusal>;

    /// The agent's Mount of `source`: the directory of its tree.
    async fn mount(&mut self, source: &Source) -> Result<PathBuf, Refusal>;

    /// The agent's Release of `source`.
    async fn release(&mut self, source: &Source) -> Result<(), Refusal>;

    /// Reads `tree` at `at` as a job would ([`Tree::check`]).
    async fn read(&mut self, at: &Path, tree: &Tree) -> Result<(), TreeFault>;

    /// The placements the node keeps on disk.
    fn placements(&mut self) -> Result<usize, String>;

    /// The node's resident memory, in bytes.
    fn resident(&mut self) -> Result<u64, String>;

    /// The status and body of the node's `/readyz`.
    async fn ready(&mut self) -> Result<(u16, String), String>;

    /// The `len` bytes of the object `key` of the upstream, read through the node's S3 front.
    async fn front_read(&mut self, key: &str, len: u64) -> Result<Vec<u8>, String>;

    /// The node's gauges of its preparations, sources and blocking threads.
    async fn gauges(&mut self) -> Result<Gauges, String>;

    /// The directory the node's mount is at: the root of every directory a Mount answers and of
    /// the put directory.
    fn mountpoint(&self) -> PathBuf;

    /// Runs `job` as a farm job's process, uid 1000 of its container ([`crate::job`]): what it
    /// saw.
    ///
    /// # Errors
    /// Text: the job could not be run, or printed no report.
    async fn job(&mut self, job: &Job) -> Result<Seen, String>;

    /// Opens the first file of `tree` at `at` and holds it open, as a job's process holds its
    /// input, until [`Rig::let_go`].
    fn hold(&mut self, at: &Path, tree: &Tree) -> Result<(), String>;

    /// Reads each held file again from its start through the descriptor held: one line for each
    /// whose bytes are not its own or that cannot be read, none when every one read as itself.
    async fn read_held(&mut self) -> Vec<String>;

    /// Closes every held file.
    fn let_go(&mut self);

    /// Writes `tree` into the upstream.
    async fn put(&mut self, tree: &Tree) -> Result<(), String>;

    /// Makes the upstream serve as `serving` says.
    async fn serve_as(&mut self, serving: Serving) -> Result<(), String>;

    /// The requests a stall of the upstream has held so far.
    async fn stalled(&mut self) -> Result<u64, String>;

    /// The requests the upstream has had that name the object `key`, of every method.
    async fn requests_of(&mut self, key: &str) -> Result<u64, String>;

    /// Kills the node (SIGKILL) and starts it again on the same files.
    async fn restart(&mut self) -> Result<(), String>;

    /// Switches the node by `how` ([`Switch`]), the rig being of a case that runs two units: what
    /// came of the start of each instance it started, in words. The instances that were started
    /// need not all be running at its end ([`Rig::running`]).
    ///
    /// # Errors
    /// Text: the switch could not be made, or no instance it started came up.
    async fn switch(&mut self, how: Switch) -> Result<String, String>;

    /// Begins the hand-over of [`Switch::HandOver`] and returns while it runs: the other
    /// instance started beside the live one, and what came of its start, in words. The case reads
    /// and asks meanwhile, and looks for its end with [`Rig::hand_over_ended`].
    ///
    /// # Errors
    /// Text: the other instance runs already, or did not come up.
    async fn begin_hand_over(&mut self) -> Result<String, String>;

    /// The end of the hand-over [`Rig::begin_hand_over`] began: none while the live instance still
    /// runs within the rig's wait for its exit; then what came of it, in words, or why it failed
    /// (the live instance did not exit by itself with status 0 within the wait, or the new one's
    /// provider socket took no connection).
    async fn hand_over_ended(&mut self) -> Option<Result<String, String>>;

    /// Whether a connection to the node's provider socket is taken now: a socket file is at its
    /// path and a process listens on it.
    fn socket_listens(&mut self) -> bool;

    /// The letters of the instances that run (`a`, `b`), in order.
    fn running(&mut self) -> Vec<char>;

    /// Whether the node still runs.
    fn alive(&mut self) -> bool;

    /// Fills the disk of the node's cache: the bytes written.
    fn fill_disk(&mut self) -> Result<u64, String>;

    /// Gives back what [`Rig::fill_disk`] took.
    fn free_disk(&mut self) -> Result<(), String>;

    /// The time since the rig started.
    fn now(&self) -> Duration;

    /// Waits `time`.
    async fn pause(&mut self, time: Duration);

    /// Stops the node and its upstream.
    async fn stop(self) -> Result<(), String>;
}
