//! The times of the steps of a start.

use std::sync::Arc;

use super::StartTimes;
use crate::TestClock;

/// Asserts that each step is timed from the end of the one before (the first from the beginning of
/// the start), and that the time to ready is the whole time since the start began, steps or no.
#[test]
fn each_step_is_timed_from_the_one_before_and_ready_from_the_beginning() {
    let clock = Arc::new(TestClock::new());
    let times = StartTimes::new(clock.clone());
    clock.advance(40);
    times.done("opening the local cache");
    clock.advance(2);
    times.done("reading the trees");
    clock.advance(5);
    assert_eq!(times.ready(), 47);
    let steps = times.steps.lock().unwrap();
    assert_eq!(
        steps.1,
        vec![("opening the local cache", 40), ("reading the trees", 2)]
    );
    assert_eq!(steps.0, 42);
    let none = StartTimes::new(clock.clone());
    clock.advance(3);
    assert_eq!(none.ready(), 3);
}
