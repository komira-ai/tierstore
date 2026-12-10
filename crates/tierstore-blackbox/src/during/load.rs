//! The load: lanes, each a thread of its own, that call on the mount for the whole run and record
//! each call ([`Call`]) on the rig's clock, as clients of a build node do while it is switched.
//!
//! A lane does one kind of call over and over ([`Kind`]; lane `i` takes the `i`th of the kinds the
//! plan has, from the first again after the last), through a [`Target`]: [`Files`], the mount's
//! files, in a run; a test's in the tests. It waits [`PACE`] after each call, so that a run of
//! minutes keeps every call's record without the load's memory growing past what a farm job has,
//! while each lane still has a call made every few milliseconds through every switch.
//!
//! The case can hold the lanes after their call ([`Load::pause`]), to read the kernel's count of
//! waiting requests with none of the load's own in it, and stops them at its end
//! ([`Load::stop`]): a lane whose call is still not answered after the grace is left to the
//! kernel, and its call is returned with no answer.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::Plan;
use super::calls::{Answer, Call, Op};
use crate::clock::Stopwatch;
use crate::tree::Tree;

/// How long a lane waits after each call, and how often a held or stopping load looks again.
pub const PACE: Duration = Duration::from_millis(10);

/// The placed paths a lane of [`Kind::Placed`] looks up, from the newest.
pub(crate) const NEWEST: usize = 4;

/// What a lane does (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Root,
    Placed,
    Lookup,
    Read,
    Listing,
    Missing,
    Put,
    Held,
    Cold,
}

/// The kinds of lane `plan` has, in the order the lanes take them.
#[must_use]
pub fn kinds(plan: &Plan) -> Vec<Kind> {
    let held = !plan.held.is_empty();
    [
        (Kind::Root, true),
        (Kind::Placed, plan.placer.is_some()),
        (Kind::Lookup, held),
        (Kind::Read, held),
        (Kind::Listing, held),
        (Kind::Missing, held),
        (Kind::Put, plan.put.is_some()),
        (Kind::Held, held && plan.handles > 0),
        (Kind::Cold, plan.cold.is_some()),
    ]
    .into_iter()
    .filter_map(|(kind, has)| has.then_some(kind))
    .collect()
}

/// One thing a [`Target`] does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// A stat of the path: a success when it is there.
    Stat(PathBuf),
    /// The file read whole: a success when its bytes are these.
    Read(PathBuf, Vec<u8>),
    /// The directory listed: a success when it has an entry.
    List(PathBuf),
    /// The file created (it must not be there), written with the bytes and closed.
    Write(PathBuf, Vec<u8>),
    /// The first path renamed to the second.
    Rename(PathBuf, PathBuf),
    /// The handle opened before the load, of that index, read at offset 0: a success when its
    /// bytes are these.
    Held(usize, Vec<u8>),
}

/// What makes the calls of the lanes.
pub trait Target: Send + Sync {
    /// Does `step`: how it was answered.
    fn run(&self, step: &Step) -> Answer;
}

/// The answer of an error of the system: its `errno`, or, for an error with none, a wrong answer
/// naming it.
fn failed(why: &std::io::Error) -> Answer {
    why.raw_os_error()
        .map_or_else(|| Answer::Wrong(why.to_string()), Answer::Errno)
}

/// The mount's files, and the handles opened before the load.
#[derive(Debug)]
pub struct Files {
    handles: Vec<std::fs::File>,
}

impl Files {
    /// Opens `paths` for the [`Step::Held`] reads.
    ///
    /// # Errors
    /// Text: a path that cannot be opened.
    pub fn open(paths: &[PathBuf]) -> Result<Self, String> {
        let handles = paths
            .iter()
            .map(|path| {
                std::fs::File::open(path)
                    .map_err(|why| format!("the handle of {}: {why}", path.display()))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { handles })
    }
}

/// The answer of `bytes` read where `want` is the tree's.
fn compared(bytes: &[u8], want: &[u8]) -> Answer {
    if bytes == want {
        Answer::Done
    } else {
        Answer::Wrong(format!(
            "{} bytes that are not the tree's {}",
            bytes.len(),
            want.len()
        ))
    }
}

impl Target for Files {
    fn run(&self, step: &Step) -> Answer {
        let done =
            |result: std::io::Result<()>| result.map_or_else(|why| failed(&why), |()| Answer::Done);
        match step {
            Step::Stat(path) => done(std::fs::symlink_metadata(path).map(drop)),
            Step::Read(path, want) => {
                std::fs::read(path).map_or_else(|why| failed(&why), |bytes| compared(&bytes, want))
            }
            Step::List(path) => std::fs::read_dir(path)
                .and_then(|mut entries| entries.next().transpose())
                .map_or_else(
                    |why| failed(&why),
                    |entry| {
                        entry.map_or_else(
                            || Answer::Wrong("an empty listing".to_owned()),
                            |_| Answer::Done,
                        )
                    },
                ),
            Step::Write(path, bytes) => done(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .and_then(|mut file| file.write_all(bytes)),
            ),
            Step::Rename(from, to) => done(std::fs::rename(from, to)),
            Step::Held(index, want) => {
                let Some(handle) = self.handles.get(*index) else {
                    return Answer::Wrong(format!("no handle {index}"));
                };
                let mut bytes = vec![0; want.len() + 1];
                match handle.read_at(&mut bytes, 0) {
                    Ok(read) => compared(&bytes[..read], want),
                    Err(why) => failed(&why),
                }
            }
        }
    }
}

/// The paths of the handles of `plan` ([`Plan::handles`]) and the bytes each must read: the
/// `i`th of them is a file of held tree `i` (counted from the first again after the last).
#[must_use]
pub fn handles(plan: &Plan) -> Vec<(PathBuf, Vec<u8>)> {
    if plan.held.is_empty() {
        return Vec::new();
    }
    (0..plan.handles)
        .map(|i| {
            let (dir, tree) = &plan.held[i % plan.held.len()];
            let n = i * 131;
            (dir.join(tree.nth_path(n)), tree.nth_bytes(n).to_vec())
        })
        .collect()
}

/// What the lanes call on, from a [`Plan`].
#[derive(Debug)]
struct Steps {
    root: PathBuf,
    held: Vec<(PathBuf, Tree)>,
    cold: Option<(PathBuf, Tree)>,
    put: Option<PathBuf>,
    handles: Vec<Vec<u8>>,
}

/// `path` as a report names it: below `root`, when it is.
fn shown(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

impl Steps {
    /// The `k`th call of lane `lane`, of `kind`: its op and step; none while it has nothing to
    /// call on (a lane of placed paths before the first is placed).
    fn step(&self, kind: Kind, lane: usize, k: usize, placed: &[PathBuf]) -> Option<(Op, Step)> {
        let tree = |k: usize| &self.held[(lane + k) % self.held.len()];
        let n = lane * 7919 + k * 31;
        Some(match kind {
            Kind::Root => (Op::Root, Step::Stat(self.root.clone())),
            Kind::Placed => {
                let newest = placed.len().min(NEWEST);
                let at = &placed[placed.len().checked_sub(1 + k % newest.max(1))?];
                (Op::Placed, Step::Stat(at.clone()))
            }
            Kind::Lookup => {
                let (dir, tree) = tree(k);
                (Op::Lookup, Step::Stat(dir.join(tree.nth_path(n))))
            }
            Kind::Read => {
                let (dir, tree) = tree(k);
                let path = dir.join(tree.nth_path(n));
                (Op::Read, Step::Read(path, tree.nth_bytes(n).to_vec()))
            }
            Kind::Listing => {
                let (dir, tree) = tree(k);
                let file = dir.join(tree.nth_path(n));
                let parent = file.parent().unwrap_or(dir).to_path_buf();
                (Op::Listing, Step::List(parent))
            }
            Kind::Missing => {
                let (dir, _) = tree(k);
                (
                    Op::Missing,
                    Step::Stat(dir.join(format!("no-such-{lane}-{k}"))),
                )
            }
            Kind::Put => {
                let dir = self.put.as_ref()?;
                let name = format!("l{lane}-{}", k / 2);
                let part = dir.join(format!("{name}.part"));
                if k.is_multiple_of(2) {
                    let bytes = format!("lane {lane} put {}\n", k / 2).into_bytes();
                    (Op::PutWrite, Step::Write(part, bytes))
                } else {
                    (Op::PutCommit, Step::Rename(part, dir.join(name)))
                }
            }
            Kind::Held => {
                let index = (lane + k) % self.handles.len();
                (Op::Held, Step::Held(index, self.handles[index].clone()))
            }
            Kind::Cold => {
                let (dir, tree) = self.cold.as_ref()?;
                let path = dir.join(tree.nth_path(n));
                (Op::Cold, Step::Read(path, tree.nth_bytes(n).to_vec()))
            }
        })
    }

    /// What a report names the step by.
    fn what(&self, step: &Step) -> String {
        match step {
            Step::Stat(path) | Step::Read(path, _) | Step::List(path) | Step::Write(path, _) => {
                shown(path, &self.root)
            }
            Step::Rename(_, to) => shown(to, &self.root),
            Step::Held(index, _) => format!("handle {index}"),
        }
    }
}

/// What the lanes and the load share.
#[derive(Debug, Default)]
struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
    calls: Mutex<Vec<Call>>,
    /// The call each lane has made and not yet had answered.
    flight: Mutex<Vec<Option<Call>>>,
    placed: Mutex<Vec<PathBuf>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running load (module docs).
#[derive(Debug)]
pub struct Load {
    shared: Arc<Shared>,
    lanes: Mutex<Vec<JoinHandle<()>>>,
    clock: Stopwatch,
}

impl Load {
    /// Starts the lanes of `plan`, calling through `target`, their times read on `clock`.
    #[must_use]
    pub(crate) fn start(plan: &Plan, target: Arc<dyn Target>, clock: Stopwatch) -> Self {
        let kinds = kinds(plan);
        let steps = Arc::new(Steps {
            root: plan.root.clone(),
            held: plan.held.clone(),
            cold: plan.cold.clone(),
            put: plan.put.clone(),
            handles: handles(plan).into_iter().map(|(_, want)| want).collect(),
        });
        let shared = Arc::new(Shared {
            flight: Mutex::new(vec![None; plan.lanes]),
            ..Shared::default()
        });
        let lanes = (0..plan.lanes)
            .map(|lane| {
                let kind = kinds[lane % kinds.len()];
                let (shared, steps, target) =
                    (Arc::clone(&shared), Arc::clone(&steps), Arc::clone(&target));
                std::thread::spawn(move || run_lane(lane, kind, &shared, &steps, &*target, clock))
            })
            .collect();
        Self {
            shared,
            lanes: Mutex::new(lanes),
            clock,
        }
    }

    /// Adds a placed path for the lanes of placed paths to look up.
    pub fn place(&self, at: PathBuf) {
        locked(&self.shared.placed).push(at);
    }

    /// Records a call made beside the lanes (the provider's).
    pub fn record(&self, call: Call) {
        locked(&self.shared.calls).push(call);
    }

    /// Holds the lanes after their call, or lets them go on.
    pub fn pause(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
    }

    /// Whether the lanes are held.
    #[must_use]
    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
    }

    /// Whether the load was stopped.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.shared.stop.load(Ordering::SeqCst)
    }

    /// Stops the lanes and waits, at most `grace`, for each to end: every call, the one a lane
    /// had not had answered by then with none.
    pub fn stop(&self, grace: Duration) -> Vec<Call> {
        self.shared.stop.store(true, Ordering::SeqCst);
        let since = self.clock.elapsed();
        let mut lanes = std::mem::take(&mut *locked(&self.lanes));
        while lanes.iter().any(|lane| !lane.is_finished())
            && self.clock.elapsed().saturating_sub(since) < grace
        {
            std::thread::sleep(PACE);
        }
        lanes.retain(|lane| !lane.is_finished());
        // The lanes still in a call are left to the kernel: their handles are dropped, which
        // detaches them.
        drop(lanes);
        // The flight's lock is taken first and held, as a lane holds it while it moves its call
        // to the calls: a call is in one of the two, never in neither.
        let mut flight = locked(&self.shared.flight);
        let mut calls = std::mem::take(&mut *locked(&self.shared.calls));
        calls.extend(flight.iter_mut().filter_map(Option::take));
        drop(flight);
        calls.sort_by_key(|call| (call.start, call.lane));
        calls
    }
}

/// Lane `lane` of `kind`: its calls until the load stops (module docs).
fn run_lane(
    lane: usize,
    kind: Kind,
    shared: &Shared,
    steps: &Steps,
    target: &dyn Target,
    clock: Stopwatch,
) {
    let mut k = 0usize;
    while !shared.stop.load(Ordering::SeqCst) {
        let next = if shared.paused.load(Ordering::SeqCst) {
            None
        } else {
            steps.step(kind, lane, k, &locked(&shared.placed))
        };
        let Some((op, step)) = next else {
            std::thread::sleep(PACE);
            continue;
        };
        let call = Call {
            lane,
            op,
            what: steps.what(&step),
            start: clock.elapsed(),
            done: None,
        };
        locked(&shared.flight)[lane] = Some(call);
        let answer = target.run(&step);
        let end = clock.elapsed();
        // After a put's write that failed there is no file to commit: the next call writes again.
        let skip = usize::from(op == Op::PutWrite && answer != Answer::Done);
        let mut flight = locked(&shared.flight);
        // None when the load's stop took the call as not answered, after its grace.
        let taken = flight[lane].take();
        locked(&shared.calls).extend(taken.map(|call| Call {
            done: Some((end, answer)),
            ..call
        }));
        drop(flight);
        k += 1 + skip;
        std::thread::sleep(PACE);
    }
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod tests;
