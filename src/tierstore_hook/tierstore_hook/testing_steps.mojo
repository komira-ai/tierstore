# =============================================================================
# testing_steps.mojo: the fake's model of `cutover` and `verify`, for setting
# up a test. The Rust release's steps are
# crates/tierstore/src/server/update_hook/systemd/cutover.rs and verify.rs;
# this release of the Mojo hook has neither step, so the fake models what each
# does when it succeeds, over the same ports (and so the same log lines), and
# `drive` of `testing.mojo` uses them.
#
# These are not the hook. They check none of the refusals of the Rust steps
# (out of order, deferrals); they do what a step that succeeds does.
# =============================================================================

from std.collections import Optional

from .args import Step
from .look import observed, serves, writable
from .params import Params
from .ports import SystemdPorts, UnitState
from .record import Marker, Mode, Record, RecordError
from .report import Done, Reason


def _unit(instance_letter: String) -> String:
    """The unit's name as the details spell it."""
    return String("tierstore@", instance_letter)


def _read[P: SystemdPorts](mut ports: P) raises Done -> Record:
    """The record on disk, loaded through the port; a missing or unreadable
    record is a failure."""
    var bytes = ports.load()
    if not bytes:
        raise Done.fail(Reason.STATE_INVALID, "the fake has no record to step from")
    try:
        return Record.decode(Span(bytes.value()))
    except e:
        raise e.done()


def _cutover[P: SystemdPorts](mut ports: P, params: Params) raises Done:
    """The calls of a `cutover` that succeeds: the staged binary goes in
    place, the live instance stops (a restart), the marker of `next` is laid,
    `next` starts and is waited for, and `swapped` is saved."""
    var record = _read(ports)
    if not record.next:
        raise Done.fail(
            Reason.STATE_INVALID,
            "the record of the update in flight names no instance to start",
        )
    var next = record.next.value()
    var swapped = record.has(Marker.SWAPPED)
    ports.install_binary(params.staged_release)
    if record.live:
        var handover = False
        if record.mode:
            handover = record.mode.value() == Mode.HANDOVER
        if not handover:
            ports.stop(record.live.value())
    ports.set_marker(next)
    ports.start(next)
    _ = serves(ports, params.target_version, Optional[String]())
    if not swapped:
        ports.save(Span(record.with_marker(Marker.SWAPPED).encode()))


def _verify[P: SystemdPorts](mut ports: P, params: Params) raises Done:
    """The calls of a `verify` that succeeds: `next` is looked at and must be
    active, the target version is observed as the cache's writer, and
    `verified` is saved."""
    var record = _read(ports)
    if not record.next:
        raise Done.fail(
            Reason.STATE_INVALID,
            "the record of the update in flight names no instance to start",
        )
    var next = record.next.value()
    var state = ports.state(next)
    var name = _unit(next.letter())
    if state != UnitState.ACTIVE:
        raise Done.fail(Reason.NOT_READY, String(name, " is ", state.debug_name(), ", not active"))
    var seen = observed(ports, params.target_version, Optional[String]())
    _ = writable(seen, name, params.verify_retry_secs)
    if not record.has(Marker.VERIFIED):
        ports.save(Span(record.with_marker(Marker.VERIFIED).encode()))


def _locked[P: SystemdPorts](mut ports: P, params: Params, step: Step) raises Done:
    """Runs the model of `step` with the state directory's lock held, as a
    step of the hook holds it; the lock is let go on a failure too."""
    ports.lock()
    try:
        if step == Step.CUTOVER:
            _cutover(ports, params)
        else:
            _verify(ports, params)
    except done:
        ports.unlock()
        raise done^
    ports.unlock()


def model_step[P: SystemdPorts](mut ports: P, params: Params, step: Step) raises:
    """Applies the fake's model of `cutover` or `verify` (`step` says which)
    to `ports`: what the Rust step does when it succeeds. A failure of any
    port call raises an `Error` that names the step and says why."""
    try:
        _locked(ports, params, step)
    except done:
        raise Error(String("the fake's model of ", step.name(), " failed: ", done))
