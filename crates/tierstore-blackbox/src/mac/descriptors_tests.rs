//! The step of the mount taken away while the node holds more than 10240 descriptors
//! (`descriptors.rs`) against the model of a Mac and its node: 0.3.230, whose watch could start no
//! command then, fails it and no step before it; and each other way the step cannot see the
//! descriptors held fails it with a line that says what. A release that passes it is in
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
