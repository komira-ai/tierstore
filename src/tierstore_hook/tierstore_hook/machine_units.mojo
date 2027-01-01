# =============================================================================
# machine_units.mojo: the units of the two instances of a template
# (`tierstore@` or `tierstore-fs@`), through `systemctl` (the Rust release's
# crates/tierstore/src/server/update_hook/machine/units.rs, and `checked` and
# `failed_run` of runner.rs).
#
# A unit whose `ConditionPathExists=` fails (the template of an earlier release,
# or the second unit's) is skipped by `systemctl start`: systemd.unit(5) says a
# failing condition leaves the unit out of the `failed` state and the start
# "(mostly silently) skipped". The manual does not state `systemctl`'s exit
# status for that case; it is 0 on the systemd versions this was written
# against, and an exit that is not 0 is reported as a failure here like any
# other.
#
# Every call is an argument vector run through a `Runner`, with the time limit
# of its kind: a stop (which waits for the drain), a start, and a look at the
# state. A function raises the `Done` of a `PortError` of kind `UNITS`.
# =============================================================================

from std.collections import Optional

from tierstore_config.units import quoted

from .ports import Family, Instance, PortError, PortKind, UnitState
from .report import Done
from .runner import Call, Output, RunFailed, Runner

comptime SYSTEMCTL_PROGRAM = "/usr/bin/systemctl"
"""Where the Debian and Ubuntu package puts `systemctl`."""
comptime START_TIMEOUT_MS = 120000
"""The longest the hook waits for `systemctl start`, which returns once the
instance said `READY=1` (the unit is `Type=notify`). A start still `activating`
then goes on and is a start begun (`start`): the steps that wait for the release
to serve look at it for up to `READY_ATTEMPTS` looks, which bound the start
itself."""
comptime STOP_TIMEOUT_MS = 1000000
"""The longest `systemctl stop` may run: it returns when the drain is over."""
comptime SHOW_TIMEOUT_MS = 10000
"""The longest `systemctl show` may run."""


struct UnitTimes(Copyable, Movable):
    """The time limits of the calls of `systemctl`, in milliseconds."""

    var start_ms: Int
    var stop_ms: Int
    var show_ms: Int

    def __init__(out self, start_ms: Int, stop_ms: Int, show_ms: Int):
        self.start_ms = start_ms
        self.stop_ms = stop_ms
        self.show_ms = show_ms

    @staticmethod
    def system() -> UnitTimes:
        """The limits of the Rust release: 120 s, 1000 s and 10 s."""
        return UnitTimes(START_TIMEOUT_MS, STOP_TIMEOUT_MS, SHOW_TIMEOUT_MS)


def failure(kind: PortKind, message: String) -> Done:
    """The `Done` of a failure of the port `kind`."""
    return PortError.failed(kind, message).done()


def failed_run(call: Call, why: RunFailed, kind: PortKind) -> Done:
    """The failure of the port `kind` for `call`, which did not run to its end
    for `why`."""
    return failure(kind, String(call.describe(), ": ", why))


def run[R: Runner](mut runner: R, call: Call, kind: PortKind) raises Done -> Output:
    """Runs `call`, and says of a failure to run which port asked."""
    try:
        return runner.run(call)
    except why:
        raise failed_run(call, why, kind)


def checked(var output: Output, call: Call, kind: PortKind) raises Done -> Output:
    """`output` itself when the program exited 0, and otherwise the failure
    that says how it did not."""
    var how = String()
    if output.code:
        if output.code.value() == 0:
            return output^
        how = String("exited ", output.code.value())
    else:
        how = "ended by a signal"
    raise failure(kind, String(call.describe(), ": ", how, ": ", output.stderr_text()))


def _call(program: String, words: List[String], timeout_ms: Int) -> Call:
    return Call(program, words, timeout_ms)


def _show(property: String, unit: String) -> List[String]:
    var words: List[String] = ["show", String("--property=", property), "--value", "--", unit]
    return words^


def state_of(text: String) -> Optional[UnitState]:
    """The state `systemctl show --property=ActiveState --value` printed, or
    none for a word that is none of the states."""
    var word = String(text.strip())
    if word == "active" or word == "reloading":
        return Optional(UnitState.ACTIVE)
    if word == "activating":
        return Optional(UnitState.ACTIVATING)
    if word == "deactivating":
        return Optional(UnitState.DEACTIVATING)
    if word == "inactive":
        return Optional(UnitState.INACTIVE)
    if word == "failed":
        return Optional(UnitState.FAILED)
    return None


def _starting(sub_state: String) -> Bool:
    """Whether the `SubState` of a service is one of a start going on or done:
    its `ExecStartPre=` or `ExecStart=` runs and the process has not said
    `READY=1` yet (`start-pre`, `start`, `start-post`), or it has
    (`running`)."""
    return sub_state == "running" or sub_state == "start" or sub_state == "start-post" or sub_state == "start-pre"


def sub_state[R: Runner](
    mut runner: R, program: String, family: Family, instance: Instance, times: UnitTimes
) raises Done -> String:
    """The unit's `SubState` (`systemctl show --property=SubState --value`),
    within the time limit of a look at the state."""
    var call = _call(program, _show("SubState", family.unit(instance)), times.show_ms)
    var output = checked(run(runner, call, PortKind.UNITS), call, PortKind.UNITS)
    return String(output.stdout.strip())


def start[R: Runner](
    mut runner: R, program: String, family: Family, instance: Instance, times: UnitTimes
) raises Done:
    """`systemctl start`, which returns once the unit's start is done: for the
    `Type=notify` instances of `tierstore@.service`, once the process said
    `READY=1`, after its cache is open and its mount and fronts serve, which may
    take longer than the start limit. A start whose `systemctl` is still waiting
    then, with the unit still starting (its `SubState` one of `start-pre`,
    `start`, `start-post` and `running`), goes on in systemd (the killed client
    does not cancel the job) and is a start begun: the steps that wait for the
    instance to serve look at it within their own bound. Any other state past
    the time is a failure: one waiting to be started again after a failed start
    (`auto-restart`, which is `activating` too) among them."""
    var words: List[String] = ["start", "--", family.unit(instance)]
    var call = _call(program, words, times.start_ms)
    var output = Optional[Output]()
    var timed_out = False
    var failed = Optional[RunFailed]()
    try:
        output = Optional(runner.run(call))
    except why:
        timed_out = why.timed_out
        failed = Optional(why.copy())
    if failed:
        if timed_out and _starting(sub_state(runner, program, family, instance, times)):
            return
        raise failed_run(call, failed.value(), PortKind.UNITS)
    _ = checked(output.take(), call, PortKind.UNITS)


def stop[R: Runner](
    mut runner: R, program: String, family: Family, instance: Instance, times: UnitTimes
) raises Done:
    """`systemctl stop`, which returns when the unit's process has exited (the
    drain included), within the stop limit."""
    var words: List[String] = ["stop", "--", family.unit(instance)]
    var call = _call(program, words, times.stop_ms)
    _ = checked(run(runner, call, PortKind.UNITS), call, PortKind.UNITS)


def state[R: Runner](
    mut runner: R, program: String, family: Family, instance: Instance, times: UnitTimes
) raises Done -> UnitState:
    """What systemd says of the unit: `systemctl show --property=ActiveState
    --value`. A word that is none of the states is a failure that names it."""
    var call = _call(program, _show("ActiveState", family.unit(instance)), times.show_ms)
    var output = checked(run(runner, call, PortKind.UNITS), call, PortKind.UNITS)
    var found = state_of(output.stdout)
    if not found:
        raise failure(
            PortKind.UNITS,
            String(call.describe(), ": unknown ActiveState ", quoted(String(output.stdout.strip()))),
        )
    return found.value()
