//! The step of the mount taken away while the node holds more than 10240 descriptors
//! (`descriptors.rs`) against the model of a Mac and its node: 0.3.230, whose watch could start no
//! command then, fails it and no step before it; and each other way the step cannot see the
//! descriptors held fails it with a line that says what; a check whose limit of descriptors leaves
//! no room for the connections skips it, by name, and goes on. A release that passes it is in
//! `check_tests.rs`.

use super::super::tests::{ALL, checked, failed, steps};
use super::*;
use crate::mac::model::{FDS, Model, POINT};

/// The name of the step.
const STEP: &str = "mount taken away while the node holds more than 10240 descriptors";

/// Asserts that 0.3.230's behaviour (the commands of its watch fail once it holds more than 10240
/// descriptors) passes every step before this one and fails this one, naming the mount that did
/// not come back and the `/readyz` that answered 200 meanwhile, as the farm's Macs lost their
/// mount for good; and that the connections were held once and let go.
#[test]
fn release_0_3_230_never_mounts_again_while_it_holds_more_than_10240_descriptors() {
    let mut mac = Model::release_0_3_230();
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    let at = ALL.iter().position(|step| step.ends_with(STEP)).unwrap();
    let mut expected: Vec<String> = ALL[..at].iter().map(|step| (*step).to_owned()).collect();
    expected.push(format!("FAIL {STEP}"));
    expected.push("LOG tierstore".to_owned());
    assert_eq!(steps(&lines), expected);
    assert_eq!(
        lines[at],
        format!(
            "FAIL {STEP}: tierstore's mount was not at {POINT} with /readyz 200 within 180s: nothing is mounted there, /readyz 200 ready read-only; /readyz answered 200 while it was not"
        )
    );
    assert_eq!(mac.holds, [HELD_CONNECTIONS]);
    assert_eq!(mac.held, 0);
}

/// Asserts that a release that passes the step held the connections once and let them go.
#[test]
fn the_connections_are_let_go_after_the_step() {
    let mut mac = Model::healthy();
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(mac.holds, [HELD_CONNECTIONS]);
    assert_eq!(mac.held, 0);
}

/// Asserts that the step fails, each with its exact line, when `/metricz` does not count more
/// than 10240 descriptors within its bound: it has no `process_open_fds` line, or the node did
/// not take the connections; and when the connections cannot be held. None is left held.
#[test]
fn the_step_fails_when_the_node_is_not_seen_to_hold_the_descriptors() {
    let mut mac = Model::healthy();
    mac.fds_shown = false;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL {STEP}: /metricz did not count more than 10240 descriptors of the node within 60s of 10400 connections to its S3 front: 200, process_open_fds no line"
        )
    );
    assert_eq!(mac.held, 0);
    let mut mac = Model::healthy();
    mac.held_uncounted = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL {STEP}: /metricz did not count more than 10240 descriptors of the node within 60s of 10400 connections to its S3 front: 200, process_open_fds {FDS}"
        )
    );
    let mut mac = Model::healthy();
    mac.hold_fails =
        Some("connection 1 of 10400 to 127.0.0.1:49152: Connection refused".to_owned());
    assert_eq!(
        failed(&mut mac),
        format!("FAIL {STEP}: connection 1 of 10400 to 127.0.0.1:49152: Connection refused")
    );
    assert_eq!(mac.held, 0);
}

/// The line of the step skipped by a check that may hold `most` descriptors.
fn skipped(most: u64) -> String {
    format!(
        "SKIP {STEP}: the check may hold {most} descriptors (its soft limit, raised as far as its hard limit lets it), fewer than the 20640 it needs to hold 10400 connections at numbers from 10240: a job of the farm's Macs is held to its share of the host's open-file table; the node's commands with no descriptor below 10240 free are tested on macOS by its test a_command_runs_while_no_descriptor_below_10240_is_free"
    )
}

/// Asserts that a check whose limit of descriptors is a farm Mac job's share (2457) skips the step
/// with its exact line, holds no connection, and runs every other step, in order, and passes.
#[test]
fn the_step_is_skipped_by_name_where_the_checks_limit_leaves_no_room_for_the_connections() {
    let mut mac = Model::healthy();
    mac.descriptors = Some(2457);
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    let expected: Vec<String> = ALL
        .iter()
        .map(|step| {
            if step.ends_with(STEP) {
                format!("SKIP {STEP}")
            } else {
                (*step).to_owned()
            }
        })
        .collect();
    assert_eq!(steps(&lines), expected);
    let at = ALL.iter().position(|step| step.ends_with(STEP)).unwrap();
    assert_eq!(lines[at], skipped(2457));
    assert!(mac.holds.is_empty(), "{:?}", mac.holds);
    assert_eq!(mac.held, 0);
}

/// Asserts the edge of the room: a limit one short of 20640 (10240 and the 10400 connections)
/// skips the step; a limit of exactly 20640, and no limit, run it, holding the connections once.
#[test]
fn the_step_runs_from_a_limit_of_20640_and_with_no_limit() {
    let mut mac = Model::healthy();
    mac.descriptors = Some(HELD_NEEDS - 1);
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert!(lines.contains(&skipped(20639)), "{lines:#?}");
    assert!(mac.holds.is_empty());
    for most in [Some(HELD_NEEDS), None] {
        let mut mac = Model::healthy();
        mac.descriptors = most;
        let (passed, lines) = checked(&mut mac);
        assert!(passed, "{most:?}: {lines:#?}");
        assert_eq!(steps(&lines), ALL, "{most:?}");
        assert_eq!(mac.holds, [HELD_CONNECTIONS], "{most:?}");
        assert_eq!(mac.held, 0);
    }
}

/// Asserts that 0.3.230 still fails the step on a check whose limit is exactly 20640: the room
/// that runs the step runs it in full.
#[test]
fn release_0_3_230_fails_the_step_at_the_edge_of_the_room() {
    let mut mac = Model::release_0_3_230();
    mac.descriptors = Some(HELD_NEEDS);
    assert!(failed(&mut mac).starts_with(&format!("FAIL {STEP}: ")));
}

/// Asserts the count of descriptors read from `/metricz`: the value of the line named
/// `process_open_fds`, not of a line whose name only begins so; none without the line, or with
/// a value that is not a count.
#[test]
fn the_count_of_descriptors_is_the_value_of_its_line() {
    assert_eq!(
        open_fds("# TYPE process_open_fds gauge\nprocess_open_fds 12500\n"),
        Some(12_500)
    );
    assert_eq!(
        open_fds("process_open_fds_max 3\nprocess_open_fds 7"),
        Some(7)
    );
    assert_eq!(open_fds("tierstore_config_info 1\n"), None);
    assert_eq!(open_fds("process_open_fds many\n"), None);
    assert_eq!(open_fds(""), None);
}
