//! The count of blocking work in flight: a piece is counted from its start while any clone of it
//! lives, a thread that runs it and waits at a gate is not counted while it waits, and the helpers
//! that start blocking work count it while it runs. A test with a count of its own asserts what is
//! not counted; one of the process's count asserts only what its own work holds, since the other
//! tests of the process (one process under Buck2) count work of theirs on it.

use std::sync::mpsc;

use super::{Busy, Flight, counted, parked, process, spawn_blocking, thread};

/// A count of a test's own, which no other test counts work on.
fn own() -> &'static Flight {
    Box::leak(Box::default())
}

/// Asserts that a piece of work is in flight from its start until its last clone drops, the clone
/// a thread runs it with included, and that no work is in flight on a count with none started.
#[test]
fn work_is_in_flight_until_its_last_clone_drops() {
    let flight = own();
    assert!(!flight.any());
    let busy = Busy::on(flight);
    let on_thread = busy.clone();
    assert!(flight.any());
    drop(busy);
    assert!(flight.any(), "the thread's clone still counts it");
    let ran = std::thread::spawn(move || {
        let _running = on_thread.enter();
    });
    ran.join().unwrap();
    assert!(!flight.any());
}

/// Asserts that a thread that runs counted work and waits at a gate is not counted while it
/// waits, and is counted again once it passes it; that a wait at a gate on a thread that runs no
/// counted work changes no count; and that a gate that panics gives the count back too.
#[test]
fn a_thread_parked_at_a_gate_is_not_counted_while_it_waits() {
    let (flight, other) = (own(), own());
    let busy = Busy::on(flight);
    let (ask, asks) = mpsc::channel::<()>();
    let (tell, told) = mpsc::channel::<bool>();
    let ran = std::thread::spawn(move || {
        let _running = busy.enter();
        parked(|| {
            tell.send(true).unwrap();
            asks.recv().unwrap();
        });
        tell.send(false).unwrap();
        asks.recv().unwrap();
    });
    assert!(told.recv().unwrap());
    assert!(!flight.any(), "parked at the gate");
    ask.send(()).unwrap();
    assert!(!told.recv().unwrap());
    assert!(flight.any(), "past the gate");
    ask.send(()).unwrap();
    ran.join().unwrap();
    assert!(!flight.any());

    let _other = Busy::on(other);
    assert_eq!(parked(|| 7), 7);
    assert!(
        other.any(),
        "a thread that runs no counted work parks nothing"
    );

    let panics = Busy::on(flight);
    let after = std::thread::spawn(move || {
        let _running = panics.enter();
        let unwound = std::panic::catch_unwind(|| parked(|| panic!("at the gate")));
        assert!(unwound.is_err());
        flight.any()
    });
    assert!(
        after.join().unwrap(),
        "counted again after a gate that panicked"
    );
    assert!(!flight.any());
}

/// Asserts that the process's helpers count their work while it runs: a counted future while it
/// is awaited, and a blocking call and a thread of a test while they run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_helpers_count_their_work_on_the_process_while_it_runs() {
    assert!(counted(async { process().any() }).await);
    assert!(spawn_blocking(|| process().any()).await.unwrap());
    assert!(thread(|| process().any()).join().unwrap());
}
