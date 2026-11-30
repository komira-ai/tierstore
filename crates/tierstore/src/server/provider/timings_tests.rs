//! The clock of one preparation: each lap is the time since the last, sampled as it ends; a lap
//! to a time before the last is 0 and does not move the clock back; the whole is from the
//! preparation's start; the times of a preparation are dropped when it begins again; and the
//! times become the answer to `Mount`, the steps by name in order, none when there are none.

use tierstore_trees_api::provider::v1::{MountResponse, PrepareStep};

use super::timings::{Kept, Laps, Timings, keep, kept};
use crate::server::local_cache::PrepareStep as Step;
use crate::server::local_cache::testing::Rig;

/// Asserts each lap is the time since the last one (the first since the start), that a lap to a
/// time before the last is 0 and leaves the next lap measured from the latest time, and that the
/// whole is from the start to now, sampled once.
#[test]
fn each_lap_is_the_time_since_the_last_and_never_negative() {
    let rig = Rig::new("timings-laps");
    rig.clock.set(100);
    let mut laps = Laps::new(&rig.cache, 90);
    laps.lap(Step::Turn);
    rig.clock.advance(5);
    laps.lap(Step::Sidecar);
    laps.lap_at(Step::Parse, 50);
    rig.clock.advance(3);
    laps.lap(Step::Place);
    let timings = laps.placed();
    assert_eq!(
        timings,
        Timings {
            total_ms: 18,
            steps: vec![
                (Step::Turn, 10),
                (Step::Sidecar, 5),
                (Step::Parse, 0),
                (Step::Place, 3),
            ],
        }
    );
    let metricz = rig.cache.metrics();
    for line in [
        "tierstore_prepare_step_seconds_sum{step=\"turn\"} 0.01\n",
        "tierstore_prepare_step_seconds_sum{step=\"place\"} 0.003\n",
        "tierstore_prepare_step_seconds_count{step=\"parse\"} 1\n",
        "tierstore_prepare_seconds_sum 0.018\n",
        "tierstore_prepare_seconds_count 1\n",
    ] {
        assert!(metricz.contains(line), "{line} in {metricz}");
    }
}

/// Asserts that a whole whose start is after now (a clock stepped back) is 0.
#[test]
fn a_whole_over_a_clock_stepped_back_is_zero() {
    let rig = Rig::new("timings-back");
    rig.clock.set(10);
    let timings = Laps::new(&rig.cache, 20).placed();
    assert_eq!(timings, Timings::default());
}

/// Asserts the times kept for a source are what was put last: none, some, then none again, as a
/// preparation begun again drops the times of the one before.
#[test]
fn the_times_kept_are_the_last_put() {
    let held = Kept::default();
    assert_eq!(kept(&held), None);
    let timings = Timings {
        total_ms: 4,
        steps: vec![(Step::Turn, 4)],
    };
    keep(&held, Some(timings.clone()));
    assert_eq!(kept(&held), Some(timings));
    keep(&held, None);
    assert_eq!(kept(&held), None);
}

/// Asserts the answer to `Mount` carries the path, the whole and each step by its name, in order;
/// and that no times are the answer of a path alone, as before the times.
#[test]
fn the_times_are_the_answer_by_step_name_in_order() {
    let timings = Timings {
        total_ms: 30,
        steps: vec![
            (Step::Turn, 1),
            (Step::Sidecar, 2),
            (Step::List, 3),
            (Step::Parse, 4),
            (Step::Place, 5),
        ],
    };
    let step = |name: &str, ms| PrepareStep {
        name: name.to_owned(),
        ms,
    };
    assert_eq!(
        timings.answer("/run/tierstore/fs/x".to_owned()),
        MountResponse {
            path: "/run/tierstore/fs/x".to_owned(),
            prepare_ms: 30,
            prepare_steps: vec![
                step("turn", 1),
                step("sidecar", 2),
                step("list", 3),
                step("parse", 4),
                step("place", 5),
            ],
        }
    );
    assert_eq!(
        Timings::default().answer("/p".to_owned()),
        MountResponse {
            path: "/p".to_owned(),
            ..MountResponse::default()
        }
    );
}
