//! The places of mounts held open, freed by their Releases. The case holds `max_placements`
//! sources, each prepared and mounted at its first ask and one file of its tree held open (as a
//! running job's process holds its input), then releases every one of them while their files are
//! still held, and then sends a burst of `burst` Prepares and Mounts of new sources: each must get
//! its tree, read as the tree, asked as the agent asks within its budget for a tree. A node whose
//! held trees keep their places after their Releases refuses the burst for too many placements.
//! Before the burst, the node's holds (`holders` of its control socket) must name none of the
//! released sources, though their files are still open: a hold ends with its source, and the
//! groups of a released tree are the evictor's again. The files are closed after the burst; at the
//! end the node keeps no placement.

use tierstore_trees_api::provider::v1::Source;

use super::{Outcome, Params, held, holds_as, obtain, release_all, source_of};
use crate::rig::Rig;
use crate::tree::Tree;

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let tree =
        Tree::new("release-burst", p.cycle_files, p.cycle_file_bytes).map_err(|e| e.to_string())?;
    rig.put(&tree).await?;
    let most = usize::try_from(p.max_placements).unwrap_or(usize::MAX);
    let holding: Vec<Source> = (0..most).map(|n| source_of("held", n)).collect();
    for (n, source) in holding.iter().enumerate() {
        let opened = match held(rig, source, &tree).await {
            Ok(at) => rig.hold(&at, &tree),
            Err(step) => Err(step.to_string()),
        };
        if let Err(why) = opened {
            out.fail(format!("held source {} of {most}: {why}", n + 1));
            rig.let_go();
            return release_all(rig, &holding[..=n], p, out).await;
        }
    }
    out.note(format!("{most} mounts held open by a file each"));
    for source in &holding {
        if let Err(refusal) = rig.release(source).await {
            out.fail(format!("the Release of held {}: {refusal}", source.run));
        }
    }
    let ended: Vec<&Source> = holding.iter().collect();
    if let Some(why) = holds_as(rig, &[], &ended, (p.settle, p.look)).await? {
        out.fail(format!(
            "after the Releases of {most} held mounts, their files still open: {why}"
        ));
    }
    let burst: Vec<Source> = (0..p.burst).map(|n| source_of("burst", n)).collect();
    let mut got = 0;
    let mut first = None;
    for source in &burst {
        let until = rig.now() + p.tree_wait;
        match obtain(rig, source, &tree, until, p.look).await {
            Ok(_) => got += 1,
            Err(step) => {
                first.get_or_insert_with(|| {
                    format!("the first that did not, {}: {step}", source.run)
                });
            }
        }
    }
    if let Some(first) = first {
        out.fail(first);
    }
    if got == p.burst {
        out.note(format!(
            "{got} of {} sources of the burst got their trees after the Releases of {most} held mounts",
            p.burst
        ));
    } else {
        out.fail(format!(
            "{got} of {} sources of the burst got their trees after the Releases of {most} held mounts",
            p.burst
        ));
    }
    rig.let_go();
    release_all(rig, &burst, p, out).await
}
