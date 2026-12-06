//! The released binary on the farm's own Linux build node file (`crate::farm`), over a stand-in
//! S3 cold store.
//!
//! First the update hook's check, as `tierstore update-hook verify` asks it of the provider: its
//! tree, with its L2 sidecar, the source 0 of the run `js.tierstore-verify` of the agent
//! `tierstore-verify`, prepared, mounted, read through the mount byte-exact and released. The node
//! serves that tree itself, so the cold store must have had no request for any of its keys (the
//! list, the sidecar key and the pack): a node that reads them from the cold store fails the update
//! of every farm host whose cold store does not hold them. Then three trees of jobs, written into
//! the cold store: one with its sidecar and a large one, each asked for as the agent asks, read
//! byte-exact, and released; and one with its list alone, which the node must refuse
//! (`FAILED_PRECONDITION`: a tree is read through its manifest only). At the end the node keeps no
//! placement.

use super::{Outcome, Params, obtain, release_all, source_of};
use crate::provider::{Refusal, source};
use crate::rig::Rig;
use crate::tree::{Tree, TreeError};

/// The agent and the run of the update check's sources (`tierstore update-hook verify`).
pub(super) const CHECK_AGENT: &str = "tierstore-verify";
pub(super) const CHECK_RUN: &str = "js.tierstore-verify";

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let made = |tree: Result<Tree, TreeError>| tree.map_err(|e| e.to_string());
    let alone = made(Tree::new(
        "node-file-list",
        p.cycle_files,
        p.cycle_file_bytes,
    ))?
    .without_sidecar();
    let jobs = [
        (
            "with its sidecar",
            made(Tree::new("node-file", p.cycle_files, p.cycle_file_bytes))?,
        ),
        (
            "large",
            made(Tree::new(
                "node-file-large",
                p.large_files,
                p.large_file_bytes,
            ))?,
        ),
    ];
    let tree = made(Tree::update_check())?;
    let check = source(CHECK_AGENT, CHECK_RUN, 0);
    let until = rig.now() + p.tree_wait;
    if let Err(step) = obtain(rig, &check, &tree, until, p.look).await {
        out.fail(format!("the update check's tree: {step}"));
    }
    if let Err(refusal) = rig.release(&check).await {
        out.fail(format!("the Release of the update check's tree: {refusal}"));
    }
    let keys = [tree.key(), tree.sidecar_key(), tree.pack_key()];
    let mut asked = 0;
    for key in &keys {
        let requests = rig.requests_of(key).await?;
        asked += requests;
        if requests > 0 {
            out.fail(format!(
                "the cold store had {requests} request(s) for {key}, a key of the update check that the node serves itself"
            ));
        }
    }
    if asked == 0 {
        out.note(format!(
            "the update check's tree read as its own, and the cold store had no request for its {} keys",
            keys.len()
        ));
    }
    let mut sources = Vec::new();
    for (n, (what, tree)) in jobs.iter().enumerate() {
        rig.put(tree).await?;
        let job = source_of("node-file", n);
        let until = rig.now() + p.tree_wait;
        match obtain(rig, &job, tree, until, p.look).await {
            Ok(_) => out.note(format!("the tree {what} read byte-exact")),
            Err(step) => out.fail(format!("the tree {what}: {step}")),
        }
        sources.push(job);
    }
    rig.put(&alone).await?;
    let job = source_of("node-file", jobs.len());
    let until = rig.now() + p.tree_wait;
    match obtain(rig, &job, &alone, until, p.look).await {
        Err(step) if step.refusal().is_some_and(Refusal::fails_the_start) => {
            out.note(format!("the tree with its list alone was refused: {step}"));
        }
        Ok(_) => out
            .fail("the tree with its list alone was served, though it has no manifest".to_owned()),
        Err(step) => out.fail(format!("the tree with its list alone: {step}")),
    }
    sources.push(job);
    release_all(rig, &sources, p, out).await
}
