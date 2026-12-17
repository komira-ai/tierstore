//! Mounts held across a restart of the node, and the holds of their trees. The node runs as the
//! unit of a switch, whose descriptor store keeps its mount (`crate::rig::Switch`). The case asks
//! for `held_sources` sources of one tree and holds a file of each open, as a job's process does,
//! and for one more source it releases at once: the node's holds (`holders` of its control socket)
//! must name every held source and, once its Release is answered, not the released one. Then the
//! node is restarted (`systemctl restart`), and then crashed (SIGKILL) and started again. After
//! each, before any read or Mount, its holds must name every held source again, rebuilt from its
//! placements, and still not the released one; then every held file must read as its tree through
//! the descriptor the job holds, and a Prepare and a Mount of each source again (what the agent
//! does when its provider comes back, with no restart of the agent) must get its tree, read as the
//! tree, within the agent's budget for a tree. At the end the files are closed and the agent
//! sweeps, keeping every run but the first: the node's holds must no longer name the first, and
//! still name the others. The others are released, and the node keeps no placement.

use tierstore_trees_api::provider::v1::Source;

use super::{AGENT, Outcome, Params, holds_as, obtain, release_all, source_of};
use crate::rig::{Rig, Switch};
use crate::tree::Tree;

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let tree =
        Tree::new("restart-held", p.cycle_files, p.cycle_file_bytes).map_err(|e| e.to_string())?;
    rig.put(&tree).await?;
    let sources: Vec<Source> = (0..p.held_sources)
        .map(|n| source_of("restart-held", n))
        .collect();
    let released = source_of("restart-held", p.held_sources);
    for source in &sources {
        let until = rig.now() + p.tree_wait;
        let at = obtain(rig, source, &tree, until, p.look).await;
        match at
            .map_err(|step| step.to_string())
            .and_then(|at| rig.hold(&at, &tree))
        {
            Ok(()) => {}
            Err(why) => {
                out.fail(format!("{} before the restart: {why}", source.run));
                rig.let_go();
                return release_all(rig, &sources, p, out).await;
            }
        }
    }
    let held: Vec<&Source> = sources.iter().collect();
    let wait = (p.settle, p.look);
    if let Err(step) = obtain(rig, &released, &tree, rig.now() + p.tree_wait, p.look).await {
        out.fail(format!("{} before the restart: {step}", released.run));
    }
    let all: Vec<&Source> = held.iter().copied().chain([&released]).collect();
    if let Some(why) = holds_as(rig, &all, &[], wait).await? {
        out.fail(format!("before the restart: {why}"));
    }
    if let Err(refusal) = rig.release(&released).await {
        out.fail(format!("the Release of {}: {refusal}", released.run));
    }
    if let Some(why) = holds_as(rig, &held, &[&released], wait).await? {
        out.fail(format!("after the Release of {}: {why}", released.run));
    }
    for how in [Switch::Restart, Switch::Crash] {
        let said = rig.switch(how).await?;
        out.note(format!("{}: {said}", how.name()));
        if let Some(why) = holds_as(rig, &held, &[&released], wait).await? {
            out.fail(format!(
                "after the {}, before any read or Mount: {why}",
                how.name()
            ));
        }
        for line in rig.read_held().await {
            out.fail(format!("after the {}: {line}", how.name()));
        }
        for source in &sources {
            let until = rig.now() + p.tree_wait;
            if let Err(step) = obtain(rig, source, &tree, until, p.look).await {
                out.fail(format!(
                    "{} asked again after the {}: {step}",
                    source.run,
                    how.name()
                ));
            }
        }
    }
    rig.let_go();
    let Some((first, rest)) = held.split_first() else {
        return release_all(rig, &sources, p, out).await;
    };
    let keep: Vec<String> = rest.iter().map(|source| source.run.clone()).collect();
    match rig.sweep(AGENT, &keep).await {
        Ok(1) => {}
        Ok(released) => out.fail(format!(
            "a Sweep that omits {} released {released} sources, not 1",
            first.run
        )),
        Err(refusal) => out.fail(format!("a Sweep that omits {}: {refusal}", first.run)),
    }
    if let Some(why) = holds_as(rig, rest, &[*first], wait).await? {
        out.fail(format!("after a Sweep that omits {}: {why}", first.run));
    }
    release_all(rig, &sources[1..], p, out).await
}
