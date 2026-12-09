//! What a request is told when its charge does not fit: always the resource, its budget, what is
//! held of it and what the request needed.

use std::fmt;

use crate::resource::Resource;

/// A charge that did not fit now: the first resource of it that was over, with its numbers. What
/// was charged of the other resources is released again, and the refusal is counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{resource}: budget {budget}, held {held} ({in_use} in use), needed {needed}")]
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
    pub fn refusal(self, why: Why) -> Refusal {
        Refusal {
            resource: self.resource,
            budget: self.budget,
            held: self.held,
            needed: self.needed,
            in_use: self.in_use,
            why,
        }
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
    /// There was room for the request, but not beside what the requests that wait for the
    /// resource need of it: [`Manager::reserve`](crate::Manager::reserve) and
    /// [`Manager::admit`](crate::Manager::admit) leave that room to them
    /// ([`Manager::try_reserve`](crate::Manager::try_reserve) and
    /// [`Manager::draw`](crate::Manager::draw) do not look at the queues).
    Claimed {
        /// What the waiting requests need of the resource, together.
        claimed: u64,
    },
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Why::Full => f.write_str("every item that holds it is in use"),
            Why::QueueFull { waiting, limit } => write!(
                f,
                "the queue of requests that wait for it is full ({waiting} waiting, limit {limit})"
            ),
            Why::WaitedOut => f.write_str("the request waited for room and gave up"),
            Why::Claimed { claimed } => write!(
                f,
                "requests that wait for it need {claimed} of it, and come first"
            ),
        }
    }
}

/// A request refused for want of a resource, with the numbers that decided it, for example
/// `descriptors: budget 12000, held 11990 (11980 in use), needed 15: every item that holds it is
/// in use`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{resource}: budget {budget}, held {held} ({in_use} in use), needed {needed}: {why}")]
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
