# =============================================================================
# test_machine_units.mojo: the units of the real machine's ports: the commands
# `Machine` runs through `systemctl` (their exact argument vectors and time
# limits), the parse of what `systemctl show` says into a `UnitState`, the Rust
# rule for a start that times out, and the failure messages (the Rust release's
# machine/units.rs and its tests).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.ports import Instance, PortKind, UnitState
from tierstore_hook.report import Done, Reason
from tierstore_hook.testing_runner import scratch_machine, scratch_root

comptime _CTL = "/usr/bin/systemctl"
comptime _A = "tierstore@a.service"


def test_a_start_runs_systemctl_start_with_the_start_limit() raises:
    """`start` runs `systemctl start -- tierstore@a.service` and nothing else,
    with a limit of 120 s. Catches: a start through a shell, a unit named as an
    option, or the limit of a look at the state."""
    var machine = scratch_machine(scratch_root("units_start"))
    machine.runner.ends(String(_CTL, " start"), 0)
    machine.start(Instance.A)
    assert_equal(len(machine.runner.calls), 1)
    assert_equal(machine.runner.lines()[0], String(_CTL, " start -- ", _A))
    assert_equal(machine.runner.calls[0].timeout_ms, 120000)


def test_a_stop_runs_systemctl_stop_with_the_stop_limit() raises:
    """`stop` runs `systemctl stop -- tierstore@b.service` with a limit of
    1000 s (the drain). Catches: a stop that is killed before the drain ends."""
    var machine = scratch_machine(scratch_root("units_stop"))
    machine.runner.ends(String(_CTL, " stop"), 0)
    machine.stop(Instance.B)
    assert_equal(machine.runner.lines()[0], String(_CTL, " stop -- tierstore@b.service"))
    assert_equal(machine.runner.calls[0].timeout_ms, 1000000)


def test_state_reads_active_state_into_a_unit_state() raises:
    """Each word of `ActiveState` is its `UnitState` (`reloading` is active);
    the call is `show --property=ActiveState --value -- <unit>` within 10 s.
    Catches: a word read as another state, or the wrong property asked."""
    var words: List[String] = ["active", "reloading", "activating", "deactivating", "inactive", "failed"]
    var states = [
        UnitState.ACTIVE,
        UnitState.ACTIVE,
        UnitState.ACTIVATING,
        UnitState.DEACTIVATING,
        UnitState.INACTIVE,
        UnitState.FAILED,
    ]
    for i in range(len(words)):
        var machine = scratch_machine(scratch_root("units_state"))
        machine.runner.ends(String(_CTL, " show"), 0, String(words[i], "\n"))
        assert_equal(machine.state(Instance.A), states[i], words[i])
        assert_equal(
            machine.runner.lines()[0],
            String(_CTL, " show --property=ActiveState --value -- ", _A),
        )
        assert_equal(machine.runner.calls[0].timeout_ms, 10000)


def test_state_of_a_word_that_is_no_state_is_a_failure_naming_it() raises:
    """A word that is none of the states fails with a `units` failure that
    quotes the word. Catches: an unknown state taken for a state."""
    var machine = scratch_machine(scratch_root("units_unknown"))
    machine.runner.ends(String(_CTL, " show"), 0, "maintenance\n")
    var raised = False
    try:
        _ = machine.state(Instance.A)
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String("units: ", _CTL, " show --property=ActiveState --value -- ", _A, ': unknown ActiveState "maintenance"'),
        )
        assert_true(done.report.reason.value() == Reason.UNIT_FAILED)
    assert_true(raised)


def test_the_second_template_is_only_looked_at() raises:
    """`fs_state` asks about `tierstore-fs@a.service`; the machine has no
    start or stop of it. Catches: a look at the wrong template."""
    var machine = scratch_machine(scratch_root("units_fs"))
    machine.runner.ends(String(_CTL, " show"), 0, "inactive\n")
    assert_equal(machine.fs_state(Instance.A), UnitState.INACTIVE)
    assert_equal(
        machine.runner.lines()[0],
        String(_CTL, " show --property=ActiveState --value -- tierstore-fs@a.service"),
    )


def test_a_status_that_is_not_zero_is_a_failure_with_the_start_of_stderr() raises:
    """`systemctl stop` that exits 5 fails with the command, the status and
    stderr. Catches: a failed stop taken for a stop."""
    var machine = scratch_machine(scratch_root("units_exit"))
    machine.runner.ends(String(_CTL, " stop"), 5, "", "  Unit not loaded.\n")
    var raised = False
    try:
        machine.stop(Instance.A)
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String("units: ", _CTL, " stop -- ", _A, ": exited 5: Unit not loaded."),
        )
    assert_true(raised)


def test_a_program_that_cannot_run_and_one_ended_by_a_signal_are_failures() raises:
    """A `systemctl` that cannot be started, and one ended by a signal, each
    fail with their words. Catches: either taken for a success."""
    var machine = scratch_machine(scratch_root("units_signal"))
    machine.runner.cannot_run(String(_CTL, " start"))
    machine.runner.ends_by_signal(String(_CTL, " stop"))
    var gone = False
    try:
        machine.start(Instance.A)
    except done:
        gone = True
        assert_equal(
            done.detail_text(),
            String("units: ", _CTL, " start -- ", _A, ": cannot run: ", _CTL, ": errno 2"),
        )
    assert_true(gone)
    var killed = False
    try:
        machine.stop(Instance.A)
    except done:
        killed = True
        assert_equal(
            done.detail_text(),
            String("units: ", _CTL, " stop -- ", _A, ": ended by a signal: "),
        )
    assert_true(killed)


def test_a_start_that_times_out_while_the_unit_is_starting_or_running_is_a_start_begun() raises:
    """When `systemctl start` is still waiting at its limit and the unit's
    `SubState` is `start-pre`, `start`, `start-post` or `running`, the start
    goes on in systemd and `start` succeeds; the look is `show
    --property=SubState --value`. Catches: a slow start of a `Type=notify`
    unit reported as failed."""
    var subs: List[String] = ["start-pre", "start", "start-post", "running"]
    for sub in subs:
        var machine = scratch_machine(scratch_root("units_slow"))
        machine.runner.never_ends(String(_CTL, " start"))
        machine.runner.ends(String(_CTL, " show"), 0, String(sub, "\n"))
        machine.start(Instance.B)
        assert_equal(len(machine.runner.calls), 2, sub)
        assert_equal(
            machine.runner.lines()[1],
            String(_CTL, " show --property=SubState --value -- tierstore@b.service"),
        )
        assert_equal(machine.runner.calls[1].timeout_ms, 10000)


def test_a_start_that_times_out_in_any_other_state_is_a_failure() raises:
    """A start past its limit with the unit `auto-restart` (waiting to be
    started again after a failed start) fails with the timeout. Catches: a
    unit that keeps failing taken for one that is starting."""
    var machine = scratch_machine(scratch_root("units_restart"))
    machine.runner.never_ends(String(_CTL, " start"))
    machine.runner.ends(String(_CTL, " show"), 0, "auto-restart\n")
    var raised = False
    try:
        machine.start(Instance.A)
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String("units: ", _CTL, " start -- ", _A, ": no end after 120s, killed"),
        )
    assert_true(raised)


def test_a_start_that_times_out_and_whose_look_fails_reports_the_look() raises:
    """When the look at the `SubState` itself fails, that failure is the
    start's. Catches: a timeout reported when the state could not be told."""
    var machine = scratch_machine(scratch_root("units_look"))
    machine.runner.never_ends(String(_CTL, " start"))
    machine.runner.ends(String(_CTL, " show"), 1, "", "no such unit")
    var raised = False
    try:
        machine.start(Instance.A)
    except done:
        raised = True
        assert_true(done.detail_text().startswith(String("units: ", _CTL, " show --property=SubState")))
        assert_true(done.detail_text().endswith("exited 1: no such unit"))
    assert_true(raised)


def main() raises:
    test_a_start_runs_systemctl_start_with_the_start_limit()
    test_a_stop_runs_systemctl_stop_with_the_stop_limit()
    test_state_reads_active_state_into_a_unit_state()
    test_state_of_a_word_that_is_no_state_is_a_failure_naming_it()
    test_the_second_template_is_only_looked_at()
    test_a_status_that_is_not_zero_is_a_failure_with_the_start_of_stderr()
    test_a_program_that_cannot_run_and_one_ended_by_a_signal_are_failures()
    test_a_start_that_times_out_while_the_unit_is_starting_or_running_is_a_start_begun()
    test_a_start_that_times_out_in_any_other_state_is_a_failure()
    test_a_start_that_times_out_and_whose_look_fails_reports_the_look()
