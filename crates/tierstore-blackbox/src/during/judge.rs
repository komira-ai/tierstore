//! Every call of a load against the contract of a mount across a switch (README.md, "The mount
//! during an update"): a request on the mount is answered, with data or a real error, within the
//! bound of its arrival; the bound holds during the switch and not only after it; a handle opened
//! before the switch reads the same bytes after it.
//!
//! What a call may be answered with:
//!
//! - a lookup of a path the tree does not have: ENOENT, and nothing else;
//! - a read of the tree whose fills the upstream stalls: its bytes, within the bound of the
//!   upstream serving again (or of its arrival, if later), through every switch: the node's
//!   parked-read bound ([`parked_read_bound`]: its fetch engine's wait for a store that does not
//!   answer, and `fs.fetch_timeout`) is the contract a job sees, and a hand-over does not shorten
//!   it; EIO only once the read waited that bound;
//! - a request a force overlaps (made before the force ended and answered after it began), and a
//!   read of a handle opened before a force: any error, since a force stops the unit and drops the
//!   store that keeps the mount's connection, which ends the connection and its handles;
//! - a call to the provider's socket: a success, or the agent's "ask again"; no answer at all
//!   only in a switch that stops the instance that serves the socket (a restart, a crash, a force,
//!   a kill), never in a hand-over;
//! - anything else on the mount: success with the tree's bytes and entries.
//!
//! A wrong answer (bytes or entries the tree does not have) is never allowed, and a call on the
//! mount that is not answered within the bound fails however it is answered later. A hand-over
//! whose `ack` and `bye` are not in the instances' logs fails, and so does one in whose span from
//! `ack` to `bye` no call of the load was made: a load that did not reach the window says nothing
//! of it.

use std::collections::BTreeMap;
use std::time::Duration;

use super::calls::{Answer, Call, Mark, Marker, Op};
use crate::provider::Code;
use crate::rig::Switch;

/// `ENOENT`.
pub const ENOENT: i32 = 2;
/// `EIO`.
pub const EIO: i32 = 5;

/// A switch the load ran through, on the rig's clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// How a report names it (`hand-over 2`).
    pub label: String,
    pub switch: Switch,
    /// The old instance was killed in it ([`super::Loads::kill_in_hand_over`]): no `bye` comes.
    pub killed: bool,
    /// When the rig began it, and when it was over (the old instance gone, one instance serving).
    pub begin: Duration,
    pub end: Duration,
    /// The marks of a hand-over in the instances' logs, once [`Window::marked`] found them.
    pub ack: Option<Duration>,
    pub bye: Option<Duration>,
}

impl Window {
    /// The window of `switch` from `begin` to `end`, with no marks yet.
    #[must_use]
    pub fn new(label: String, switch: Switch, begin: Duration, end: Duration) -> Self {
        Self {
            label,
            switch,
            killed: false,
            begin,
            end,
            ack: None,
            bye: None,
        }
    }

    /// The window with the first `ack` and the first `bye` of `marks` within it.
    #[must_use]
    pub fn marked(mut self, marks: &[Mark]) -> Self {
        let first = |marker: Marker| {
            marks
                .iter()
                .filter(|mark| mark.marker == marker)
                .map(|mark| mark.at)
                .find(|at| (self.begin..=self.end).contains(at))
        };
        self.ack = first(Marker::Ack);
        self.bye = first(Marker::Bye);
        self
    }

    /// Whether it cuts the mount: a force drops the store that keeps the connection.
    fn cuts(&self) -> bool {
        matches!(self.switch, Switch::Force | Switch::ForceOne)
    }

    /// Whether it stops the instance that serves the provider's socket for a time.
    fn stops_the_socket(&self) -> bool {
        self.killed || self.switch != Switch::HandOver
    }

    /// Whether a call made at `start` and answered at `end` (none: not answered) overlaps it.
    fn overlaps(&self, start: Duration, end: Option<Duration>) -> bool {
        start <= self.end && end.is_none_or(|end| end >= self.begin)
    }

    /// The span the load must reach: from `ack` to `bye` (to the end, when the old instance was
    /// killed); none for a switch that is not a hand-over, or one without its marks.
    fn span(&self) -> Option<(Duration, Duration)> {
        if self.switch != Switch::HandOver {
            return None;
        }
        let ack = self.ack?;
        let until = if self.killed { self.end } else { self.bye? };
        Some((ack, until))
    }
}

/// The bounds of the contract a load is judged by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// The bound of every request on the mount, from its arrival to its answer.
    pub bound: Duration,
    /// When the upstream served the stalled tree's fills again, on the rig's clock; none while it
    /// did not. A read of the stalled tree is answered within the bound of then, or of its arrival
    /// if that is later: its bytes came then.
    pub served: Option<Duration>,
    /// The node's parked-read bound: how long a read whose bytes do not come waits before it is
    /// answered `EIO` (the fetch engine's wait for a store that does not answer, and
    /// `fs.fetch_timeout`; [`parked_read_bound`]).
    pub parked_bound: Duration,
}

/// The node's wait for a store that does not answer before a fill fails (`store.unavailable_wait`
/// of its fetch engine, which the rig's node file leaves at its default: `unavailable_wait_ms` of
/// `EngineConfig::default` in `crates/tierstore-fetch/src/config.rs`; a change there changes this).
pub const UNAVAILABLE_WAIT: Duration = Duration::from_secs(600);

/// The node's parked-read bound when its `fs.fetch_timeout` is `fetch_timeout`: a read of a tree
/// whose bytes do not come is answered `EIO` no sooner, through a hand-over too.
#[must_use]
pub fn parked_read_bound(fetch_timeout: Duration) -> Duration {
    UNAVAILABLE_WAIT.saturating_add(fetch_timeout)
}

/// What came of a judgment: what failed (none: the load passed) and what it saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub failures: Vec<String>,
    pub notes: Vec<String>,
}

/// Calls that failed alike: how many, and the first of them in words.
#[derive(Debug)]
struct Faults {
    count: usize,
    first: String,
}

/// Judges `calls` and `windows` by `rules` (module docs).
#[must_use]
pub fn judge(calls: &[Call], windows: &[Window], rules: &Rules) -> Verdict {
    let mut verdict = Verdict::default();
    let mut faults: BTreeMap<(Op, String), Faults> = BTreeMap::new();
    let mut allowed = 0usize;
    for call in calls {
        match fault(call, windows, rules) {
            Ok(true) => allowed += 1,
            Ok(false) => {}
            Err(what) => {
                let entry = faults.entry((call.op, what)).or_insert_with(|| Faults {
                    count: 0,
                    first: describe(call, windows),
                });
                entry.count += 1;
            }
        }
    }
    for ((op, what), seen) in faults {
        verdict.failures.push(format!(
            "{} {} call(s) {what}; the first: {}",
            seen.count,
            op.name(),
            seen.first
        ));
    }
    for window in windows {
        window_check(window, calls, &mut verdict);
    }
    verdict.notes.push(summary(calls, allowed));
    verdict
}

/// Whether `call` is answered as the contract allows: `Ok(true)` when only an error a switch
/// allows made it so, `Ok(false)` when it is a success; the fault in words otherwise.
fn fault(call: &Call, windows: &[Window], rules: &Rules) -> Result<bool, String> {
    let Some((end, answer)) = &call.done else {
        return Err("were not answered".to_owned());
    };
    if !call.op.on_the_mount() {
        return provider_fault(call, answer, *end, windows);
    }
    let took = end.saturating_sub(call.start);
    let bound = rules.bound;
    match (call.op, rules.served) {
        (Op::Cold, Some(served)) if end.saturating_sub(served.max(call.start)) > bound => {
            return Err(format!(
                "were answered past the bound of {bound:?} after the upstream served"
            ));
        }
        (Op::Cold, None) if took > rules.parked_bound.saturating_add(bound) => {
            return Err(format!(
                "were answered past the parked-read bound of {:?} and the bound",
                rules.parked_bound
            ));
        }
        (Op::Cold, _) => {}
        _ if took > bound => return Err(format!("were answered past the bound of {bound:?}")),
        _ => {}
    }
    match answer {
        Answer::Done if call.op == Op::Missing => {
            Err("found a path the tree does not have".to_owned())
        }
        Answer::Done => Ok(false),
        Answer::Wrong(_) => Err("were answered with what the tree does not have".to_owned()),
        Answer::Refused(refusal) => Err(format!("were refused ({:?})", refusal.code)),
        Answer::Errno(errno) => {
            let cut = windows.iter().filter(|w| w.cuts());
            let allowed = (call.op == Op::Missing && *errno == ENOENT)
                || (call.op == Op::Cold && *errno == EIO && took >= rules.parked_bound)
                || cut.clone().any(|w| w.overlaps(call.start, Some(*end)))
                || (call.op == Op::Held && cut.clone().any(|w| call.start >= w.begin));
            match (allowed, call.op == Op::Missing) {
                (true, true) => Ok(false),
                (true, false) => Ok(true),
                (false, _) => Err(format!("failed with {}", errno_name(*errno))),
            }
        }
    }
}

/// Whether the provider's answer `answer` to `call`, given at `end`, is one the agent takes:
/// `Ok(false)`, or the fault in words.
fn provider_fault(
    call: &Call,
    answer: &Answer,
    end: Duration,
    windows: &[Window],
) -> Result<bool, String> {
    let Answer::Refused(refusal) = answer else {
        return Ok(false);
    };
    if refusal.fails_the_start() {
        return Err(format!(
            "were refused as a failed start ({:?})",
            refusal.code
        ));
    }
    let stopped = windows
        .iter()
        .any(|w| w.stops_the_socket() && w.overlaps(call.start, Some(end)));
    if refusal.code == Code::NoAnswer && !stopped {
        return Err("had no answer of the provider's socket".to_owned());
    }
    Ok(false)
}

/// The name of `errno`, as the system says it.
fn errno_name(errno: i32) -> String {
    std::io::Error::from_raw_os_error(errno).to_string()
}

/// `call` in words: its lane, what it was of, when it was made (and in which switch), and how it
/// was answered.
fn describe(call: &Call, windows: &[Window]) -> String {
    let during = windows
        .iter()
        .find(|w| (w.begin..=w.end).contains(&call.start))
        .map_or_else(String::new, |w| format!(" during {}", w.label));
    let answered = match &call.done {
        None => "no answer".to_owned(),
        Some((end, answer)) => {
            let took = end.saturating_sub(call.start);
            let how = match answer {
                Answer::Done => "success".to_owned(),
                Answer::Errno(errno) => errno_name(*errno),
                Answer::Wrong(what) => what.clone(),
                Answer::Refused(refusal) => refusal.to_string(),
            };
            format!("{how} after {took:?}")
        }
    };
    format!(
        "lane {}, {}, made at {:?}{during}: {answered}",
        call.lane, call.what, call.start
    )
}

/// The checks of `window` itself (module docs): its marks, and that the load reached its span.
fn window_check(window: &Window, calls: &[Call], verdict: &mut Verdict) {
    if window.switch != Switch::HandOver {
        let made = calls
            .iter()
            .filter(|c| {
                c.op.on_the_mount() && window.overlaps(c.start, c.done.as_ref().map(|d| d.0))
            })
            .count();
        verdict.notes.push(format!(
            "{}: {made} call(s) on the mount overlapped it, over {:?}",
            window.label,
            window.end.saturating_sub(window.begin)
        ));
        return;
    }
    if window.ack.is_none() {
        verdict.failures.push(format!(
            "{}: the new instance's log has no ack within it, so its window cannot be judged",
            window.label
        ));
    }
    if window.bye.is_none() && !window.killed {
        verdict.failures.push(format!(
            "{}: the old instance's log has no bye within it, so its window cannot be judged",
            window.label
        ));
    }
    let Some((from, until)) = window.span() else {
        return;
    };
    let within: Vec<&Call> = calls
        .iter()
        .filter(|c| c.op.on_the_mount() && (from..=until).contains(&c.start))
        .collect();
    if within.is_empty() {
        verdict.failures.push(format!(
            "{}: no call of the load was made in the {:?} from ack to {}, so the load did not reach the window",
            window.label,
            until.saturating_sub(from),
            if window.killed { "the end" } else { "bye" }
        ));
        return;
    }
    let longest = within.iter().filter_map(|c| c.took()).max();
    let open = within.iter().filter(|c| c.done.is_none()).count();
    verdict.notes.push(format!(
        "{}: ack to {} {:?}, {} call(s) made in it, the longest answered in {:?}, {open} not answered",
        window.label,
        if window.killed { "the end" } else { "bye" },
        until.saturating_sub(from),
        within.len(),
        longest.unwrap_or_default(),
    ));
}

/// The load in a line: its calls by op, those an allowed error answered, and the longest on the
/// mount.
fn summary(calls: &[Call], allowed: usize) -> String {
    let mut by_op: BTreeMap<Op, usize> = BTreeMap::new();
    for call in calls {
        *by_op.entry(call.op).or_default() += 1;
    }
    let ops: Vec<String> = by_op
        .iter()
        .map(|(op, n)| format!("{n} {}", op.name()))
        .collect();
    let longest = calls
        .iter()
        .filter(|c| c.op.on_the_mount())
        .filter_map(Call::took)
        .max()
        .unwrap_or_default();
    format!(
        "{} call(s) of the load ({}); {allowed} answered with an error a switch allows; the longest on the mount answered in {longest:?}",
        calls.len(),
        ops.join(", ")
    )
}

#[cfg(test)]
#[path = "judge_tests.rs"]
mod tests;
