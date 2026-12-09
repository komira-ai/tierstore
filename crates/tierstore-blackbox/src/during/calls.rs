//! One call of the load and its answer, and the marks of a switch, each at a time of the rig's
//! clock.

use std::time::Duration;

use crate::provider::Refusal;

/// What a call of the load did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Op {
    /// A stat of the mount's root.
    Root,
    /// A lookup (stat) of a fresh placed path, `mount-provider/<agent>/<run>/<index>`.
    Placed,
    /// A lookup (stat) of a file of a held tree.
    Lookup,
    /// A read of a file of a held tree, whole, checked against the tree's bytes.
    Read,
    /// A listing of a directory of a held tree.
    Listing,
    /// A lookup of a path a held tree does not have: the answer must be ENOENT.
    Missing,
    /// A file of the put interface created (`<name>.part`), written and closed.
    PutWrite,
    /// The commit of the file a write made: its rename from `<name>.part` to `<name>`.
    PutCommit,
    /// A read, at offset 0, of a handle opened before the switches.
    Held,
    /// A read of a file of the tree whose fills the upstream stalls.
    Cold,
    /// The agent's Prepare of a fresh source, on the provider's socket.
    Prepare,
    /// The agent's Mount of it.
    Mount,
}

impl Op {
    /// The op's name, as a report says it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Op::Root => "stat of the root",
            Op::Placed => "lookup of a placed path",
            Op::Lookup => "lookup",
            Op::Read => "read",
            Op::Listing => "listing",
            Op::Missing => "lookup of a missing path",
            Op::PutWrite => "put write",
            Op::PutCommit => "put commit",
            Op::Held => "read of a held handle",
            Op::Cold => "read of the stalled tree",
            Op::Prepare => "Prepare",
            Op::Mount => "Mount",
        }
    }

    /// Whether the op is a request on the mount (the provider's two calls are not).
    #[must_use]
    pub fn on_the_mount(self) -> bool {
        !matches!(self, Op::Prepare | Op::Mount)
    }
}

/// How a call was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It succeeded, with the bytes and entries the tree has.
    Done,
    /// The error the system call returned (`errno`).
    Errno(i32),
    /// It succeeded with what the tree does not have: a wrong answer.
    Wrong(String),
    /// The provider did not do what was asked.
    Refused(Refusal),
}

/// One call of the load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The lane that made it.
    pub lane: usize,
    pub op: Op,
    /// The path or source it was of.
    pub what: String,
    /// When it was made.
    pub start: Duration,
    /// When it was answered, and how; none: it was not answered by the load's stop.
    pub done: Option<(Duration, Answer)>,
}

impl Call {
    /// How long it took, to its answer.
    #[must_use]
    pub fn took(&self) -> Option<Duration> {
        self.done
            .as_ref()
            .map(|(end, _)| end.saturating_sub(self.start))
    }
}

/// What a line of an instance's log, or the rig, says of a switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// The new instance has checked the offer and sends `ack` (its line "asking the running
    /// instance for its mount and sockets took"): the old one begins its quiesce.
    Ack,
    /// The new instance has the old one's `done` ("the running instance's quiesce of its mount
    /// took").
    Quiesced,
    /// The old instance has said `bye` ("a successor serves the mount"): the new one reads the
    /// mount from now on.
    Bye,
    /// The new instance took the cache's write role ("took the write role in").
    WriteRole,
    /// An instance serves the provider's socket ("the mount provider is at").
    Provider,
    /// The rig saw the instance's process end.
    Exit,
    /// The rig killed the instance (SIGKILL).
    Killed,
}

/// A marker of the instance `unit` (`a`, `b`), seen at `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub at: Duration,
    pub unit: char,
    pub marker: Marker,
}
