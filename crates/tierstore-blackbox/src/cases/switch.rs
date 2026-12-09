//! A job reading through the mount while tierstore is switched from one process to another, by
//! each way a host switches it (`Switch`): the update hook's hand-over, `systemctl restart`, a
//! crash and its restart, and hostkeeper's force with both instances started or only the live one.
//!
//! The node runs as the two units `tierstore@a` and `tierstore@b`, each with the descriptor store
//! systemd gives it, which keeps the FUSE device across a restart and drops it at a stop. A
//! source is mounted before each switch and kept. After it a job asks as the agent does (Prepare,
//! Mount, a read of the tree through the mount, and after "unavailable" the same again until the
//! agent's budget for a tree is spent), reading `/readyz` at each attempt. A node may be slow to
//! serve again, or not serve: a read that fails while `/readyz` is not 200 is a node that says it
//! is not ready, and the job asks again. A read that fails while `/readyz` is 200 is a dead mount
//! behind a ready node, which fails the way, as does no tree within the budget. After a switch that
//! keeps the unit's store (hand-over, restart, crash) the source mounted before it must still read;
//! after a force it is cut, and is noted. At the end of each way exactly one instance runs.
//!
//! The hand-over is the contract of a live update: a client sees nothing of it. Before it a job
//! reads [`Params::handover_trees`] trees of one file each, so that the live instance has as many
//! entries of its cache open and lets go of them at the hand-over, which is what made it hold the
//! cache's lock for minutes on the farm. While the hand-over runs, every [`Params::probe`] the
//! case reads `/readyz`, looks whether the provider's socket takes a connection, reads the
//! source mounted before it, and asks for a source of its own (Prepare, Mount, a read). While
//! `/readyz` says 200, a socket that takes no connection, or a read that fails, fails the way at
//! once; an answer "unavailable" is the agent's to ask again, and a refusal that fails a job's
//! start fails the way too.
//!
//! The bound a client sees: a lookup or read beneath the mount waits through the hand-over, and
//! no longer than it lasts plus the node's `fs.fetch_timeout` for its own answer. The hand-over
//! lasts until the new instance takes the write role: the old instance's cache writes in flight
//! end and its saved index is written (it says `written`), or it exits; then the new instance
//! empties its stage and reads again the directories of objects that changed. No entry is folded
//! in it, however many the old instance holds.

use std::path::{Path, PathBuf};

use tierstore_trees_api::provider::v1::Source;

use super::{Outcome, Params, Step, cycle, held, obtain, source_of};
use crate::rig::{Rig, Switch};
use crate::tree::Tree;

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let tree = Tree::new("switch", p.cycle_files, p.cycle_file_bytes).map_err(|e| e.to_string())?;
    rig.put(&tree).await?;
    for (n, how) in Switch::ALL.into_iter().enumerate() {
        way(rig, p, out, &tree, how, n).await?;
    }
    Ok(())
}

/// What one attempt of the job came to.
enum Attempt {
    /// The tree was read through the mount.
    Got,
    /// No tree yet, and why: the job asks again.
    Waiting(String),
    /// A read through the mount failed while `/readyz` said 200: the error.
    Dead(String),
    /// A step that fails the job.
    Failed(Step),
}

/// One attempt of the job for `source`: Prepare, Mount and a read of the tree, `ready` being what
/// `/readyz` answered just before it.
async fn attempt<R: Rig>(rig: &mut R, source: &Source, tree: &Tree, ready: Option<u16>) -> Attempt {
    match held(rig, source, tree).await {
        Ok(at) => match rig.read(&at, tree).await {
            Ok(()) => Attempt::Got,
            Err(fault) if ready == Some(200) => Attempt::Dead(fault.to_string()),
            Err(fault) => Attempt::Waiting(format!("the read: {fault}")),
        },
        Err(step) => {
            let waits = step
                .refusal()
                .is_some_and(|refusal| !refusal.fails_the_start());
            if waits {
                Attempt::Waiting(step.to_string())
            } else {
                Attempt::Failed(step)
            }
        }
    }
}

/// The job after the switch `how`: attempts until the tree is read, a read fails behind a 200, a
/// step fails the job, or the agent's budget is spent: nothing, or why the way failed.
async fn job<R: Rig>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    source: &Source,
    tree: &Tree,
    how: Switch,
) -> Result<(), String> {
    let until = rig.now() + p.tree_wait;
    let (mut last, mut waited) = (String::new(), 0usize);
    let got = loop {
        let ready = rig.ready().await;
        let status = ready.as_ref().ok().map(|(status, _)| *status);
        let said = match &ready {
            Ok((status, _)) => format!("/readyz {status}"),
            Err(why) => format!("no answer of /readyz: {why}"),
        };
        match attempt(rig, source, tree, status).await {
            Attempt::Got => {
                let late = rig.now().saturating_sub(until);
                break if late.is_zero() {
                    Ok(())
                } else {
                    Err(format!(
                        "the tree came {late:?} past the agent's budget of {:?}",
                        p.tree_wait
                    ))
                };
            }
            Attempt::Dead(fault) => {
                break Err(format!(
                    "a read through the mount failed ({fault}) while /readyz said 200: a dead mount behind a ready node"
                ));
            }
            Attempt::Failed(step) => break Err(step.to_string()),
            Attempt::Waiting(why) => {
                waited += 1;
                last = why;
            }
        }
        if rig.now() >= until {
            break Err(format!(
                "no tree within {:?} after the switch; the last /readyz: {said}; the last answer: {last}",
                p.tree_wait
            ));
        }
        rig.pause(p.look).await;
    };
    if waited > 0 && got.is_ok() {
        out.note(format!(
            "{}: the job waited through {waited} attempt(s) while the node said it was not ready (last: {last})",
            how.name()
        ));
    }
    got.map_err(|why| format!("{}: {why}", how.name()))
}

/// Waits, at most the agent's budget, until exactly one instance runs: fails `name` (a way, or
/// the end of a case) otherwise, naming the instances that run.
pub(super) async fn one_runs<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome, name: &str) {
    let until = rig.now() + p.tree_wait;
    loop {
        let running = rig.running();
        if running.len() == 1 {
            return;
        }
        if rig.now() >= until {
            let names: Vec<String> = running.iter().map(char::to_string).collect();
            let list = if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(" and ")
            };
            out.fail(format!(
                "{name}: {} instances run at the end, not one ({list})",
                running.len()
            ));
            return;
        }
        rig.pause(p.look).await;
    }
}

/// The trees a job reads before the hand-over ([`Params::handover_trees`]): each put into the
/// upstream, prepared, mounted, read and released, so that the live instance holds an entry of its
/// cache for each. A job that fails is a failure of the way, and the warm-up ends there.
async fn warm<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    for n in 0..p.handover_trees {
        let name = format!("switch-warm-{n}");
        let tree = Tree::new(&name, 1, p.cycle_file_bytes).map_err(|e| e.to_string())?;
        rig.put(&tree).await?;
        if let Err(step) = cycle(rig, &source_of("switch-warm", n), &tree).await {
            out.fail(format!("hand-over: the job of tree {n} before it: {step}"));
            return Ok(());
        }
    }
    out.note(format!(
        "hand-over: {} trees read before it, each a pack the live instance holds",
        p.handover_trees
    ));
    Ok(())
}

/// What the looks during the hand-over counted.
#[derive(Default)]
struct Looks {
    looks: usize,
    mounted: usize,
    waited: usize,
}

/// One look during the hand-over (module docs): none, or why the way fails at once.
async fn look<R: Rig>(
    rig: &mut R,
    tree: &Tree,
    kept: Option<&Path>,
    asked: &Source,
    seen: &mut Looks,
) -> Option<String> {
    seen.looks += 1;
    let ready = rig.ready().await.is_ok_and(|(status, _)| status == 200);
    if ready && !rig.socket_listens() {
        return Some(
            "the provider's socket took no connection during the hand-over while /readyz said 200"
                .to_owned(),
        );
    }
    if let Some(at) = kept
        && let Err(fault) = rig.read(at, tree).await
        && ready
    {
        return Some(format!(
            "a read of the source mounted before it failed during the hand-over ({fault}) while /readyz said 200"
        ));
    }
    match held(rig, asked, tree).await {
        Ok(at) => match rig.read(&at, tree).await {
            Ok(()) => seen.mounted += 1,
            Err(fault) if ready => {
                return Some(format!(
                    "a read of a source mounted during the hand-over failed ({fault}) while /readyz said 200"
                ));
            }
            Err(_) => seen.waited += 1,
        },
        Err(step) if step.refusal().is_some_and(|r| !r.fails_the_start()) => seen.waited += 1,
        Err(step) => return Some(format!("during the hand-over: {step}")),
    }
    None
}

/// The hand-over, begun, until it ends: a look every [`Params::probe`] until the first that fails
/// the way (said at once), then only the wait for its end. What came of it, or why it failed.
async fn during<R: Rig>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    tree: &Tree,
    kept: Option<&Path>,
    asked: &Source,
) -> Result<String, String> {
    let mut seen = Looks::default();
    let mut failed = false;
    loop {
        if let Some(ended) = rig.hand_over_ended().await {
            out.note(format!(
                "hand-over: {} look(s) during it: {} Mount(s) answered and read, {} answered unavailable",
                seen.looks, seen.mounted, seen.waited
            ));
            return ended;
        }
        if !failed && let Some(why) = look(rig, tree, kept, asked, &mut seen).await {
            out.fail(format!("hand-over: {why}"));
            failed = true;
        }
        rig.pause(p.probe).await;
    }
}

/// The way `how`, the `n`th: a source mounted and read, the switch, the job, the held source
/// read again, the Releases, and the check of the instances that run.
async fn way<R: Rig>(
    rig: &mut R,
    p: &Params,
    out: &mut Outcome,
    tree: &Tree,
    how: Switch,
    n: usize,
) -> Result<(), String> {
    let name = how.name();
    if how == Switch::HandOver {
        warm(rig, p, out).await?;
    }
    let kept = source_of("switch", 2 * n);
    let until = rig.now() + p.tree_wait;
    let before: Option<PathBuf> = match obtain(rig, &kept, tree, until, p.look).await {
        Ok(at) => Some(at),
        Err(step) => {
            out.note(format!("{name}: no source held before the switch: {step}"));
            None
        }
    };
    let asked = source_of("switch-during", n);
    let switched = if how == Switch::HandOver {
        match rig.begin_hand_over().await {
            Ok(said) => {
                out.note(format!("{name}: {said}"));
                during(rig, p, out, tree, before.as_deref(), &asked).await
            }
            Err(why) => Err(why),
        }
    } else {
        rig.switch(how).await
    };
    match switched {
        Ok(said) => out.note(format!("{name}: {said}")),
        Err(why) => {
            out.fail(format!("{name}: the switch failed: {why}"));
            return Ok(());
        }
    }
    let new = source_of("switch", 2 * n + 1);
    match job(rig, p, out, &new, tree, how).await {
        Ok(()) => out.note(format!(
            "{name}: a tree was read through the mount after the switch"
        )),
        Err(why) => out.fail(why),
    }
    if let Some(at) = before {
        match (rig.read(&at, tree).await, how.keeps_the_mount()) {
            (Ok(()), _) => out.note(format!("{name}: the source mounted before the switch still reads")),
            (Err(fault), true) => out.fail(format!(
                "{name}: the source mounted before the switch no longer reads ({fault}): the switch lost the mount a job holds"
            )),
            (Err(fault), false) => out.note(format!(
                "{name}: the source mounted before the switch was cut ({fault})"
            )),
        }
    }
    if let Err(refusal) = rig.release(&new).await {
        out.fail(format!("{name}: the Release of {}: {refusal}", new.run));
    }
    if let Err(refusal) = rig.release(&kept).await {
        out.note(format!("{name}: the Release of {}: {refusal}", kept.run));
    }
    if how == Switch::HandOver
        && let Err(refusal) = rig.release(&asked).await
    {
        out.note(format!("{name}: the Release of {}: {refusal}", asked.run));
    }
    one_runs(rig, p, out, name).await;
    Ok(())
}
