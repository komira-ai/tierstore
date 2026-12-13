//! T3: the upstream stalled for `stall` while `prepares` Prepares of new sources of one tree arrive
//! over `arrival`, evenly. The stall holds every read of a pack (the files' bytes); the tree's
//! manifest is served, so the node places each tree, and what the stall holds are the reads of the
//! packs of the trees it serves from its read path, which Prepare asks the planner's runs for
//! (`trees.prepare_prefetch`, in its default), as a burst of jobs does when the store hangs.
//!
//! The case judges only bounds the node owns and shows: every `sample`, from the first Prepare to
//! the stall's end, it reads each gauge of `crate::metrics::BOUNDED` (the sources held, the
//! blocking threads) and the limit the node shows beside it, and each gauge above its limit, or not
//! shown, fails the case. It reads no resident memory: what the allocator keeps is not the node's
//! bound. The stall must have held requests of the node (else the case proved nothing). Within
//! `drain` of the stall's end the gauge of the preparations under way must be 0, and once every
//! source is released the node must hold no source and keep no placement. A release that does not
//! show a gauge or its limit fails, since it cannot be held to it.

use std::collections::BTreeMap;
use std::time::Duration;

use objstore_s3::s3::fake::Serving;
use tierstore_trees_api::provider::v1::Source;

use super::{Outcome, Params, release_all, source_of};
use crate::metrics::SOURCES;
use crate::rig::Rig;
use crate::tree::{PACK_PREFIX, Tree};

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let tree =
        Tree::new("t3-stall", p.stall_files, p.stall_file_bytes).map_err(|e| e.to_string())?;
    rig.put(&tree).await?;
    rig.serve_as(Serving::Stalled {
        prefix: PACK_PREFIX.to_owned(),
    })
    .await?;
    let start = rig.now();
    let mut gauges = Samples::default();
    let mut next = start;
    let sources: Vec<Source> = (0..p.prepares).map(|n| source_of("t3", n)).collect();
    let mut refused = 0usize;
    for (n, source) in sources.iter().enumerate() {
        let due = start + p.arrival.mul_f64(n as f64 / p.prepares.max(1) as f64);
        gauges.until(rig, &mut next, due, p.sample).await?;
        if let Err(refusal) = rig.prepare(source, tree.key()).await {
            refused += 1;
            if refused == 1 {
                out.fail(format!("Prepare {} under the stall: {refusal}", n + 1));
            }
        }
    }
    if refused > 1 {
        out.fail(format!(
            "{refused} of {} Prepares refused under the stall",
            p.prepares
        ));
    }
    gauges
        .until(rig, &mut next, start + p.stall, p.sample)
        .await?;
    let held = rig.stalled().await?;
    if held == 0 {
        out.fail("the upstream held no request: the stall never reached the node's reads");
    } else {
        out.note(format!("the stall held {held} requests of the node"));
    }
    for over in gauges.over.values() {
        out.fail(format!("under the stall: {over}"));
    }
    out.note(format!(
        "{} samples of the gauges under the stall; the most sources held: {}",
        gauges.taken, gauges.most_sources
    ));
    rig.serve_as(Serving::All).await?;
    let ended = rig.now();
    loop {
        let idle = rig.gauges().await?.idle();
        let waited = rig.now().saturating_sub(ended);
        match idle {
            Ok(()) => {
                out.note(format!(
                    "the preparations were idle {waited:?} after the stall"
                ));
                break;
            }
            Err(busy) if waited >= p.drain => {
                out.fail(format!(
                    "the preparations were not idle {:?} after the stall: {busy}",
                    p.drain
                ));
                break;
            }
            Err(_) => rig.pause(p.look).await,
        }
    }
    release_all(rig, &sources, p, out).await?;
    let after = rig.gauges().await?;
    match after.bounded(SOURCES) {
        Some(0) => {}
        Some(left) => out.fail(format!("{SOURCES} {left} once every source was released")),
        None => out.fail(format!("{SOURCES} not shown")),
    }
    for over in after.over() {
        out.fail(format!("after the Releases: {over}"));
    }
    Ok(())
}

/// The gauges read under the stall: how often, the most sources the node held, and the first line
/// of each gauge that was over its limit or not shown, by the gauge's name.
#[derive(Debug, Default)]
struct Samples {
    taken: usize,
    most_sources: u64,
    over: BTreeMap<String, String>,
}

impl Samples {
    /// Reads the gauges at each `next` until the rig's time `until`, `every` apart.
    async fn until<R: Rig>(
        &mut self,
        rig: &mut R,
        next: &mut Duration,
        until: Duration,
        every: Duration,
    ) -> Result<(), String> {
        loop {
            let now = rig.now();
            if now >= *next {
                let gauges = rig.gauges().await?;
                self.taken += 1;
                let sources = gauges.bounded(SOURCES).unwrap_or_default();
                self.most_sources = self.most_sources.max(sources);
                for line in gauges.over() {
                    let name = line.split(' ').next().unwrap_or_default().to_owned();
                    self.over.entry(name).or_insert(line);
                }
                *next = now + every;
            } else if now >= until {
                return Ok(());
            } else {
                rig.pause((*next).min(until) - now).await;
            }
        }
    }
}
