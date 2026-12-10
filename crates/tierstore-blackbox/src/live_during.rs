//! [`Loads`] for [`Live`]: the load's lanes on the node's mount ([`Files`]), a placer beside them
//! that prepares and mounts fresh sources on the provider's socket for the lanes of placed paths
//! (each call recorded as the load's), the reading of the two units' logs for their marks, the
//! kernel's count of the mount's waiting requests, and the kill of the old instance in the middle
//! of a hand-over.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tierstore_trees_api::provider::v1::Source;

use super::{Live, SOCKET_LOOK};
use crate::clock::Stopwatch;
use crate::during::calls::{Answer, Call, Mark, Marker, Op};
use crate::during::load::{Files, Load, NEWEST, handles};
use crate::during::marks::Watch;
use crate::during::{BOUND, Loads, Plan, gauge};
use crate::provider::{Bounds, Provider, Refusal, source};
use crate::rig::Rig as _;
use crate::tree::Tree;

/// The agent the placer's sources are of.
const AGENT: &str = "blackbox-agent";

/// The placed sources the placer keeps at least; the oldest is released when it places one more
/// and no lookup of it can still be within its bound ([`releasable`]).
pub(super) const KEPT: usize = 32;

/// Whether the oldest of `kept`, the sources placed with when each was given to the lanes, oldest
/// first, may be released at `now`: more than [`KEPT`] are kept, and [`BOUND`] has passed since
/// it left the newest the lanes look up (`NEWEST`), when the source `NEWEST` places after it was
/// given. A lookup of it made before then is answered within the bound or fails by it anyway, so
/// a release does not answer one `ENOENT` that the node did not choose.
pub(super) fn releasable<T>(kept: &VecDeque<(T, Duration)>, now: Duration) -> bool {
    kept.len() > KEPT
        && kept
            .get(NEWEST)
            .is_some_and(|(_, placed)| now >= placed.saturating_add(BOUND))
}

/// The load of a live rig, while it runs, and the reading of its logs.
#[derive(Debug, Default)]
pub(super) struct State {
    load: Option<Arc<Load>>,
    watch: Option<Watch>,
    connection: Option<u32>,
}

impl State {
    /// Adds a mark of the rig's own of `unit`, now, while the logs are read.
    pub(super) fn mark(&self, unit: char, marker: Marker) {
        if let Some(watch) = &self.watch {
            watch.push(unit, marker);
        }
    }
}

/// The source `n` of the placer.
fn placed_source(n: usize) -> Source {
    source(AGENT, &format!("js.fuse-placed-{n}"), 0)
}

/// The call `op` of the placer about `source`, made at `start` and answered now with `answer`.
fn placer_call(
    lane: usize,
    op: Op,
    source: &Source,
    start: Duration,
    clock: Stopwatch,
    answer: Answer,
) -> Call {
    Call {
        lane,
        op,
        what: source.run.clone(),
        start,
        done: Some((clock.elapsed(), answer)),
    }
}

/// The answer of a call of the provider.
fn answer_of<T>(result: &Result<T, Refusal>) -> Answer {
    result
        .as_ref()
        .err()
        .map_or(Answer::Done, |refusal| Answer::Refused(refusal.clone()))
}

/// The placer (module docs), as lane `lane` of `load`: until the load stops, a Prepare and a Mount
/// of a fresh source of `tree` every [`crate::during::load::PACE`] while the load is not held,
/// each directory answered given to the lanes; the oldest source released past [`KEPT`] once no
/// lookup of it can be within its bound ([`releasable`]).
async fn placer(
    load: Arc<Load>,
    lane: usize,
    mut provider: Provider,
    tree: Tree,
    clock: Stopwatch,
) {
    let mut kept = VecDeque::new();
    let mut n = 0;
    while !load.stopped() {
        tokio::time::sleep(crate::during::load::PACE).await;
        if load.paused() {
            continue;
        }
        let source = placed_source(n);
        n += 1;
        let start = clock.elapsed();
        let prepared = provider.prepare(&source, tree.key()).await;
        load.record(placer_call(
            lane,
            Op::Prepare,
            &source,
            start,
            clock,
            answer_of(&prepared),
        ));
        if prepared.is_err() {
            continue;
        }
        let start = clock.elapsed();
        let mounted = provider.mount(&source).await;
        load.record(placer_call(
            lane,
            Op::Mount,
            &source,
            start,
            clock,
            answer_of(&mounted),
        ));
        if let Ok(at) = mounted {
            load.place(at);
            kept.push_back((source, clock.elapsed()));
        }
        while let Some((oldest, _)) = releasable(&kept, clock.elapsed())
            .then(|| kept.pop_front())
            .flatten()
        {
            let _ = provider.release(&oldest).await;
        }
    }
}

/// The log of standard error of the unit named `name` in `logs`.
fn log_of(logs: &Path, name: &str) -> PathBuf {
    logs.join(format!("{name}.err"))
}

impl Loads for Live {
    fn load_start(&mut self, plan: &Plan) -> Result<(), String> {
        if self.during.load.is_some() {
            return Err("the load runs already".to_owned());
        }
        let paths: Vec<PathBuf> = handles(plan).into_iter().map(|(path, _)| path).collect();
        let files = Files::open(&paths)?;
        let mountinfo = std::fs::read_to_string(gauge::MOUNTINFO).unwrap_or_default();
        self.during.connection = gauge::connection_of(&mountinfo, &self.paths.mountpoint);
        let load = Arc::new(Load::start(plan, Arc::new(files), self.clock));
        if let Some(tree) = &plan.placer {
            let provider = Provider::new(&self.paths.socket, Bounds::default());
            let task = placer(
                Arc::clone(&load),
                plan.lanes,
                provider,
                tree.clone(),
                self.clock,
            );
            drop(tokio::spawn(task));
        }
        let logs = (self.units.iter())
            .map(|unit| (unit.letter, log_of(&self.paths.logs, &unit.name)))
            .collect();
        self.during.watch = Some(Watch::start(logs, self.clock));
        self.during.load = Some(load);
        Ok(())
    }

    fn load_pause(&mut self, paused: bool) {
        if let Some(load) = &self.during.load {
            load.pause(paused);
        }
    }

    fn load_stop(&mut self) -> Vec<Call> {
        self.during
            .load
            .take()
            .map_or_else(Vec::new, |load| load.stop(BOUND))
    }

    fn marks(&mut self) -> Vec<Mark> {
        self.during
            .watch
            .as_ref()
            .map_or_else(Vec::new, Watch::marks)
    }

    fn waiting(&mut self) -> Result<u64, String> {
        let number = self.during.connection.ok_or_else(|| {
            format!(
                "{} names no FUSE mount at {} (as the load started)",
                gauge::MOUNTINFO,
                self.paths.mountpoint.display()
            )
        })?;
        gauge::waiting_in(Path::new(gauge::CONNECTIONS), number)
    }

    async fn kill_in_hand_over(&mut self) -> Result<String, String> {
        let (_, said) = self.handing.take().ok_or("no hand-over runs")?;
        let live = self.current;
        let name = self.units[live].name.clone();
        let process = (self.units[live].process.take()).ok_or("the live unit has no process")?;
        process.kill().map_err(|e| e.to_string())?;
        self.during.mark(self.units[live].letter, Marker::Killed);
        // Its service manager starts a unit whose process failed again (`Restart=on-failure`),
        // with the descriptor its store kept.
        let started = self.start_units(&[live])?;
        let again: Vec<String> = (self.adopt(started).into_iter())
            .map(|each| each.unwrap_or_else(|why| format!("{name} did not start again: {why}")))
            .collect();
        let until = self.clock.elapsed() + self.handover_wait;
        loop {
            let running = self.running();
            if running.len() == 1 {
                break;
            }
            if self.clock.elapsed() >= until {
                return Err(format!(
                    "{} instance(s) run {:?} after {name} was killed in the hand-over, not one",
                    running.len(),
                    self.handover_wait
                ));
            }
            tokio::time::sleep(SOCKET_LOOK).await;
        }
        self.settle();
        self.provider_up().await?;
        Ok(format!(
            "{said}; {name} killed after the ack; {}; {} serves",
            again.join("; "),
            self.units[self.current].name
        ))
    }
}
