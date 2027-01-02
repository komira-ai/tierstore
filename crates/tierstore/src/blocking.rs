//! The blocking calls of the process: how many threads tokio's blocking pool may run, how many
//! calls of each kind run on it at once, and where a call past that bound waits.
//!
//! The runtime a start serves on has at most [`BlockingThreads`] blocking threads
//! (`server.max_blocking_threads`, 64 if not given), where tokio's default is 512. tokio queues a
//! blocking call that finds every thread busy, in a queue with no bound; so no call of this crate
//! goes to the pool unless it holds a slot of one of two lanes first, and a call that finds every
//! slot of its lane taken waits for one as a future, in the order the calls came, holding no
//! thread and making no allocation of its own:
//!
//! - **work** ([`Lane::Work`]): a call that does its own reading, writing, hashing or syncing and
//!   waits for nothing else of the process: half the threads (32 of 64).
//! - **wait** ([`Lane::Wait`]): a call that holds its thread while it waits for other work of the
//!   process, which may need a blocking thread of its own (a fill of the NFS frontend waits for the
//!   cache's fill; a write of a `dir` tier waits for the lock of an entry another write holds): a
//!   quarter of the threads (16 of 64). A call of this lane waits only for calls of the work lane,
//!   or for work that holds no blocking thread, never for another call of its own lane.
//!
//! The rest of the threads (16 of 64) are for the blocking calls no lane holds: those `tokio::fs`
//! makes, and the few calls made once at a start, a hand-over or a stop that wait for nothing.
//! A call that waits for other work and is made once in the life of a mount or a hand-over runs
//! on a thread of its own ([`own_thread`]), not on the pool. So the calls that hold a thread while
//! they wait are at most the wait lane's slots, fewer than the threads; the other threads run
//! calls that end, and a waiting call always gets its answer.
//!
//! The mount protocol server's pack opens hold a slot of the work lane too ([`OpenLane`]): the
//! server runs at most as many at once as the lane has slots, and the others wait for their turn
//! in the server, each in the queue of its mount.
//!
//! How many calls wait for a slot is bounded by the callers: each waits in the task of a request,
//! a fill or a loop that is bounded where it is admitted.
//!
//! The figures (`/metricz`, rendered by [`Slots::render`] for the process's own server):
//! `tierstore_blocking_threads_limit`, the cap; `tierstore_blocking_threads`, the blocking
//! threads that run now, whether busy or idle (tokio lets an idle one go after 10 s);
//! `tierstore_blocking_calls_limit`, `tierstore_blocking_calls_running` and
//! `tierstore_blocking_calls_waiting` with the label `lane` (`work` or `wait`): the slots of the
//! lane, the calls that hold one, and the calls that wait for one.

use std::any::Any;
use std::fmt::Write as _;
use std::future::Future;
#[cfg(target_os = "linux")]
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use tokio::sync::{Semaphore, oneshot};
use tokio::task::{JoinError, JoinHandle};

/// The gauge of the cap.
const THREADS_LIMIT: &str = "tierstore_blocking_threads_limit";
/// The gauge of the blocking threads that run.
const THREADS: &str = "tierstore_blocking_threads";
/// The gauge of the slots of each lane.
const CALLS_LIMIT: &str = "tierstore_blocking_calls_limit";
/// The gauge of the calls that hold a slot.
const CALLS_RUNNING: &str = "tierstore_blocking_calls_running";
/// The gauge of the calls that wait for a slot.
const CALLS_WAITING: &str = "tierstore_blocking_calls_waiting";

/// The most blocking threads the runtime a start serves on runs at once
/// (`server.max_blocking_threads`): from [`BlockingThreads::LEAST`] to [`BlockingThreads::MOST`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockingThreads(usize);

impl BlockingThreads {
    /// The default: 64. Most blocking calls of a node are reads and writes of its NVMe drive, and
    /// 32 of them at once (the work lane) keep the drive's queue as deep as the drive needs to
    /// give its full rate; more at once would only wait in the drive's queue.
    pub const DEFAULT: Self = Self(64);
    /// The least: 16, so that each lane and the rest have four threads at least.
    pub const LEAST: usize = 16;
    /// The most: 4096.
    pub const MOST: usize = 4096;

    /// `threads`, if it is from [`Self::LEAST`] to [`Self::MOST`].
    #[must_use]
    pub fn new(threads: usize) -> Option<Self> {
        (Self::LEAST..=Self::MOST)
            .contains(&threads)
            .then_some(Self(threads))
    }

    /// The count.
    #[must_use]
    pub fn get(self) -> usize {
        self.0
    }

    /// The slots of `lane`: half the threads for the work lane, a quarter for the wait lane.
    fn slots(self, lane: Lane) -> usize {
        match lane {
            Lane::Work => self.0 / 2,
            Lane::Wait => self.0 / 4,
        }
    }
}

impl Default for BlockingThreads {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The lane a blocking call takes a slot of (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    /// A call that waits for nothing else of the process.
    Work,
    /// A call that waits for other work of the process.
    Wait,
}

/// The label of each lane, in the order of [`Lane`].
const LANES: [(Lane, &str); 2] = [(Lane::Work, "work"), (Lane::Wait, "wait")];

/// The slots of one lane.
#[derive(Debug)]
struct LaneSlots {
    /// One permit for each call that may run at once.
    permits: Arc<Semaphore>,
    /// The permits there are.
    limit: usize,
    /// The calls that wait for a permit.
    waiting: AtomicUsize,
}

impl LaneSlots {
    fn new(limit: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(limit)),
            limit,
            waiting: AtomicUsize::new(0),
        }
    }

    /// The calls that hold a permit.
    fn running(&self) -> usize {
        self.limit - self.permits.available_permits()
    }
}

/// The lanes of the blocking calls of a process, and the count of the blocking threads of the
/// runtime it serves on (module docs).
#[derive(Debug)]
pub(crate) struct Slots {
    threads: BlockingThreads,
    work: LaneSlots,
    wait: LaneSlots,
    /// The threads of the runtime that run now, its workers and its blocking threads, counted by
    /// the runtime's hooks of a thread's start and stop (`Slots::count_thread`).
    alive: AtomicUsize,
    /// The runtime's workers, which tokio runs on threads of its blocking pool too.
    workers: AtomicUsize,
}

impl Slots {
    /// The lanes of a runtime with `threads` blocking threads.
    #[must_use]
    pub(crate) fn new(threads: BlockingThreads) -> Arc<Self> {
        Arc::new(Self {
            threads,
            work: LaneSlots::new(threads.slots(Lane::Work)),
            wait: LaneSlots::new(threads.slots(Lane::Wait)),
            alive: AtomicUsize::new(0),
            workers: AtomicUsize::new(0),
        })
    }

    /// The cap of the blocking threads.
    #[must_use]
    pub(crate) fn threads(&self) -> BlockingThreads {
        self.threads
    }

    fn lane(&self, lane: Lane) -> &LaneSlots {
        match lane {
            Lane::Work => &self.work,
            Lane::Wait => &self.wait,
        }
    }

    /// Counts a thread of the runtime that starts (`started`) or stops.
    pub(crate) fn count_thread(&self, started: bool) {
        if started {
            self.alive.fetch_add(1, Ordering::SeqCst);
        } else {
            self.alive.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Says the runtime has `workers` worker threads, which are not blocking threads.
    pub(crate) fn set_workers(&self, workers: usize) {
        self.workers.store(workers, Ordering::SeqCst);
    }

    /// The blocking threads that run now: the runtime's threads less its workers.
    #[must_use]
    pub(crate) fn blocking_threads(&self) -> usize {
        let alive = self.alive.load(Ordering::SeqCst);
        alive.saturating_sub(self.workers.load(Ordering::SeqCst))
    }

    /// The calls of `lane` that hold a slot.
    #[must_use]
    pub(crate) fn running(&self, lane: Lane) -> usize {
        self.lane(lane).running()
    }

    /// The slots of `lane`.
    #[must_use]
    pub(crate) fn limit(&self, lane: Lane) -> usize {
        self.lane(lane).limit
    }

    /// The calls of `lane` that wait for a slot.
    #[must_use]
    pub(crate) fn waiting(&self, lane: Lane) -> usize {
        self.lane(lane).waiting.load(Ordering::SeqCst)
    }

    /// Runs `work` on a blocking thread once it holds a slot of `lane`, and gives its answer, or
    /// tokio's error if it panicked or the runtime shut down before it ran. The slot is given back
    /// when `work` ends, also when the caller stopped waiting for it.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        lane: Lane,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, JoinError> {
        let slots = self.lane(lane);
        let held = {
            let _waiting = Waiting::of(&slots.waiting);
            Arc::clone(&slots.permits).acquire_owned().await
        };
        // The semaphore is never closed, so the permit is always there.
        let held = held.ok();
        #[cfg(test)]
        let (busy, on_thread) = {
            let busy = busy::Busy::start();
            (busy.clone(), busy)
        };
        let answer = tokio::task::spawn_blocking(move || {
            let _held = held;
            #[cfg(test)]
            let _running = on_thread.enter();
            work()
        })
        .await;
        #[cfg(test)]
        drop(busy);
        answer
    }

    /// [`Slots::run`] as a task of its own, which goes on when its handle is dropped. A call that
    /// finds a free slot is handed to a blocking thread here, before its caller next yields, as
    /// `spawn_blocking` hands it; one that finds none waits for a slot in a task of its own.
    pub(crate) fn spawn<T: Send + 'static>(
        self: &Arc<Self>,
        lane: Lane,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Spawned<T> {
        #[cfg(test)]
        let mut counted = None;
        let handle = match Arc::clone(&self.lane(lane).permits).try_acquire_owned() {
            Ok(held) => {
                #[cfg(test)]
                let on_thread = counted.insert(busy::Busy::start()).clone();
                tokio::task::spawn_blocking(move || {
                    let _held = held;
                    #[cfg(test)]
                    let _running = on_thread.enter();
                    Ok(work())
                })
            }
            // Counted by `run` from when it holds a slot: a call that waits for one is not in
            // flight, and the slots may be held by calls parked at a test's gate.
            Err(_) => {
                let slots = Arc::clone(self);
                tokio::spawn(async move { slots.run(lane, work).await })
            }
        };
        Spawned {
            handle,
            #[cfg(test)]
            _busy: counted,
        }
    }

    /// The lines of `/metricz`: the cap and the threads that run, and the slots, the running
    /// calls and the waiting calls of each lane.
    #[must_use]
    pub(crate) fn render(&self) -> String {
        let mut text = String::new();
        let _ = write!(
            text,
            "# TYPE {THREADS_LIMIT} gauge\n{THREADS_LIMIT} {}\n",
            self.threads.get()
        );
        let _ = write!(
            text,
            "# TYPE {THREADS} gauge\n{THREADS} {}\n",
            self.blocking_threads()
        );
        let families: [(&str, Gauge); 3] = [
            (CALLS_LIMIT, Self::limit),
            (CALLS_RUNNING, Self::running),
            (CALLS_WAITING, Self::waiting),
        ];
        for (name, value) in families {
            let _ = writeln!(text, "# TYPE {name} gauge");
            for (lane, label) in LANES {
                let _ = writeln!(text, "{name}{{lane=\"{label}\"}} {}", value(self, lane));
            }
        }
        text
    }
}

/// A gauge of one lane of a set of lanes.
type Gauge = fn(&Slots, Lane) -> usize;

/// One call counted as waiting for a slot while this lives.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn of(waiting: &'a AtomicUsize) -> Self {
        waiting.fetch_add(1, Ordering::SeqCst);
        Self(waiting)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The answer of a call [`Slots::spawn`] made: a future of its answer, as tokio's handle of a
/// blocking call is.
#[derive(Debug)]
pub(crate) struct Spawned<T> {
    handle: JoinHandle<Result<T, JoinError>>,
    /// The call that found a free slot, counted as in flight while its handle waits for it too
    /// ([`busy`]); one that waited for a slot is counted by [`Slots::run`].
    #[cfg(test)]
    _busy: Option<busy::Busy>,
}

impl<T> Future for Spawned<T> {
    type Output = Result<T, JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.handle)
            .poll(cx)
            .map(|done| done.and_then(|ran| ran))
    }
}

/// The lanes of this process: those [`install`] set, or those of [`BlockingThreads::DEFAULT`].
pub(crate) fn slots() -> &'static Arc<Slots> {
    SLOTS.get_or_init(|| Slots::new(BlockingThreads::DEFAULT))
}

/// Sets the lanes of this process to those of `threads`, once, before any blocking call is made,
/// and gives them; a second call gives those of the first.
pub(crate) fn install(threads: BlockingThreads) -> &'static Arc<Slots> {
    SLOTS.get_or_init(|| Slots::new(threads))
}

static SLOTS: OnceLock<Arc<Slots>> = OnceLock::new();

/// [`Slots::run`] with the lanes of this process, in the work lane.
pub(crate) async fn work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, JoinError> {
    slots().run(Lane::Work, work).await
}

/// [`Slots::run`] with the lanes of this process, in the wait lane.
pub(crate) async fn wait<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, JoinError> {
    slots().run(Lane::Wait, work).await
}

/// [`Slots::spawn`] with the lanes of this process, in the work lane.
pub(crate) fn spawn_work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Spawned<T> {
    slots().spawn(Lane::Work, work)
}

/// Where the process's resource manager makes room for a request that waits
/// ([`tierstore_limits::Manager::admit`], a mount): a call of the work lane, since letting go of
/// unused entries closes their files and waits for no other work, spawned as a task of its own
/// ([`spawn_work`]) so that a request that gives up does not cancel it. Never on a thread of the
/// runtime.
pub(crate) struct WorkLane;

impl tierstore_limits::Blocking for WorkLane {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> tierstore_limits::BoxFuture {
        let spawned = spawn_work(job);
        Box::pin(async move {
            // A job that panicked, or a runtime that shut down first: the manager's request then
            // waits as one that made no room.
            let _ = spawned.await;
        })
    }
}

/// Where the mount protocol server runs the blocking calls that open the packs of the trees it
/// serves (`tierstore_mount_server::Lane`): each a call of the work lane, since it creates, syncs
/// and folds the files of the pack's entry and waits for no other work, as many of them at once as
/// the work lane has slots. Past that, a call waits for its turn in the server, in the queue of its
/// mount, so that a wave of trees opened at once takes the lane in turn, one open of each tree at
/// a time, rather than in the order the opens came (where a tree's open waited behind the whole
/// pack list of every tree asked before it), and leaves the rest of the blocking threads to the
/// calls of the other lanes.
#[cfg(target_os = "linux")]
pub(crate) struct OpenLane;

#[cfg(target_os = "linux")]
impl tierstore_mount_server::Lane for OpenLane {
    fn limit(&self) -> NonZeroUsize {
        NonZeroUsize::new(slots().limit(Lane::Work)).unwrap_or(NonZeroUsize::MIN)
    }

    fn run(&self, call: tierstore_mount_server::Call) -> tierstore_mount_server::Ran {
        Box::pin(spawn_work(call))
    }
}

/// [`Slots::spawn`] with the lanes of this process, in the wait lane.
pub(crate) fn spawn_wait<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Spawned<T> {
    slots().spawn(Lane::Wait, work)
}

/// Why a call on a thread of its own gave no answer: the thread could not be started, or `work`
/// panicked.
#[derive(Debug, thiserror::Error)]
#[error("the thread {name} gave no answer: it could not start or it panicked")]
pub(crate) struct NoAnswer {
    name: String,
    /// What `work` panicked with, or none where the thread did not start.
    panicked: Option<Box<dyn Any + Send>>,
}

impl NoAnswer {
    /// Goes on with the panic of `work` on the caller's thread, as a caller of tokio's blocking
    /// call does with `resume_unwind(why.into_panic())`; or, where the thread did not start,
    /// panics with this message.
    pub(crate) fn resume(self) -> ! {
        match self.panicked {
            Some(panicked) => std::panic::resume_unwind(panicked),
            None => std::panic::panic_any(self.to_string()),
        }
    }
}

/// Runs `work` on a new thread called `name`, in the runtime of the caller (so that it may call
/// `Handle::current`), and gives its answer: for a call that waits for other work of the process
/// and is made once in the life of a mount or a hand-over, which must hold no thread of the
/// blocking pool (module docs). The thread is not joined: it ends with `work`.
pub(crate) fn own_thread<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Result<T, NoAnswer>> + Send + 'static {
    own_thread_of(std::thread::Builder::new(), name, work)
}

/// [`own_thread`] on a thread that `builder` makes.
fn own_thread_of<T: Send + 'static>(
    builder: std::thread::Builder,
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Result<T, NoAnswer>> + Send + 'static {
    let (answer, answered) = oneshot::channel();
    let runtime = tokio::runtime::Handle::current();
    #[cfg(test)]
    let (busy, on_thread) = {
        let busy = busy::Busy::start();
        (busy.clone(), busy)
    };
    let started = builder.name(name.to_owned()).spawn(move || {
        #[cfg(test)]
        let _running = on_thread.enter();
        let _entered = runtime.enter();
        // The panic has been said by the hook; the caller gets what it panicked with.
        let _ = answer.send(std::panic::catch_unwind(AssertUnwindSafe(work)));
    });
    let name = name.to_owned();
    async move {
        // A thread that did not start dropped `answer` with its closure.
        drop(started);
        let answered = answered.await;
        #[cfg(test)]
        drop(busy);
        match answered {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(panicked)) => Err(NoAnswer {
                name,
                panicked: Some(panicked),
            }),
            Err(_) => Err(NoAnswer {
                name,
                panicked: None,
            }),
        }
    }
}

#[cfg(test)]
#[path = "blocking_busy.rs"]
pub(crate) mod busy;

#[cfg(test)]
#[path = "blocking_tests.rs"]
mod tests;
