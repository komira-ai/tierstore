//! The mount during a live update, under load (README.md, "The mount during an update"): the
//! cases `fuse-handover`, `fuse-stalled`, `fuse-lost-reply` and `fuse-ways`.
//!
//! The contract: while tierstore is switched from one process to another, every request on its
//! mount (a stat of the root, a lookup of a placed path, lookups, reads and listings of trees,
//! writes and commits of the put directory, reads of handles opened before) is answered, with
//! data or a real error, within [`BOUND`] of its arrival; the bound holds during the switch, from
//! the new instance's `ack` to the old one's `bye`, and not only after it; a handle opened before
//! the switch reads the same bytes after it; and no request the old instance read is left without
//! an answer: the kernel's count of the connection's waiting requests is 0 within
//! [`WAITING_WITHIN`] of `bye` (in `fuse-stalled`, whose stalled reads stay parked through the
//! hand-overs, within that of the upstream serving again), with the load held.
//!
//! Each case starts the node as the two units `tierstore@a` and `tierstore@b`, fills its cache
//! (trees of many files, each held mounted for the load, and many trees of one file each, read and
//! released, so that the cold open and the quiesce of a real node show), starts the load
//! ([`crate::during::load`]) and then switches the node:
//!
//! - `fuse-handover`: [`Params::handovers`] hand-overs, `a` to `b` to `a` and on, as the farm's
//!   updates did;
//! - `fuse-stalled`: the same while the upstream holds every fill of one more tree (`fs.fetch_timeout`
//!   of the node set to [`Params::cold_fetch_timeout`], longer than the bound), whose reads park in
//!   the old instance through the switch: they keep the node's parked-read bound
//!   ([`parked_read_bound`]) through every hand-over, and are answered with their bytes within the
//!   bound of the upstream serving again after the switches; everything else within the bound;
//! - `fuse-lost-reply`: one hand-over in which the old instance is killed (SIGKILL) right after
//!   its `ack`, while a read of the stalled tree is parked in it, and started again as its service
//!   manager does; then the upstream serves: the parked read is answered within the bound of the
//!   bytes coming, and nothing is left waiting;
//! - `fuse-ways`: each way of [`Switch::ALL`] once (a hand-over, a restart, a crash, a force, a
//!   force of the live one), the load running through each.
//!
//! The judgment of the calls is [`crate::during::judge`]'s. [`BOUND`] is the contract's and not a
//! flag: raising it is an edit of the contract.

use std::path::PathBuf;
use std::time::Duration;

use objstore_s3::s3::fake::Serving;
use tierstore_trees_api::provider::v1::Source;

use super::{Outcome, Params, Step, held, obtain, source_of, switch};
use crate::during::calls::Marker;
use crate::during::judge::{Rules, Window, judge, parked_read_bound};
use crate::during::{BOUND, Loads, Plan};
use crate::rig::{Rig, Switch};
use crate::tree::Tree;

/// How soon after `bye` (after the end of a restart or a crash) the kernel's count of the
/// connection's waiting requests is 0, with the load held.
pub(crate) const WAITING_WITHIN: Duration = Duration::from_secs(5);

/// Which of the four cases (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scenario {
    HandOver,
    Stalled,
    LostReply,
    Ways,
}

impl Scenario {
    /// Whether the case stalls the fills of a tree of its own.
    pub(crate) fn stalls(self) -> bool {
        matches!(self, Scenario::Stalled | Scenario::LostReply)
    }

    /// The name of its directory in the put interface.
    fn name(self) -> &'static str {
        match self {
            Scenario::HandOver => "handover",
            Scenario::Stalled => "stalled",
            Scenario::LostReply => "lost-reply",
            Scenario::Ways => "ways",
        }
    }
}

/// A source the case holds mounted through the load: its directory and its tree.
struct Holding {
    source: Source,
    at: PathBuf,
    tree: Tree,
}

/// What the case put in the node before the load.
struct Set {
    held: Vec<Holding>,
    cold: Option<Holding>,
}

pub(super) async fn run<R: Rig + Loads>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    scenario: Scenario,
) -> Result<(), String> {
    let set = setup(rig, p, scenario).await?;
    out.note(format!(
        "{} trees of {} files held, {} trees of one file read before the load, {} lanes",
        set.held.len(),
        p.load_files,
        p.handover_trees,
        p.load_lanes
    ));
    let mountpoint = rig.mountpoint();
    let plan = Plan {
        lanes: p.load_lanes,
        root: mountpoint.clone(),
        held: (set.held.iter())
            .map(|h| (h.at.clone(), h.tree.clone()))
            .collect(),
        cold: set.cold.as_ref().map(|h| (h.at.clone(), h.tree.clone())),
        put: Some(mountpoint.join(format!("put/cas/b/blackbox/{}", scenario.name()))),
        placer: set.held.first().map(|h| h.tree.clone()),
        handles: p.handles,
    };
    // The stall is armed before the load starts: the load's first read of the cold tree would
    // otherwise fill its pack, one cell, and leave no read for the stall to hold.
    let armed = match &set.cold {
        Some(cold) => Some(stall(rig, &cold.tree).await?),
        None => None,
    };
    rig.load_start(&plan)?;
    let stalled = match armed {
        Some(before) => held_read(rig, p, before).await,
        None => Ok(()),
    };
    let mut windows = Vec::new();
    let mut served_at = None;
    let switched = match stalled {
        Ok(()) => {
            rig.pause(p.between).await;
            switches(rig, p, out, scenario, (&mut windows, &mut served_at)).await
        }
        Err(why) => Err(why),
    };
    let served = if scenario.stalls() && served_at.is_none() {
        serve(rig, &mut served_at).await
    } else {
        Ok(())
    };
    // In `fuse-stalled` the stalled reads stay parked through the hand-overs, until the upstream
    // serves: the count of waiting requests is 0 within [`WAITING_WITHIN`] of then.
    if let (Scenario::Stalled, Some(at)) = (scenario, served_at) {
        drained(rig, p, out, "the upstream's serving", at, WAITING_WITHIN).await;
    }
    // The load is stopped whatever failed, before the case ends: its lanes call on the mount.
    let calls = rig.load_stop();
    for why in [switched, served].into_iter().filter_map(Result::err) {
        out.fail(why);
    }
    let marks = rig.marks();
    let windows: Vec<Window> = windows.into_iter().map(|w| w.marked(&marks)).collect();
    let rules = Rules {
        bound: BOUND,
        served: served_at,
        parked_bound: parked_read_bound(p.cold_fetch_timeout),
    };
    let verdict = judge(&calls, &windows, &rules);
    out.failures.extend(verdict.failures);
    out.notes.extend(verdict.notes);
    switch::one_runs(rig, p, out, "the end").await;
    release(rig, set, out).await;
    Ok(())
}

/// The trees of the case put into the upstream and into the node (module docs): the held ones
/// mounted and read, the many ones read and released, and the stalled one, when the case has it,
/// mounted and not read.
async fn setup<R: Rig>(rig: &mut R, p: &Params, scenario: Scenario) -> Result<Set, String> {
    let mut held = Vec::new();
    for i in 0..p.load_trees {
        let tree = made(&format!("fuse-load-{i}"), p.load_files, p.load_file_bytes)?;
        rig.put(&tree).await?;
        let source = source_of("fuse-held", i);
        let until = rig.now() + p.tree_wait;
        let at = obtain(rig, &source, &tree, until, p.look)
            .await
            .map_err(|step| format!("the held tree {i}: {step}"))?;
        held.push(Holding { source, at, tree });
    }
    for n in 0..p.handover_trees {
        let tree = made(&format!("fuse-many-{n}"), 1, p.cycle_file_bytes)?;
        rig.put(&tree).await?;
        let source = source_of("fuse-many", n);
        let until = rig.now() + p.tree_wait;
        obtain(rig, &source, &tree, until, p.look)
            .await
            .map_err(|step| format!("the tree {n} of one file: {step}"))?;
        if let Err(refusal) = rig.release(&source).await {
            return Err(format!("the tree {n} of one file: Release: {refusal}"));
        }
    }
    let cold = if scenario.stalls() {
        let tree = made("fuse-cold", p.cold_files, p.load_file_bytes)?;
        rig.put(&tree).await?;
        let source = source_of("fuse-cold", 0);
        let until = rig.now() + p.tree_wait;
        let at = placed(rig, &source, &tree, until, p.look)
            .await
            .map_err(|step| format!("the stalled tree: {step}"))?;
        Some(Holding { source, at, tree })
    } else {
        None
    };
    Ok(Set { held, cold })
}

/// The tree `name` of `files` files of `bytes` bytes each, or why it cannot be made.
fn made(name: &str, files: usize, bytes: usize) -> Result<Tree, String> {
    Tree::new(name, files, bytes).map_err(|e| format!("the tree {name}: {e}"))
}

/// Prepare and Mount of `source` until its directory is answered, as the agent asks, by the
/// rig's time `until`, with no read of its files (which would fill the cache with them).
async fn placed<R: Rig>(
    rig: &mut R,
    source: &Source,
    tree: &Tree,
    until: Duration,
    look: Duration,
) -> Result<PathBuf, Step> {
    loop {
        let failed = match held(rig, source, tree).await {
            Ok(at) => return Ok(at),
            Err(failed) => failed,
        };
        let waits = failed.refusal().is_some_and(|r| !r.fails_the_start());
        if !waits || rig.now() >= until {
            return Err(failed);
        }
        rig.pause(look).await;
    }
}

/// Has the upstream hold every read of the pack of `tree`: the reads it held before.
async fn stall<R: Rig>(rig: &mut R, tree: &Tree) -> Result<u64, String> {
    let before = rig.stalled().await?;
    let prefix = tree.objects()[0].0.clone();
    rig.serve_as(Serving::Stalled { prefix }).await?;
    Ok(before)
}

/// Waits until the upstream holds a read past the `before` it held at the stall's start: a read
/// of the load parked in the node.
async fn held_read<R: Rig>(rig: &mut R, p: &Params, before: u64) -> Result<(), String> {
    let until = rig.now() + p.tree_wait;
    while rig.stalled().await? <= before {
        if rig.now() >= until {
            return Err(format!(
                "the stall of the tree's pack held no read of the node within {:?}",
                p.tree_wait
            ));
        }
        rig.pause(p.probe).await;
    }
    Ok(())
}

/// The switches of `scenario`, each window pushed to `windows` as it ends; the load runs
/// [`Params::between`] after each. A switch that fails is a failure of the case, and the
/// switches end there.
async fn switches<R: Rig + Loads>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    scenario: Scenario,
    (windows, served_at): (&mut Vec<Window>, &mut Option<Duration>),
) -> Result<(), String> {
    let ways: Vec<(String, Switch)> = match scenario {
        Scenario::HandOver | Scenario::Stalled => (1..=p.handovers)
            .map(|n| (format!("hand-over {n}"), Switch::HandOver))
            .collect(),
        Scenario::LostReply => vec![(
            "the hand-over whose old instance is killed".to_owned(),
            Switch::HandOver,
        )],
        Scenario::Ways => Switch::ALL
            .into_iter()
            .map(|how| (how.name().to_owned(), how))
            .collect(),
    };
    let within = waiting_within(scenario);
    for (label, how) in ways {
        let window = match (scenario, how) {
            (Scenario::LostReply, _) => lost_reply(rig, p, out, (&label, served_at)).await?,
            (_, Switch::HandOver) => hand_over(rig, p, out, &label, within).await,
            _ => other(rig, p, out, &label, how, within.unwrap_or(WAITING_WITHIN)).await,
        };
        match window {
            Ok(window) => windows.push(window),
            Err(why) => {
                out.fail(format!("{label}: the switch failed: {why}"));
                return Ok(());
            }
        }
        rig.pause(p.between).await;
    }
    Ok(())
}

/// The first mark `marker` at or after `since`, if the logs have it yet.
fn first_mark<R: Loads>(rig: &mut R, marker: Marker, since: Duration) -> Option<Duration> {
    rig.marks()
        .iter()
        .find(|mark| mark.marker == marker && mark.at >= since)
        .map(|mark| mark.at)
}

/// A hand-over under the load: begun, looked at every [`Params::probe`] until it ends, the
/// waiting requests counted once its `bye` is seen (or at its end, when it is not), with `within`
/// (none: not counted, [`waiting_within`]): its window.
async fn hand_over<R: Rig + Loads>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    label: &str,
    within: Option<Duration>,
) -> Result<Window, String> {
    let begin = rig.now();
    let said = rig.begin_hand_over().await?;
    let mut counted = false;
    let ended = loop {
        if let Some(ended) = rig.hand_over_ended().await {
            break ended;
        }
        if !counted && let Some(bye) = first_mark(rig, Marker::Bye, begin) {
            counted = true;
            if let Some(within) = within {
                drained(rig, p, out, label, bye, within).await;
            }
        }
        rig.pause(p.probe).await;
    };
    let ended = ended?;
    let end = rig.now();
    if let (false, Some(within)) = (counted, within) {
        drained(rig, p, out, label, end, within).await;
    }
    out.note(format!("{label}: {said}; {ended}"));
    Ok(Window::new(label.to_owned(), Switch::HandOver, begin, end))
}

/// The hand-over of `fuse-lost-reply` (module docs): its window, or why it could not be made.
/// The rig failing is the case's failure.
async fn lost_reply<R: Rig + Loads>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    (label, served_at): (&str, &mut Option<Duration>),
) -> Result<Result<Window, String>, String> {
    let begin = rig.now();
    if let Err(why) = rig.begin_hand_over().await {
        return Ok(Err(why));
    }
    let until = begin + p.tree_wait;
    while first_mark(rig, Marker::Ack, begin).is_none() {
        if let Some(ended) = rig.hand_over_ended().await {
            return Ok(Err(format!(
                "the hand-over ended before the new instance's ack was seen in its log: {}",
                ended.unwrap_or_else(|why| why)
            )));
        }
        if rig.now() >= until {
            return Ok(Err(format!(
                "no ack in the new instance's log within {:?}",
                p.tree_wait
            )));
        }
        rig.pause(p.probe).await;
    }
    let killed = rig.kill_in_hand_over().await;
    serve(rig, served_at).await?;
    let said = match killed {
        Ok(said) => said,
        Err(why) => return Ok(Err(why)),
    };
    let end = rig.now();
    // The upstream serves from before `end`: the read parked at the kill is answered, and none
    // waits [`WAITING_WITHIN`] after the restart.
    drained(rig, p, out, label, end, WAITING_WITHIN).await;
    out.note(format!("{label}: {said}"));
    let mut window = Window::new(label.to_owned(), Switch::HandOver, begin, end);
    window.killed = true;
    Ok(Ok(window))
}

/// A switch other than a hand-over (a restart, a crash, a force, a force of the live one) under
/// the load; after one that keeps the mount, the waiting requests counted: its window.
async fn other<R: Rig + Loads>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    label: &str,
    how: Switch,
    within: Duration,
) -> Result<Window, String> {
    let begin = rig.now();
    let said = rig.switch(how).await?;
    let end = rig.now();
    if how.keeps_the_mount() {
        drained(rig, p, out, label, end, within).await;
    }
    out.note(format!("{label}: {said}"));
    Ok(Window::new(label.to_owned(), how, begin, end))
}

/// How soon the count of waiting requests must be 0 after a switch of `scenario`:
/// [`WAITING_WITHIN`]; in `fuse-stalled` not after each hand-over, since its stalled reads stay
/// parked through them (none), but after the upstream serves again ([`run`]).
fn waiting_within(scenario: Scenario) -> Option<Duration> {
    (scenario != Scenario::Stalled).then_some(WAITING_WITHIN)
}

/// Has the upstream serve every request again, and keeps when in `served_at`, on the rig's clock,
/// taken once it does: the stalled reads' bytes can come from then.
async fn serve<R: Rig>(rig: &mut R, served_at: &mut Option<Duration>) -> Result<(), String> {
    rig.serve_as(Serving::All).await?;
    *served_at = Some(rig.now());
    Ok(())
}

/// With the load held, waits until the kernel's count of the connection's waiting requests is 0,
/// at most until `within` after `from` ([`WAITING_WITHIN`] where a case counts them); then lets the
/// load go on. A count that stays above 0, or cannot be read, fails the case.
async fn drained<R: Rig + Loads>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    label: &str,
    from: Duration,
    within: Duration,
) {
    rig.load_pause(true);
    let counted = loop {
        let waited = rig.now().saturating_sub(from);
        match rig.waiting() {
            Ok(0) => break Ok(waited),
            Ok(left) if waited >= within => {
                break Err(format!(
                    "{left} request(s) of the mount's connection still waited for an answer {within:?} after it"
                ));
            }
            Ok(_) => {}
            Err(why) => break Err(format!("the count of the waiting requests: {why}")),
        }
        rig.pause(p.probe).await;
    };
    rig.load_pause(false);
    match counted {
        Ok(waited) => out.note(format!(
            "{label}: no request of the mount waited {waited:?} after it"
        )),
        Err(why) => out.fail(format!("{label}: {why}")),
    }
}

/// The Releases of the case's sources; a refusal is noted.
async fn release<R: Rig>(rig: &mut R, set: Set, out: &mut Outcome) {
    for holding in set.held.into_iter().chain(set.cold) {
        if let Err(refusal) = rig.release(&holding.source).await {
            out.note(format!("the Release of {}: {refusal}", holding.source.run));
        }
    }
}
