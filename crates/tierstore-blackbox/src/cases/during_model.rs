//! The model's load on its mount ([`Loads`] for [`Model`]): the calls the lanes of a plan would
//! make, one per lane every [`TICK`] of the model's clock while the load runs and is not held,
//! each answered [`ANSWER`] after it was made as a healthy node answers it, but where a switch the
//! test turns on says otherwise. A hand-over the model made from `begin` to `end` has its new
//! instance's `ack` a quarter of the way and its old instance's `bye` three quarters of the way,
//! each in the logs once the model's clock has passed it.

use std::path::PathBuf;
use std::time::Duration;

use super::model::Model;
use crate::during::calls::{Answer, Call, Mark, Marker, Op};
use crate::during::judge::{EIO, ENOENT};
use crate::during::load::{Kind, kinds};
use crate::during::{Loads, Plan};
use crate::rig::Switch;

/// How often each lane makes a call, on the model's clock.
pub(crate) const TICK: Duration = Duration::from_millis(250);

/// How long a healthy node takes to answer a call.
pub(crate) const ANSWER: Duration = Duration::from_millis(10);

/// `ENOTCONN`, what a dead mount answers.
pub(crate) const ENOTCONN: i32 = 107;

/// The model's mount point.
pub(crate) const MOUNTPOINT: &str = "/m/fs";

/// The load of the model (module docs); every switch is off by default.
#[derive(Debug, Default)]
pub(crate) struct LoadModel {
    plan: Option<Plan>,
    started: Option<Duration>,
    /// When the load was held or let go (`true`: held).
    holds: Vec<(Duration, bool)>,
    kills: Vec<Duration>,
    /// A call made from `ack` to `bye` is answered this long after `bye` (nobody reads the mount
    /// in between, as on main).
    pub stuck: Option<Duration>,
    /// A call made from `ack` to `bye` fails with this `errno`.
    pub errno: Option<i32>,
    /// The read of the stalled tree in flight at the kill of a hand-over is never answered (no
    /// instance has the kernel send it again).
    pub lost: bool,
    /// The kernel's count of waiting requests.
    pub waiting: u64,
    /// The count cannot be read.
    pub gauge_fails: bool,
    /// The logs have no marks.
    pub unmarked: bool,
    /// A read of a handle opened before the switches reads other bytes.
    pub held_wrong: bool,
    /// After a force every call on the mount fails with ENOTCONN (a dead mount).
    pub dead_after_force: bool,
    /// A read of the stalled tree fails with EIO.
    pub cold_fails: bool,
    /// The load cannot start, saying this.
    pub start_fails: Option<String>,
    /// The kill of a hand-over fails, saying this.
    pub kill_fails: Option<String>,
}

impl LoadModel {
    /// Whether a read of a stalled tree is among the load's calls now.
    pub(crate) fn reads_cold(&self) -> bool {
        self.started.is_some() && self.plan.as_ref().is_some_and(|plan| plan.cold.is_some())
    }

    /// Whether the load was held at `at`.
    fn held_at(&self, at: Duration) -> bool {
        self.holds
            .iter()
            .rfind(|(when, _)| *when <= at)
            .is_some_and(|(_, held)| *held)
    }
}

/// A hand-over of the model's: its `ack`, its `bye` and its end, and the kill that cut it, if any.
struct Handing {
    ack: Duration,
    bye: Duration,
    end: Duration,
    killed: Option<Duration>,
}

/// The hand-overs `switched` has, with the kills of `kills` that fell in them.
fn handings(switched: &[(Switch, Duration, Duration)], kills: &[Duration]) -> Vec<Handing> {
    switched
        .iter()
        .filter(|(how, _, _)| *how == Switch::HandOver)
        .map(|(_, begin, end)| {
            let quarter = end.saturating_sub(*begin) / 4;
            Handing {
                ack: *begin + quarter,
                bye: *begin + 3 * quarter,
                end: *end,
                killed: kills.iter().copied().find(|k| (*begin..=*end).contains(k)),
            }
        })
        .collect()
}

/// The op of the `tick`th call of a lane of `kind`.
fn op_of(kind: Kind, tick: usize) -> Op {
    match kind {
        Kind::Root => Op::Root,
        Kind::Placed => Op::Placed,
        Kind::Lookup => Op::Lookup,
        Kind::Read => Op::Read,
        Kind::Listing => Op::Listing,
        Kind::Missing => Op::Missing,
        Kind::Put if tick.is_multiple_of(2) => Op::PutWrite,
        Kind::Put => Op::PutCommit,
        Kind::Held => Op::Held,
        Kind::Cold => Op::Cold,
    }
}

impl Model {
    /// The call of `op` made at `at` by lane `lane`, as the model answers it.
    fn call(&self, lane: usize, op: Op, at: Duration, handings: &[Handing]) -> Call {
        let load = &self.load;
        let mut done = (at + ANSWER, Answer::Done);
        if op == Op::Missing {
            done.1 = Answer::Errno(ENOENT);
        }
        if op == Op::Cold && load.cold_fails {
            done.1 = Answer::Errno(EIO);
        }
        if op == Op::Held && load.held_wrong {
            done.1 = Answer::Wrong("bytes that are not the tree's".to_owned());
        }
        let forced = self
            .switched
            .iter()
            .any(|(how, begin, _)| !how.keeps_the_mount() && at > *begin);
        if load.dead_after_force && forced {
            done.1 = Answer::Errno(ENOTCONN);
        }
        for handing in handings {
            let until = handing.killed.unwrap_or(handing.bye);
            if !(handing.ack..until).contains(&at) {
                continue;
            }
            if let Some(late) = load.stuck {
                done.0 = handing.bye + late;
            }
            if let Some(errno) = load.errno {
                done.1 = Answer::Errno(errno);
            }
        }
        let lost = handings
            .iter()
            .filter_map(|handing| handing.killed)
            .any(|kill| at <= kill && kill < at + TICK);
        Call {
            lane,
            op,
            what: format!("{}-{lane}", op.name()),
            start: at,
            done: (!(load.lost && op == Op::Cold && lost)).then_some(done),
        }
    }
}

impl Loads for Model {
    fn mountpoint(&self) -> PathBuf {
        PathBuf::from(MOUNTPOINT)
    }

    fn load_start(&mut self, plan: &Plan) -> Result<(), String> {
        self.calls.push("load start".to_owned());
        if let Some(why) = &self.load.start_fails {
            return Err(why.clone());
        }
        self.load.plan = Some(plan.clone());
        self.load.started = Some(self.now);
        Ok(())
    }

    fn load_pause(&mut self, paused: bool) {
        self.load.holds.push((self.now, paused));
    }

    fn load_stop(&mut self) -> Vec<Call> {
        self.calls.push("load stop".to_owned());
        let (Some(plan), Some(started)) = (self.load.plan.take(), self.load.started.take()) else {
            return Vec::new();
        };
        let kinds = kinds(&plan);
        let handings = handings(&self.switched, &self.load.kills);
        let mut calls = Vec::new();
        let mut at = started;
        let mut tick = 0;
        while at < self.now {
            if !self.load.held_at(at) {
                for lane in 0..plan.lanes {
                    let op = op_of(kinds[lane % kinds.len()], tick);
                    calls.push(self.call(lane, op, at, &handings));
                }
            }
            at += TICK;
            tick += 1;
        }
        calls
    }

    fn marks(&mut self) -> Vec<Mark> {
        if self.load.unmarked {
            return Vec::new();
        }
        let mut marks = Vec::new();
        for handing in handings(&self.switched, &self.load.kills) {
            let bye = (handing.killed.is_none()).then_some((handing.bye, 'a', Marker::Bye));
            let end = match handing.killed {
                Some(at) => (at, 'a', Marker::Killed),
                None => (handing.end, 'a', Marker::Exit),
            };
            let each = [Some((handing.ack, 'b', Marker::Ack)), bye, Some(end)];
            marks.extend(
                each.into_iter()
                    .flatten()
                    .filter(|(at, _, _)| *at <= self.now)
                    .map(|(at, unit, marker)| Mark { at, unit, marker }),
            );
        }
        marks.sort_by_key(|mark| mark.at);
        marks
    }

    fn waiting(&mut self) -> Result<u64, String> {
        if self.load.gauge_fails {
            return Err(
                "/sys/fs/fuse/connections/41/waiting: No such file or directory (os error 2)"
                    .to_owned(),
            );
        }
        Ok(self.load.waiting)
    }

    async fn kill_in_hand_over(&mut self) -> Result<String, String> {
        self.calls.push("kill".to_owned());
        if let Some(why) = &self.load.kill_fails {
            return Err(why.clone());
        }
        let other = self.end_hand_over().ok_or("no hand-over runs")?;
        self.load.kills.push(self.now);
        Ok(format!("the model killed the old instance; {other} runs"))
    }
}
