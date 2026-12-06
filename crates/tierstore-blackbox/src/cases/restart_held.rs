//! Mounts held across a restart of the node. The node runs as the unit of a switch, whose
//! descriptor store keeps its mount (`crate::rig::Switch`). The case asks for `held_sources`
//! sources of one tree and holds a file of each open, as a job's process does; then the node is
//! restarted (`systemctl restart`), and then crashed and started again. After each, every held
//! file must read as its tree through the descriptor the job holds, and a Prepare and a Mount of
//! each source again (what the agent does when its provider comes back, with no restart of the
//! agent) must get its tree, read as the tree, within the agent's budget for a tree. At
//! the end the files are closed, the sources released, and the node keeps no placement.

use tierstore_trees_api::provider::v1::Source;

use super::{Outcome, Params, obtain, release_all, source_of};
use crate::rig::{Rig, Switch};
use crate::tree::Tree;

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let tree =
        Tree::new("restart-held", p.cycle_files, p.cycle_file_bytes).map_err(|e| e.to_string())?;
    rig.put(&tree).await?;
    let sources: Vec<Source> = (0..p.held_sources)
        .map(|n| source_of("restart-held", n))
        .collect();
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
    for how in [Switch::Restart, Switch::Crash] {
        let said = rig.switch(how).await?;
        out.note(format!("{}: {said}", how.name()));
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
    release_all(rig, &sources, p, out).await
}
