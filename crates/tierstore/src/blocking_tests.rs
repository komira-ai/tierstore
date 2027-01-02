//! The lanes of the blocking calls: no more calls of a lane run at once than it has slots, the
//! calls past them wait and then run, a slot is given back however its call ends, and the gauges
//! say what runs and what waits. Each test has lanes of its own ([`Slots::new`]); none uses the
//! lanes of the process.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tokio::sync::watch;

use super::{BlockingThreads, Lane, NoAnswer, Slots, install, own_thread, own_thread_of, slots};

/// The calls of a test, held until a gate opens.
struct Held {
    /// The calls that run now, and the most that ran at once.
    seen: watch::Sender<(usize, usize)>,
    /// Open once it is `true`.
    gate: (Mutex<bool>, Condvar),
}

impl Held {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seen: watch::Sender::new((0, 0)),
            gate: (Mutex::new(false), Condvar::new()),
        })
    }

    /// One call: it says it runs, waits until the gate opens, and says it ended.
    fn call(&self) {
        self.seen.send_modify(|(running, peak)| {
            *running += 1;
            *peak = (*peak).max(*running);
        });
        let (open, opened) = &self.gate;
        let open = open.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            opened
                .wait_while(open, |open| !*open)
                .unwrap_or_else(PoisonError::into_inner),
        );
        self.seen.send_modify(|(running, _)| *running -= 1);
    }

    fn open(&self) {
        let (open, opened) = &self.gate;
        *open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        opened.notify_all();
    }

    /// Waits until `running` calls run.
    async fn running(&self, running: usize) {
        let mut seen = self.seen.subscribe();
        seen.wait_for(|(now, _)| *now == running).await.unwrap();
    }

    fn peak(&self) -> usize {
        self.seen.borrow().1
    }
}

/// Waits, yielding to the runtime, until `slots` counts `waiting` calls of `lane` as waiting.
async fn until_waiting(slots: &Slots, lane: Lane, waiting: usize) {
    while slots.waiting(lane) != waiting {
        tokio::task::yield_now().await;
    }
}

/// Lanes of 16 threads: eight slots of work, four of wait.
fn sixteen() -> Arc<Slots> {
    Slots::new(BlockingThreads::new(16).unwrap())
}

/// Asserts that 20 calls of the work lane made at once on lanes of 16 threads run eight at a time,
/// that the twelve others are counted as waiting meanwhile, and that every one runs once the first
/// eight end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lane_runs_no_more_calls_at_once_than_its_slots_and_the_rest_wait_then_run() {
    let (slots, held) = (sixteen(), Held::new());
    let calls: Vec<_> = (0..20)
        .map(|_| {
            let held = Arc::clone(&held);
            slots.spawn(Lane::Work, move || held.call())
        })
        .collect();
    held.running(8).await;
    until_waiting(&slots, Lane::Work, 12).await;
    assert_eq!(slots.running(Lane::Work), 8);
    assert_eq!(held.peak(), 8);
    held.open();
    for call in calls {
        call.await.unwrap();
    }
    assert_eq!(held.peak(), 8);
    assert_eq!(slots.running(Lane::Work), 0);
    assert_eq!(slots.waiting(Lane::Work), 0);
}

/// Asserts that the wait lane of 16 threads runs four calls at once, and that a full wait lane
/// holds up no call of the work lane: the two lanes have slots of their own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_wait_lane_has_slots_of_its_own_and_a_full_one_holds_up_no_work() {
    let (slots, held) = (sixteen(), Held::new());
    let waits: Vec<_> = (0..6)
        .map(|_| {
            let held = Arc::clone(&held);
            slots.spawn(Lane::Wait, move || held.call())
        })
        .collect();
    held.running(4).await;
    until_waiting(&slots, Lane::Wait, 2).await;
    assert_eq!(slots.running(Lane::Wait), 4);
    let work = slots.run(Lane::Work, || 7).await.unwrap();
    assert_eq!(work, 7);
    assert_eq!(slots.running(Lane::Work), 0);
    held.open();
    for wait in waits {
        wait.await.unwrap();
    }
    assert_eq!(held.peak(), 4);
    assert_eq!(slots.waiting(Lane::Wait), 0);
}

/// Asserts that a caller that stops waiting for a slot is no longer counted as waiting and its
/// work never runs, and that a call whose caller stops waiting once it runs keeps its slot until
/// its work ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_that_stops_waiting_is_not_counted_and_a_running_call_keeps_its_slot() {
    let (slots, held) = (sixteen(), Held::new());
    let taken: Vec<_> = (0..4)
        .map(|_| {
            let held = Arc::clone(&held);
            slots.spawn(Lane::Wait, move || held.call())
        })
        .collect();
    held.running(4).await;
    let ran = Arc::new(Mutex::new(false));
    let marking = Arc::clone(&ran);
    let late = slots.spawn(Lane::Wait, move || *marking.lock().unwrap() = true);
    until_waiting(&slots, Lane::Wait, 1).await;
    late.handle.abort();
    assert!(late.await.unwrap_err().is_cancelled());
    until_waiting(&slots, Lane::Wait, 0).await;
    // The callers of the four that run stop waiting: their slots stay taken.
    for call in taken {
        call.handle.abort();
    }
    assert_eq!(slots.running(Lane::Wait), 4);
    held.open();
    held.running(0).await;
    assert!(!*ran.lock().unwrap());
    let after = slots.run(Lane::Wait, || "free").await.unwrap();
    assert_eq!(after, "free");
}

/// Asserts that a call whose work panics is answered with tokio's error of a panic, and gives its
/// slot back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_that_panics_is_answered_with_the_panic_and_gives_its_slot_back() {
    let slots = sixteen();
    let failed = slots
        .run(Lane::Work, || -> u8 { panic!("the work failed") })
        .await
        .unwrap_err();
    assert!(failed.is_panic());
    assert_eq!(slots.running(Lane::Work), 0);
    let spawned = slots.spawn(Lane::Work, || -> u8 { panic!("again") });
    assert!(spawned.await.unwrap_err().is_panic());
    assert_eq!(slots.running(Lane::Work), 0);
}

/// Asserts that a call spawned on a lane runs to its end when its handle is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spawned_call_runs_when_its_handle_is_dropped() {
    let (slots, held) = (sixteen(), Held::new());
    let calling = Arc::clone(&held);
    drop(slots.spawn(Lane::Work, move || calling.call()));
    held.running(1).await;
    held.open();
    held.running(0).await;
    assert_eq!(held.peak(), 1);
}

/// Asserts that a call spawned on a lane with a free slot starts on a blocking thread while its
/// caller holds the only thread of a current-thread runtime and never yields, as a call of
/// `spawn_blocking` does: a caller may wait for it without yielding (the NFS front's tests wait
/// for a fill so). Catches a spawned call that takes its slot only once its caller yields.
#[tokio::test]
async fn a_spawned_call_with_a_free_slot_starts_before_its_caller_yields() {
    let slots = sixteen();
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let starting = Arc::clone(&started);
    let spawned = slots.spawn(Lane::Wait, move || {
        starting.store(true, std::sync::atomic::Ordering::SeqCst);
        5
    });
    let looks = (0..50_000_000u32).find(|_| {
        std::thread::yield_now();
        started.load(std::sync::atomic::Ordering::SeqCst)
    });
    assert!(looks.is_some(), "the call never started");
    assert_eq!(spawned.await.unwrap(), 5);
    assert_eq!(slots.running(Lane::Wait), 0);
}

/// Asserts the bounds of `server.max_blocking_threads` (16 to 4096), the default of 64, and the
/// slots of each lane: half and a quarter of the threads.
#[test]
fn the_threads_are_from_16_to_4096_and_the_lanes_are_a_half_and_a_quarter() {
    assert_eq!(BlockingThreads::new(15), None);
    assert_eq!(BlockingThreads::new(16).map(BlockingThreads::get), Some(16));
    assert_eq!(
        BlockingThreads::new(4096).map(BlockingThreads::get),
        Some(4096)
    );
    assert_eq!(BlockingThreads::new(4097), None);
    assert_eq!(BlockingThreads::default().get(), 64);
    assert_eq!(BlockingThreads::DEFAULT.slots(Lane::Work), 32);
    assert_eq!(BlockingThreads::DEFAULT.slots(Lane::Wait), 16);
    let odd = BlockingThreads::new(18).unwrap();
    assert_eq!((odd.slots(Lane::Work), odd.slots(Lane::Wait)), (9, 4));
}

/// Asserts the whole of the lines the lanes give `/metricz`, with threads counted and calls
/// running and waiting, and that the threads are the runtime's less its workers, never below zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gauges_say_the_cap_the_threads_and_the_calls_of_each_lane() {
    let (slots, held) = (sixteen(), Held::new());
    for _ in 0..5 {
        slots.count_thread(true);
    }
    slots.count_thread(false);
    slots.set_workers(2);
    assert_eq!(slots.blocking_threads(), 2);
    let calls: Vec<_> = (0..10)
        .map(|_| {
            let held = Arc::clone(&held);
            slots.spawn(Lane::Work, move || held.call())
        })
        .collect();
    held.running(8).await;
    until_waiting(&slots, Lane::Work, 2).await;
    assert_eq!(
        slots.render(),
        "# TYPE tierstore_blocking_threads_limit gauge\n\
         tierstore_blocking_threads_limit 16\n\
         # TYPE tierstore_blocking_threads gauge\n\
         tierstore_blocking_threads 2\n\
         # TYPE tierstore_blocking_calls_limit gauge\n\
         tierstore_blocking_calls_limit{lane=\"work\"} 8\n\
         tierstore_blocking_calls_limit{lane=\"wait\"} 4\n\
         # TYPE tierstore_blocking_calls_running gauge\n\
         tierstore_blocking_calls_running{lane=\"work\"} 8\n\
         tierstore_blocking_calls_running{lane=\"wait\"} 0\n\
         # TYPE tierstore_blocking_calls_waiting gauge\n\
         tierstore_blocking_calls_waiting{lane=\"work\"} 2\n\
         tierstore_blocking_calls_waiting{lane=\"wait\"} 0\n"
    );
    held.open();
    for call in calls {
        call.await.unwrap();
    }
    slots.set_workers(9);
    assert_eq!(slots.blocking_threads(), 0);
}

/// Asserts that the lanes of the process are those the first of `install` and `slots` made, and
/// that the work and wait calls of the process run on them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_process_has_one_set_of_lanes_and_its_calls_run_on_them() {
    let first = slots();
    assert!(Arc::ptr_eq(
        first,
        install(BlockingThreads::new(16).unwrap())
    ));
    assert_eq!(super::work(|| 1).await.unwrap(), 1);
    assert_eq!(super::wait(|| 2).await.unwrap(), 2);
    assert_eq!(super::spawn_work(|| 3).await.unwrap(), 3);
    assert_eq!(super::spawn_wait(|| 4).await.unwrap(), 4);
}

/// Asserts that the lane of the mount protocol server's pack opens is the work lane of the
/// process: as many calls at once as the lane has slots, and a call it runs is run and answered,
/// one that panics with tokio's error of the panic.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lane_of_the_pack_opens_is_the_work_lane_of_the_process() {
    use tierstore_mount_server::Lane as _;

    let lane = super::OpenLane;
    assert_eq!(lane.limit().get(), slots().limit(Lane::Work));
    let (ran, answered) = std::sync::mpsc::channel();
    lane.run(Box::new(move || ran.send(7).unwrap()))
        .await
        .unwrap();
    assert_eq!(answered.recv().unwrap(), 7);
    let panicked = lane.run(Box::new(|| panic!("an open panicked"))).await;
    assert!(panicked.unwrap_err().is_panic());
}

/// Asserts that a call on a thread of its own runs on a thread of that name, in the caller's
/// runtime, and gives its answer; that one that panics is answered with the name of its thread,
/// and `resume` goes on with the panic it had; and that `resume` of a thread that did not start
/// panics with the message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_on_a_thread_of_its_own_answers_or_resumes_its_panic() {
    let answered = own_thread("ts-own-test", || {
        let name = std::thread::current().name().map(str::to_owned);
        let runtime = tokio::runtime::Handle::try_current().is_ok();
        (name, runtime)
    })
    .await
    .unwrap();
    assert_eq!(answered, (Some("ts-own-test".to_owned()), true));
    let failed = own_thread("ts-own-panic", || -> u8 { std::panic::panic_any(41_u32) })
        .await
        .unwrap_err();
    assert_eq!(
        failed.to_string(),
        "the thread ts-own-panic gave no answer: it could not start or it panicked"
    );
    let resumed =
        std::panic::catch_unwind(AssertUnwindSafe(move || -> u8 { failed.resume() })).unwrap_err();
    assert_eq!(resumed.downcast_ref::<u32>(), Some(&41));
    let unstarted = NoAnswer {
        name: "ts-never".to_owned(),
        panicked: None,
    };
    let said = std::panic::catch_unwind(AssertUnwindSafe(move || -> u8 { unstarted.resume() }))
        .unwrap_err();
    assert_eq!(
        said.downcast_ref::<String>().map(String::as_str),
        Some("the thread ts-never gave no answer: it could not start or it panicked")
    );
}

/// Asserts that a call whose thread cannot start (a stack no system can give) is answered that its
/// thread gave no answer, with nothing to resume, and that its work never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_whose_thread_cannot_start_gives_no_answer() {
    let ran = Arc::new(Mutex::new(false));
    let marking = Arc::clone(&ran);
    let huge = std::thread::Builder::new().stack_size(1 << 62);
    let failed = own_thread_of(huge, "ts-no-stack", move || *marking.lock().unwrap() = true)
        .await
        .unwrap_err();
    assert!(failed.panicked.is_none());
    assert_eq!(
        failed.to_string(),
        "the thread ts-no-stack gave no answer: it could not start or it panicked"
    );
    assert!(!*ran.lock().unwrap());
}
