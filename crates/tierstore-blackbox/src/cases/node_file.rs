//! The released binary on the farm's own Linux build node file (`crate::farm`), over a stand-in
//! S3 cold store.
//!
//! First the update hook's check, as `tierstore update-hook verify` asks it of the provider: its
//! two trees (one with its L2 sidecar, one with its list alone), the sources 0 and 1 of the run
//! `js.tierstore-verify` of the agent `tierstore-verify`, each prepared, mounted, read through the
//! mount byte-exact and released. The node serves those trees itself, so the cold store must have
//! had no request for any of their keys (the two lists, the two sidecar keys and the pack): a node
//! that reads them from the cold store fails the update of every farm host whose cold store does
//! not hold them. Then three trees of jobs, written into the cold store: one with its
//! sidecar, one with its list alone, which the node must serve and not refuse, and a large
//! one; each asked for as the agent asks, read byte-exact, and released. At the end the node keeps
//! no placement.

use super::{Outcome, Params, obtain, release_all, source_of};
use crate::provider::source;
use crate::rig::Rig;
use crate::tree::{Tree, TreeError, UpdateCheck};

/// The agent and the run of the update check's sources (`tierstore update-hook verify`).
pub(super) const CHECK_AGENT: &str = "tierstore-verify";
pub(super) const CHECK_RUN: &str = "js.tierstore-verify";

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let made = |tree: Result<Tree, TreeError>| tree.map_err(|e| e.to_string());
    let jobs = [
        (
            "with its sidecar",
            made(Tree::new("node-file", p.cycle_files, p.cycle_file_bytes))?,
        ),
        (
            "with its list alone",
            made(Tree::new(
                "node-file-list",
                p.cycle_files,
                p.cycle_file_bytes,
            ))?
            .without_sidecar(),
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
    let checks = [
        (
            "with its sidecar",
            made(Tree::update_check(UpdateCheck::WithSidecar))?,
        ),
        (
            "without a sidecar",
            made(Tree::update_check(UpdateCheck::WithoutSidecar))?,
        ),
    ];
    let mut check_sources = Vec::new();
    let mut keys = Vec::new();
    for (index, (what, tree)) in (0u32..).zip(&checks) {
        let check = source(CHECK_AGENT, CHECK_RUN, index);
        let until = rig.now() + p.tree_wait;
        if let Err(step) = obtain(rig, &check, tree, until, p.look).await {
            out.fail(format!("the update check's tree {what}: {step}"));
        }
        if let Err(refusal) = rig.release(&check).await {
            out.fail(format!(
                "the Release of the update check's tree {what}: {refusal}"
            ));
        }
        check_sources.push(check);
        keys.extend([tree.key(), tree.sidecar_key(), tree.pack_key()]);
    }
    keys.sort_unstable();
    keys.dedup();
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
            "the update check's trees read as theirs, and the cold store had no request for their {} keys",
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
    release_all(rig, &sources, p, out).await
}
