# =============================================================================
# systemd_rollback.mojo: `rollback` of the systemd arm: puts the previous
# release back, before the commit. hostkeeper has moved `current` back to it
# already; the hook puts its binary back where the units run it, so an
# instance that starts runs it.
#
# Ports `systemd/rollback.rs` of the Rust release
# (crates/tierstore/src/server/update_hook/systemd/rollback.rs).
# =============================================================================

from std.collections import Optional

from .look import observed, serves
from .old_layout import refuse_record
from .params import Params
from .ports import Instance, SystemdPorts
from .record import Mode, Record
from .report import Done, Reason
from .systemd_base import DRAIN_RETRY_SECS, Flags, next_of, save, unit_name


def rollback[P: SystemdPorts](
    mut ports: P, mut flags: Flags, params: Params, record: Record
) raises Done -> Done:
    """The `rollback` step: brings the previous release back on the instance
    that served it, and records nothing in flight."""
    if record.committed():
        raise Done.fail(Reason.COMMITTED, "cleanup has begun: nothing can be rolled back")
    if not record.updating:
        return Done.ok("nothing to roll back: no update is in flight")
    # The way back of an update that moved the fs process is not this
    # release's: it has no step for that process.
    refuse_record(record)
    var next = next_of(record)
    if not record.from_release:
        return _first_install(ports, flags, record, next)
    if not params.previous:
        raise Done.fail(
            Reason.BAD_PARAMS,
            "the update on record follows a release, and the params name none",
        )
    ref previous = params.previous.value()
    var back = next.other()
    if record.live:
        back = record.live.value()
    var version = previous.version.copy()
    # Before any start: the instance that comes back runs the previous
    # release's binary. The new instance, if it runs, keeps the copy it
    # started from.
    ports.install_binary(previous.release)
    if record.mode and record.mode.value() == Mode.HANDOVER:
        _hand_back(ports, back, next, version)
    else:
        ports.stop(next)
        _start_back(ports, back, version)
    if ports.state(next).running():
        raise _draining(back, next)
    ports.clear_marker(next)
    var idle = Record.idle(Optional(back))
    # Read, never set: a record that names an fs instance keeps naming it, so
    # that `prepare` still refuses the node.
    idle.fs_live = record.fs_live
    save(ports, flags, idle)
    return Done.ok(String("rolled back: ", unit_name(back), " serves ", version))


def _first_install[P: SystemdPorts](
    mut ports: P, mut flags: Flags, record: Record, next: Instance
) raises Done -> Done:
    """A first install has no release to go back to: what `cutover` started
    is stopped (an instance that is not running is left alone: hostkeeper
    takes the package, and with it the unit file, off the host before
    `rollback`, and `systemctl stop` of a unit that is no longer loaded
    fails), the copy of the binary `cutover` put in place is removed, and the
    failure says so. The update stays on record with nothing done, so that a
    run again says the same and a later `prepare` may start afresh."""
    if ports.state(next).running():
        ports.stop(next)
    ports.clear_marker(next)
    ports.remove_binary()
    if len(record.markers) > 0:
        var bare = record.copy()
        bare.markers.clear()
        save(ports, flags, bare)
    raise Done.fail(
        Reason.NO_PREVIOUS_RELEASE,
        String("nothing to go back to: stopped ", unit_name(next)),
    )


def _start_back[P: SystemdPorts](mut ports: P, back: Instance, version: String) raises Done:
    """Starts `back`, which takes its marker first, and waits for `version` to
    serve."""
    ports.set_marker(back)
    ports.start(back)
    _ = serves(ports, version, Optional[String]())


def _hand_back[P: SystemdPorts](
    mut ports: P, back: Instance, next: Instance, version: String
) raises Done:
    """The way back of a hand-over: the instance `back` takes the sockets from
    `next`, unless it still has them."""
    var next_up = ports.state(next).running()
    var back_up = ports.state(back).running()
    if not back_up:
        _start_back(ports, back, version)
        return
    # `back` runs. With `next` up too, one of them drains. With `next` down,
    # `back` either still serves (the hand-over never happened) or hands over
    # to an instance that died, and exits.
    if next_up:
        raise _draining(back, next)
    var seen = True
    try:
        _ = observed(ports, version, Optional[String]())
    except:
        seen = False
    if not seen:
        raise _draining(back, next)


def _draining(back: Instance, next: Instance) -> Done:
    """The deferral of a rollback that waits for an instance to drain."""
    return Done.deferred(
        Reason.DRAINING,
        String(
            unit_name(back),
            " and ",
            unit_name(next),
            " both run, and one of them drains: the rollback waits",
        ),
        DRAIN_RETRY_SECS,
    )
