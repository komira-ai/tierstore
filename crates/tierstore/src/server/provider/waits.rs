//! What a `Mount` waits on, and what it is answered when it gets no directory, in the log.
//!
//! A `Mount` waits for its source's preparation, which first waits for one of the node's
//! `trees.prepare_concurrency` turns (FIFO, unbounded), then, holding it, reads the tree's list
//! from the store, checks and places the tree, and writes its root and opens its session (the
//! tree's bytes reserved from the admission, its packs opened). Each preparation says which of
//! these it does and since when, on the cache's clock ([`Progress`]).
//!
//! A `Mount` still waiting after [`HELD_PAST`], and one answered "not ready" at the end of its
//! wait, are said in the log with what the preparation does and for how long, and the numbers of
//! the table of turns ([`Queue`]): the turns held and by what, and the preparations waiting for
//! one, each with the age of the oldest. A `Mount` refused (`FAILED_PRECONDITION`) and a call
//! answered `UNAVAILABLE` for any other reason are said with the reason. Each condition (held or
//! not ready, by what the preparation does; refused; `UNAVAILABLE` by reason) has at most one line
//! every [`LOG_EVERY_MS`] on the cache's clock ([`Lines`]), which says how many of the same were
//! not written since the line before. So a burst of calls costs a few lines, and its numbers.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// How long a `Mount` waits for its tree before the log says what it waits on (when its own wait
/// is longer).
pub(super) const HELD_PAST: Duration = Duration::from_secs(5);

/// The least time between two lines of one condition, in milliseconds on the cache's clock.
pub(super) const LOG_EVERY_MS: u64 = 30_000;

/// What a preparation does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Doing {
    /// It waits for a turn.
    #[default]
    Turn,
    /// Holding a turn, it reads the tree's L2 sidecar (or its list) and its roots from the store.
    Read,
    /// It checks the list and places the tree.
    Make,
    /// It writes the tree's root, if it has one, and opens its session on the read path.
    Open,
}

impl Doing {
    /// What the preparation does, in a line of the log.
    fn says(self) -> &'static str {
        match self {
            Self::Turn => "waits for a turn to read and make its tree",
            Self::Read => "reads the tree's list from the store",
            Self::Make => "checks and places the tree",
            Self::Open => {
                "opens the tree's session (its root written, its bytes reserved, its packs opened)"
            }
        }
    }
}

/// What the preparations that hold a turn do, in the numbers of the table of turns.
const HOLDING: [(Doing, &str); 3] = [
    (Doing::Read, "reading a list"),
    (Doing::Make, "making a tree"),
    (Doing::Open, "opening a session"),
];

/// What one preparation does, and since when on the cache's clock: what its source's `Mount`s
/// read, set as the preparation begins ([`Doing::Turn`]) and as it goes.
#[derive(Debug, Default)]
pub(super) struct Progress(Mutex<(Doing, u64)>);

impl Progress {
    /// The preparation does `doing` from `now_ms`.
    pub(super) fn set(&self, doing: Doing, now_ms: u64) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = (doing, now_ms);
    }

    /// What the preparation does, and since when.
    pub(super) fn get(&self) -> (Doing, u64) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The preparations of the node by what they do, each kind with its count and the start of the
/// oldest, and the node's turns.
#[derive(Debug)]
pub(super) struct Queue {
    turns: usize,
    doing: BTreeMap<Doing, (u64, u64)>,
}

impl Queue {
    /// No preparation, of a node with `turns` turns.
    pub(super) fn new(turns: usize) -> Self {
        Self {
            turns,
            doing: BTreeMap::new(),
        }
    }

    /// A preparation that does what `progress` says, since when it says.
    pub(super) fn add(&mut self, (doing, since_ms): (Doing, u64)) {
        let (count, oldest) = self.doing.entry(doing).or_insert((0, since_ms));
        *count += 1;
        *oldest = (*oldest).min(since_ms);
    }

    /// The numbers, at `now_ms`: `turns: H of T held, N <doing> (the oldest for S s)...; W waiting
    /// (the oldest for S s)`.
    pub(super) fn says(&self, now_ms: u64) -> String {
        let mut held = 0;
        let mut what = String::new();
        for (doing, words) in HOLDING {
            if let Some((count, oldest)) = self.doing.get(&doing) {
                held += count;
                let age = secs(now_ms, *oldest);
                // Writing to a `String` does not fail.
                let _ = write!(what, ", {count} {words} (the oldest for {age} s)");
            }
        }
        let waiting = self.doing.get(&Doing::Turn).map_or_else(
            || "0 waiting".to_owned(),
            |(count, oldest)| {
                let age = secs(now_ms, *oldest);
                format!("{count} waiting (the oldest for {age} s)")
            },
        );
        format!("turns: {held} of {} held{what}; {waiting}", self.turns)
    }
}

/// The whole seconds from `since_ms` to `now_ms`, 0 if the clock is behind it.
fn secs(now_ms: u64, since_ms: u64) -> u64 {
    now_ms.saturating_sub(since_ms) / 1000
}

/// A condition the log says once at most every [`LOG_EVERY_MS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Condition {
    /// A `Mount` still waits after [`HELD_PAST`] while its preparation does this.
    Held(Doing),
    /// A `Mount` is answered "not ready" while its preparation does this.
    NotReady(Doing),
    /// A `Mount` is refused (`FAILED_PRECONDITION`).
    Refused,
    /// A call is answered `UNAVAILABLE` for the reason of this label.
    Unavailable(&'static str),
}

/// When each condition was last said, and how many of it were not said since.
#[derive(Debug, Default)]
pub(super) struct Lines(Mutex<BTreeMap<Condition, (Option<u64>, u64)>>);

impl Lines {
    /// Whether a line of `condition` is due at `now_ms` (the first, or one [`LOG_EVERY_MS`] or
    /// more after the last), with the count of the same not said since the last line; one not due
    /// is counted.
    pub(super) fn due(&self, condition: Condition, now_ms: u64) -> Option<u64> {
        let mut lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (last, more) = lines.entry(condition).or_insert((None, 0));
        if let Some(at) = *last
            && now_ms.saturating_sub(at) < LOG_EVERY_MS
        {
            *more += 1;
            return None;
        }
        *last = Some(now_ms);
        Some(std::mem::take(more))
    }
}

/// How a `Mount` that waits for its tree ends its line.
#[derive(Clone, Copy, Debug)]
pub(super) enum Waited {
    /// It still waits, past [`HELD_PAST`].
    Held,
    /// It is answered "not ready" after this wait.
    NotReady(Duration),
}

/// The line of a `Mount` of the source at `path` that waits for a preparation that does
/// `(doing, since_ms)`, among the preparations `queue`, at `now_ms`, `more` of the same not said
/// since the last line.
pub(super) fn waiting(
    path: &str,
    waited: Waited,
    (doing, since_ms): (Doing, u64),
    queue: &Queue,
    (now_ms, more): (u64, u64),
) -> String {
    let what = match waited {
        Waited::Held => format!("waits past {} s", HELD_PAST.as_secs()),
        Waited::NotReady(wait) => format!("is answered not ready after {} s", wait.as_secs()),
    };
    format!(
        "tierstore: mount provider: a Mount of {path} {what}: its preparation {}, for {} s; {}{}",
        doing.says(),
        secs(now_ms, since_ms),
        queue.says(now_ms),
        since(more)
    )
}

/// The line of a `Mount` of the source at `path` refused for `why`, `more` of the same not said
/// since the last line.
pub(super) fn refused(path: &str, why: &str, more: u64) -> String {
    format!(
        "tierstore: mount provider: a Mount of {path} is refused: {why}{}",
        since(more)
    )
}

/// The line of a call answered `UNAVAILABLE` under `label` for `why`, `more` of the same not said
/// since the last line.
pub(super) fn unavailable(label: &str, why: &str, more: u64) -> String {
    format!(
        "tierstore: mount provider: a call is answered UNAVAILABLE ({label}): {why}{}",
        since(more)
    )
}

/// How many lines of the same condition were not written since the last, if any.
fn since(more: u64) -> String {
    if more == 0 {
        String::new()
    } else {
        format!("; {more} more since the last line")
    }
}

#[cfg(test)]
#[path = "waits_tests.rs"]
mod tests;
