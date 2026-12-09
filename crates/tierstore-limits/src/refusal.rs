//! What a request is told when its charge does not fit: always the resource, its budget, what is
//! held of it and what the request needed.

use std::fmt;

use crate::resource::Resource;

/// A charge that did not fit now: the first resource of it that was over, with its numbers. The
/// accounts are as they were before the attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Over {
    /// The resource that was over.
    pub resource: Resource,
    /// The most a reservation may hold of it: the budget used, times its admission limit.
    pub budget: u64,
    /// What was held of it when the charge was tried.
    pub held: u64,
    /// What the request needed of it.
    pub needed: u64,
    /// What of `held` was in use.
    pub in_use: u64,
}

impl Over {
    /// The refusal of a request this left out, for the reason `why`.
    pub fn refusal(self, _why: Why) -> Refusal {
        todo!("not built yet")
    }
}

/// Why a request was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Only in-use items could have made room, and none of them can be let go.
    Full,
    /// The queue of the requests that wait for the resource was full.
    QueueFull {
        /// The requests that were waiting.
        waiting: u64,
        /// The most requests the queue holds.
        limit: u64,
    },
    /// The request waited for room and gave up first.
    WaitedOut,
}

impl fmt::Display for Why {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("not built yet")
    }
}

/// A request refused for want of a resource, with the numbers that decided it, for example
/// `descriptors: budget 12000, held 11990 (11980 in use), needed 15: every item that holds it is
/// in use`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The resource that was over.
    pub resource: Resource,
    /// The most the request could have been held to.
    pub budget: u64,
    /// What was held of the resource.
    pub held: u64,
    /// What the request needed of it.
    pub needed: u64,
    /// What of `held` was in use.
    pub in_use: u64,
    /// Why the request was not let in.
    pub why: Why,
}

impl fmt::Display for Over {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("not built yet")
    }
}

impl std::error::Error for Over {}

impl fmt::Display for Refusal {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("not built yet")
    }
}

impl std::error::Error for Refusal {}
