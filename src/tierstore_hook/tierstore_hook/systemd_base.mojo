# =============================================================================
# systemd_base.mojo: what the steps of the systemd arm share: the flag a step
# keeps about the commit, the save of a record, the unit's name, the refusal of
# params that name another update than the one on record, and the end of a
# committed update (`finish`, `drain_note`).
#
# Ports the `Ctx` of `systemd/mod.rs` and `finish` and `drain_note` of
# `systemd/cleanup.rs` of the Rust release
# (crates/tierstore/src/server/update_hook/systemd/). It is its own module so
# that `systemd.mojo` (which runs the steps) and the files of the steps do not
# import each other.
# =============================================================================

from std.collections import Optional

from .args import Step
from .params import Params
from .ports import Instance, SystemdPorts
from .record import Record
from .report import Done, Reason, debug_option

comptime DRAIN_RETRY_SECS: UInt64 = 10
"""How long hostkeeper waits before it runs a step again that waits for an
instance to drain."""


struct Flags(Copyable, Movable):
    """The flag of a step about the commit. It stands where the Rust release
    keeps two `Cell`s in the step's context; the second one, whether the step
    began to write `stopping`, is set only by `cleanup`, which this release
    does not have."""

    var committed: Bool
    """Whether the record as it is on disk, as far as this step knows, says
    `stopping`."""

    def __init__(out self, committed: Bool):
        self.committed = committed


def unit_name(instance: Instance) -> String:
    """The unit's name as the details spell it."""
    return String("tierstore@", instance)


def joined(parts: List[String], separator: String) -> String:
    """`parts` with `separator` between them."""
    var text = String()
    for i in range(len(parts)):
        if i > 0:
            text += separator
        text += parts[i]
    return text^


def save[P: SystemdPorts](mut ports: P, mut flags: Flags, record: Record) raises Done:
    """Stores `record`, and remembers whether it is the commit."""
    var bytes = record.encode()
    ports.save(Span(bytes))
    flags.committed = record.committed()


def next_of(record: Record) raises Done -> Instance:
    """The instance the update in flight starts."""
    if not record.next:
        raise Done.fail(
            Reason.STATE_INVALID,
            "the record of the update in flight names no instance to start",
        )
    return record.next.value()


def another_update(record: Record, params: Params) -> Done:
    """The refusal of params that name another update than the one on record."""
    return Done.fail(
        Reason.BAD_PARAMS,
        String(
            "the params name ",
            params.staged_release,
            " ",
            params.target_version,
            ", and the update on record is ",
            debug_option(record.to),
            " ",
            debug_option(record.version),
        ),
    )


def commits(record: Record, step: Step, params: Params) -> Bool:
    """Whether the record, as a `prepare` or a `rollback` of the update
    `params` name finds or leaves it, is that update's commit: a committed
    record still in flight that a `prepare` finds is the last update's, which
    it finishes before it records its own, and a `rollback` of another update
    finds nothing of that one committed."""
    if step == Step.ROLLBACK:
        return record.committed() and record.is_of(params)
    return False


struct Finished(Copyable, Movable):
    """What `finish` returns."""

    var record: Record
    """The record at rest."""
    var drains: List[String]
    """The names of the old units that still run."""

    def __init__(out self, var record: Record, var drains: List[String]):
        self.record = record^
        self.drains = drains^


def finish[P: SystemdPorts](mut ports: P, mut flags: Flags, committed: Record) raises Done -> Finished:
    """The end of a committed update, whatever its old instances are doing:
    the markers of the old instances go and the record is saved at rest,
    `next` as `live`, naming no fs instance. Returns the record at rest, and
    the names of the old units that still run.

    An old instance of a hand-over is never stopped here: it ends by itself,
    in a time the hook does not know. Nothing waits for it. Its marker goes
    while it runs: no unit of this release reads the markers. A crash in here
    leaves the record committed and in flight, which the next step that
    finishes a commit finishes the same way."""
    var next = next_of(committed)
    var drains = List[String]()
    if committed.live:
        var live = committed.live.value()
        if ports.state(live).running():
            drains.append(unit_name(live))
        ports.clear_marker(live)
    var finished = committed.copy()
    finished.updating = False
    finished.from_release = None
    finished.live = Optional(next)
    finished.next = None
    finished.mode = None
    # The hook acts on no fs instance: a record it writes names none.
    finished.fs_live = None
    finished.fs_next = None
    save(ports, flags, finished)
    return Finished(finished^, drains^)


def drain_note(drains: List[String]) -> String:
    """What a step that finished an update says of the old instances that
    still drain."""
    if len(drains) == 0:
        return ", the old instance is retired"
    # `finish` names at most one old unit: the one that was live.
    return String("; ", drains[0], " still drains and ends by itself")
