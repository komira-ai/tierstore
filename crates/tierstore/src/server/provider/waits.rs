//! What a `Mount` waits on, and what it is answered when it gets no directory, in the log.
//!
//! A `Mount` waits for its source's preparation, which first asks the store for its tree's list
//! and learns its size, holding none of it; then is admitted by that size, or waits for its
//! admission in the queue of the tree lists of the process's resource manager (module `lists`),
//! at a place in that queue; then, admitted, reads the list and checks and places the tree; and
//! last, its list let go, writes the tree's root and waits for the read path to open its session
//! (the tree's bytes reserved, its packs opened). Each preparation says which of these it does and
//! since when, on the cache's clock, and its place in the queue while it waits there
//! ([`Progress`]).
//!
//! A `Mount` still waiting after [`HELD_PAST`], and one answered "not ready" at the end of its
//! wait, are said in the log with what the preparation does and for how long (and, in the queue,
//! its place and the bytes it waits for), and the numbers of the tree lists ([`Queue`]): the bytes
//! held of the budget, the preparations admitted by what they do, those waiting for admission, and
//! the others by what they do, each with the age of the oldest. A `Mount` refused (`FAILED_PRECONDITION`) and a call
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
    /// It asks the store for the tree's L2 sidecar (or its list) to learn its size, holding none
    /// of it.
    #[default]
    Size,
    /// It waits for the admission of its list, in the queue of the tree lists.
    Admit,
    /// Admitted, it reads the tree's L2 sidecar (or its list) and its roots from the store.
    Read,
    /// Admitted, it checks the list and places the tree.
    Make,
    /// Its list let go, it writes the tree's root, if it has one, and waits for the read path to
    /// open the tree's session.
    Open,
}

impl Doing {
    /// What the preparation does, in a line of the log.
    fn says(self) -> &'static str {
        match self {
            Self::Size => "asks the store for its tree's list, holding none of it",
            Self::Admit => "waits for the admission of its tree's list",
            Self::Read => "reads the tree's list from the store",
            Self::Make => "checks and places the tree",
            Self::Open => {
                "waits for the read path to open the tree's session (its root written, its bytes \
                 reserved, its packs opened)"
            }
        }
    }
}

/// What the admitted preparations do, in the numbers of the tree lists.
const ADMITTED: [(Doing, &str); 2] = [
    (Doing::Read, "reading a list"),
    (Doing::Make, "making a tree"),
];

/// What the preparations that hold nothing of their list, and do not wait for its admission, do.
const OTHERS: [(Doing, &str); 2] = [
    (Doing::Size, "asking for a list"),
    (Doing::Open, "opening a session"),
];

/// A preparation's place in the queue of the tree lists: the order it joined in among the
/// preparations of the process, and the bytes it waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Queued {
    pub place: u64,
    pub bytes: u64,
}

/// What one preparation does, since when on the cache's clock, and its place in the queue while
/// it waits for admission: what its source's `Mount`s read, set as the preparation begins
/// ([`Doing::Size`]) and as it goes.
#[derive(Debug, Default)]
pub(super) struct Progress(Mutex<(Doing, u64, Option<Queued>)>);

impl Progress {
    /// The preparation does `doing` from `now_ms`.
    pub(super) fn set(&self, doing: Doing, now_ms: u64) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = (doing, now_ms, None);
    }

    /// The preparation waits for admission from `now_ms`, at `queued`.
    pub(super) fn queue(&self, queued: Queued, now_ms: u64) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) =
            (Doing::Admit, now_ms, Some(queued));
    }

    /// What the preparation does, and since when.
    pub(super) fn get(&self) -> (Doing, u64) {
        let (doing, since_ms, _) = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (doing, since_ms)
    }

    /// Its place in the queue, while it waits for admission.
    pub(super) fn queued(&self) -> Option<Queued> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).2
    }
}

/// The preparations of the process by what they do, each kind with its count and the start of the
/// oldest, the places of those that wait for admission, and the account of the tree lists.
#[derive(Debug)]
pub(super) struct Queue {
    held: u64,
    budget: u64,
    doing: BTreeMap<Doing, (u64, u64)>,
    places: Vec<u64>,
}

impl Queue {
    /// No preparation, with `held` bytes of the tree lists' `budget` held.
    pub(super) fn new(held: u64, budget: u64) -> Self {
        Self {
            held,
            budget,
            doing: BTreeMap::new(),
            places: Vec::new(),
        }
    }

    /// A preparation that does what `progress` says, since when it says.
    pub(super) fn add(&mut self, progress: &Progress) {
        let (doing, since_ms) = progress.get();
        let (count, oldest) = self.doing.entry(doing).or_insert((0, since_ms));
        *count += 1;
        *oldest = (*oldest).min(since_ms);
        if let Some(queued) = progress.queued() {
            self.places.push(queued.place);
        }
    }

    /// Where `queued` stands in the queue: its place counted from the head, and how many wait.
    fn place_of(&self, queued: Queued) -> (usize, usize) {
        let ahead = self.places.iter().filter(|place| **place <= queued.place);
        (ahead.count(), self.places.len())
    }

    /// The numbers, at `now_ms`: `tree lists: H of B bytes held, N <doing> (the oldest for S
    /// s)...; W waiting for admission (the oldest for S s); N <doing> (the oldest for S s)...`.
    pub(super) fn says(&self, now_ms: u64) -> String {
        let (mut admitted, mut others) = (String::new(), String::new());
        for (into, list, sep) in [(&mut admitted, ADMITTED, ","), (&mut others, OTHERS, ";")] {
            for (doing, words) in list {
                if let Some((count, oldest)) = self.doing.get(&doing) {
                    let age = secs(now_ms, *oldest);
                    // Writing to a `String` does not fail.
                    let _ = write!(into, "{sep} {count} {words} (the oldest for {age} s)");
                }
            }
        }
        let waiting = self.doing.get(&Doing::Admit).map_or_else(
            || "0 waiting for admission".to_owned(),
            |(count, oldest)| {
                let age = secs(now_ms, *oldest);
                format!("{count} waiting for admission (the oldest for {age} s)")
            },
        );
        format!(
            "tree lists: {} of {} bytes held{admitted}; {waiting}{others}",
            self.held, self.budget
        )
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

/// The line of a `Mount` of the source at `path` that waits for a preparation whose `progress`
/// says what it does, among the preparations `queue`, at `now_ms`, `more` of the same not said
/// since the last line.
pub(super) fn waiting(
    path: &str,
    waited: Waited,
    progress: &Progress,
    queue: &Queue,
    (now_ms, more): (u64, u64),
) -> String {
    let what = match waited {
        Waited::Held => format!("waits past {} s", HELD_PAST.as_secs()),
        Waited::NotReady(wait) => format!("is answered not ready after {} s", wait.as_secs()),
    };
    let (doing, since_ms) = progress.get();
    let place = progress.queued().map_or_else(String::new, |queued| {
        let (at, of) = queue.place_of(queued);
        format!(" of {} bytes, {at} of {of} in the queue", queued.bytes)
    });
    format!(
        "tierstore: mount provider: a Mount of {path} {what}: its preparation {}{place}, for {} s; \
         {}{}",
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
