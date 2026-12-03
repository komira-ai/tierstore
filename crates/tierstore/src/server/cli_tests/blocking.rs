//! The blocking threads of the runtime a start serves on (`cli::blocking`): however many blocking
//! calls are made at once, no more than the cap run at once, and the calls past it wait for a
//! thread and then run.

use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tokio::sync::watch;

use super::super::{Error, blocking};

/// The blocking threads of a start whose file does not set `server.max_blocking_threads`.
const CAP: usize = 64;

/// The calls made at once: more than three times the cap.
const CALLS: usize = 200;

/// What the calls have done so far.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    /// The calls running now.
    running: usize,
    /// The most that ran at once.
    peak: usize,
    /// The calls that ended.
    ended: usize,
}

/// One call: it says it runs, waits until `gate` is open, and says it ended.
fn call(seen: &watch::Sender<Seen>, gate: &(Mutex<bool>, Condvar)) {
    seen.send_modify(|seen| {
        seen.running += 1;
        seen.peak = seen.peak.max(seen.running);
    });
    let (open, opened) = gate;
    let open = open.lock().unwrap_or_else(PoisonError::into_inner);
    let open = opened
        .wait_while(open, |open| !*open)
        .unwrap_or_else(PoisonError::into_inner);
    drop(open);
    seen.send_modify(|seen| {
        seen.running -= 1;
        seen.ended += 1;
    });
}

/// Asserts that `CALLS` blocking calls made at once on the serving runtime, each held until the
/// cap of them run, never run more than `CAP` at once, and that every one of them runs: those past
/// the cap wait for a thread that a call before them gave back.
#[test]
fn the_serving_runtime_runs_no_more_blocking_calls_at_once_than_its_cap() {
    let (seen, mut watching) = watch::channel(Seen::default());
    let seen = Arc::new(seen);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let last = blocking(async move {
        let calls: Vec<_> = (0..CALLS)
            .map(|_| {
                let (seen, gate) = (Arc::clone(&seen), Arc::clone(&gate));
                tokio::task::spawn_blocking(move || call(&seen, &gate))
            })
            .collect();
        // The cap of them run; then the gate opens for every call.
        watching.wait_for(|seen| seen.running >= CAP).await?;
        let (open, opened) = &*gate;
        *open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        opened.notify_all();
        for done in calls {
            done.await?;
        }
        let last = *watching.borrow();
        Ok::<_, Error>(last)
    })
    .expect("the calls ran");
    assert_eq!(last.ended, CALLS, "{last:?}");
    assert_eq!(last.running, 0, "{last:?}");
    assert_eq!(last.peak, CAP, "{last:?}");
}
