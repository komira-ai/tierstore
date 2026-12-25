//! `systemctl` through a recording runner.

use std::time::Duration;

use super::super::ports::{Family, Instance, PortError, PortKind, UnitState, Units};
use super::testing::{FakeRunner, exit, signalled};
use super::{Call, RunError, SystemdUnits};

const START: Duration = Duration::from_secs(11);
const STOP: Duration = Duration::from_secs(22);
const SHOW: Duration = Duration::from_secs(33);

fn units(runner: &FakeRunner) -> SystemdUnits<'_> {
    SystemdUnits::new(runner, START, STOP, SHOW)
}

fn message(error: PortError) -> String {
    match error {
        PortError::Failed {
            kind: PortKind::Units,
            message,
        } => message,
        other => panic!("not a units failure: {other:?}"),
    }
}

/// Asserts the argument vectors, and that a start is given the start time limit, a stop the
/// stop's (the drain makes it long) and a look at the state the short one of `show`.
#[test]
fn start_stop_and_state_run_systemctl_with_their_own_time_limits() {
    let runner = FakeRunner::replying(vec![
        exit(0, "", ""),
        exit(0, "", ""),
        exit(0, "active\n", ""),
    ]);
    units(&runner).start(Instance::B).unwrap();
    units(&runner).stop(Instance::A).unwrap();
    units(&runner).state(Instance::A).unwrap();
    assert_eq!(
        runner.calls(),
        vec![
            Call::new(
                "/usr/bin/systemctl",
                &["start", "--", "tierstore@b.service"],
                START
            ),
            Call::new(
                "/usr/bin/systemctl",
                &["stop", "--", "tierstore@a.service"],
                STOP
            ),
            Call::new(
                "/usr/bin/systemctl",
                &[
                    "show",
                    "--property=ActiveState",
                    "--value",
                    "--",
                    "tierstore@a.service"
                ],
                SHOW
            ),
        ]
    );
}

/// Asserts that a start that exits 0 is Ok whatever the unit did with its condition: a unit
/// whose `ConditionPathExists=` fails is skipped by systemd and `systemctl start` exits 0, so
/// the port reports no error and the step finds the unit inactive by looking.
#[test]
fn a_start_that_exits_zero_is_ok_even_if_the_condition_skipped_the_unit() {
    let runner = FakeRunner::replying(vec![exit(0, "", "")]);
    assert!(units(&runner).start(Instance::A).is_ok());
}

/// Asserts that a non-zero exit of a start and of a stop are failures of the units port that
/// carry the command and the program's words, and so is a signal.
#[test]
fn a_non_zero_exit_is_a_failure() {
    let runner = FakeRunner::replying(vec![
        exit(1, "", "Job for tierstore@b.service failed.\n"),
        exit(5, "", "Unit x not loaded.\n"),
        signalled(),
    ]);
    let text = message(units(&runner).start(Instance::B).unwrap_err());
    assert_eq!(
        text,
        "/usr/bin/systemctl start -- tierstore@b.service: exited 1: Job for tierstore@b.service failed."
    );
    let text = message(units(&runner).stop(Instance::A).unwrap_err());
    assert_eq!(
        text,
        "/usr/bin/systemctl stop -- tierstore@a.service: exited 5: Unit x not loaded."
    );
    let text = message(units(&runner).state(Instance::A).unwrap_err());
    assert_eq!(
        text,
        "/usr/bin/systemctl show --property=ActiveState --value -- tierstore@a.service: ended by a signal: "
    );
}

/// Asserts that a timeout of the stop is a failure, and so is a timeout of a start that leaves the
/// unit waiting to be started again after a failed start (`auto-restart`, which is `activating`),
/// failed, dead or stopping, or whose state cannot be read: each with the words of the command
/// that ended it.
#[test]
fn a_timeout_is_a_failure() {
    let runner = FakeRunner::replying(vec![
        Err(RunError::Timeout(STOP)),
        Err(RunError::Timeout(START)),
        exit(0, "auto-restart\n", ""),
        Err(RunError::Timeout(START)),
        exit(0, "failed\n", ""),
        Err(RunError::Timeout(START)),
        exit(0, "dead\n", ""),
        Err(RunError::Timeout(START)),
        exit(0, "stop-sigterm\n", ""),
        Err(RunError::Timeout(START)),
        exit(1, "", "Failed to connect to bus\n"),
    ]);
    let text = message(units(&runner).stop(Instance::A).unwrap_err());
    assert_eq!(
        text,
        "/usr/bin/systemctl stop -- tierstore@a.service: no end after 22s, killed"
    );
    for _ in ["auto-restart", "failed", "dead", "stop-sigterm"] {
        let text = message(units(&runner).start(Instance::A).unwrap_err());
        assert_eq!(
            text,
            "/usr/bin/systemctl start -- tierstore@a.service: no end after 11s, killed"
        );
    }
    let text = message(units(&runner).start(Instance::A).unwrap_err());
    assert_eq!(
        text,
        "/usr/bin/systemctl show --property=SubState --value -- tierstore@a.service: exited 1: \
         Failed to connect to bus"
    );
}

/// Asserts that a start whose `systemctl` runs out of time while the unit is still starting is a
/// start begun, not a failure: a `Type=notify` instance is in `start` until it says `READY=1`,
/// once its cache is open (which took minutes on a slow node), and the job goes on in systemd when
/// the client is killed; and so is one in its `ExecStartPre=` or `ExecStartPost=` steps, and one
/// `running` by the look, having said it just then. The unit's sub-state is looked at once after
/// the start, with the short time limit of `show`.
/// Catches a hook whose update fails, and is rolled back, on every node whose instance takes
/// longer to serve than the start's time limit.
#[test]
fn a_start_cut_off_while_the_unit_is_activating_is_a_start_begun() {
    let begun = ["start", "start-pre", "start-post", "running"];
    let runner = FakeRunner::replying(
        begun
            .iter()
            .flat_map(|state| {
                [
                    Err(RunError::Timeout(START)),
                    exit(0, &format!("{state}\n"), ""),
                ]
            })
            .collect(),
    );
    for state in begun {
        assert!(units(&runner).start(Instance::B).is_ok(), "{state}");
    }
    let start = Call::new(
        "/usr/bin/systemctl",
        &["start", "--", "tierstore@b.service"],
        START,
    );
    let show = Call::new(
        "/usr/bin/systemctl",
        &[
            "show",
            "--property=SubState",
            "--value",
            "--",
            "tierstore@b.service",
        ],
        SHOW,
    );
    let calls: Vec<Call> = begun
        .iter()
        .flat_map(|_| [start.clone(), show.clone()])
        .collect();
    assert_eq!(runner.calls(), calls);
}

/// Asserts that every `ActiveState` word systemd has is read as its state: `active` and
/// `reloading` as active, and the rest as themselves, with the line break trimmed.
#[test]
fn every_active_state_is_read() {
    let words = [
        ("active\n", UnitState::Active),
        ("reloading\n", UnitState::Active),
        ("activating\n", UnitState::Activating),
        ("deactivating\n", UnitState::Deactivating),
        ("inactive\n", UnitState::Inactive),
        ("failed\n", UnitState::Failed),
    ];
    let runner = FakeRunner::replying(words.iter().map(|(text, _)| exit(0, text, "")).collect());
    for (_, want) in words {
        assert_eq!(units(&runner).state(Instance::B).unwrap(), want);
    }
}

/// Asserts that a word that is no state, and an empty answer, are failures that name the word
/// and not a guess.
#[test]
fn an_unknown_active_state_is_a_failure() {
    let runner = FakeRunner::replying(vec![exit(0, "maintenance\n", ""), exit(0, "", "")]);
    let text = message(units(&runner).state(Instance::A).unwrap_err());
    assert!(
        text.ends_with("unknown ActiveState \"maintenance\""),
        "{text}"
    );
    let text = message(units(&runner).state(Instance::A).unwrap_err());
    assert!(text.ends_with("unknown ActiveState \"\""), "{text}");
}

/// Asserts that the program can be named by the caller.
#[test]
fn the_program_can_be_named() {
    let runner = FakeRunner::replying(vec![exit(0, "", "")]);
    units(&runner)
        .with_program("/opt/systemctl")
        .start(Instance::A)
        .unwrap();
    assert_eq!(runner.calls()[0].program, "/opt/systemctl");
}

/// Asserts that the guard is reloaded (or started) through `systemctl reload-or-restart` with
/// the start's time limit when its file is there, that nothing runs without the file, and that
/// a failed reload is a units failure.
#[test]
fn the_guard_reloads_only_with_its_file() {
    use super::super::ports::Guard;
    use super::GuardUnit;
    let (_dir, root) = super::testing::scratch("guard-unit");
    let file = root.join("guard.nft");
    let runner = FakeRunner::replying(vec![exit(0, "", ""), exit(1, "", "failed")]);
    let systemd = units(&runner);
    let guard = GuardUnit::new(&systemd, "tierstore-guard.service", file.clone());
    guard.reload().unwrap();
    assert!(runner.calls().is_empty());
    std::fs::write(&file, "table inet tierstore_guard\n").unwrap();
    guard.reload().unwrap();
    assert_eq!(
        runner.calls(),
        vec![Call::new(
            super::SYSTEMCTL_PROGRAM,
            &["reload-or-restart", "--", "tierstore-guard.service"],
            START
        )]
    );
    let text = message(guard.reload().unwrap_err());
    assert!(text.contains("failed"), "{text}");
}

/// Asserts that a guard file that cannot be looked at for another reason than its absence (a
/// path under a regular file) is not taken for an absent one: the reload runs, and systemd says
/// what is wrong.
#[test]
fn a_guard_file_that_cannot_be_looked_at_is_reloaded_not_skipped() {
    use super::super::ports::Guard;
    use super::GuardUnit;
    let (_dir, root) = super::testing::scratch("guard-unit-not-dir");
    let file = root.join("plain");
    std::fs::write(&file, "").unwrap();
    let runner = FakeRunner::replying(vec![exit(0, "", "")]);
    let systemd = units(&runner);
    GuardUnit::new(&systemd, "tierstore-guard.service", file.join("guard.nft"))
        .reload()
        .unwrap();
    assert_eq!(runner.calls().len(), 1);
}

/// Asserts that units of the fs family run the same three `systemctl` calls on
/// `tierstore-fs@<letter>.service`, with the same time limits and the same reading of the state,
/// and that the default family is the store's. Catches an fs instance that is started under the
/// name of a store instance.
#[test]
fn the_fs_family_names_the_fs_template() {
    let runner = FakeRunner::replying(vec![
        exit(0, "", ""),
        exit(0, "", ""),
        exit(0, "activating\n", ""),
    ]);
    let fs = units(&runner).of(Family::Fs);
    fs.start(Instance::B).unwrap();
    fs.stop(Instance::A).unwrap();
    assert_eq!(fs.state(Instance::A).unwrap(), UnitState::Activating);
    assert_eq!(
        runner.calls(),
        vec![
            Call::new(
                "/usr/bin/systemctl",
                &["start", "--", "tierstore-fs@b.service"],
                START
            ),
            Call::new(
                "/usr/bin/systemctl",
                &["stop", "--", "tierstore-fs@a.service"],
                STOP
            ),
            Call::new(
                "/usr/bin/systemctl",
                &[
                    "show",
                    "--property=ActiveState",
                    "--value",
                    "--",
                    "tierstore-fs@a.service"
                ],
                SHOW
            ),
        ]
    );
    assert_eq!(Family::Store.unit(Instance::B), "tierstore@b.service");
    assert_eq!(Family::Fs.unit(Instance::B), "tierstore-fs@b.service");
}
