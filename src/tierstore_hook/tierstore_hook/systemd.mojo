# =============================================================================
# systemd.mojo: the steps of a host whose service runs as two instances of one
# systemd template, `tierstore@a.service` and `tierstore@b.service`, over the
# ports of `SystemdPorts`: the run of a step (`run_step`: the lock, the record,
# the dispatch), the set-aside of an update a force ended, the roll back of a
# stale record, and the answer of the steps this release does not have.
#
# This release has the steps `prepare` and `rollback` of the arm (in
# `systemd_prepare.mojo` and `systemd_rollback.mojo`). The instance that serves
# is `live`, the other is `next`, and an update starts `next`. Every step holds
# the lock of the state directory, holds the record to its rules before it
# acts, and sets state rather than doing things once, so a step run again after
# a crash converges. `finish` and `drain_note` (the end of a committed update)
# are in `systemd_base.mojo`, which the files of the steps share with this one.
#
# A record of another update, in flight and not committed, that returns the
# host to the params' previous release is one whose updater is gone: a
# `prepare` that finds it past its cutover, and a `rollback`, roll it back first
# with the params it was written under, then do their own step
# (`Record.stale`). A `prepare`, `rollback` or `restore` whose params say
# `updater.after_force` and that finds another update in flight, not committed,
# not a first install and not one that moved the fs process, sets that record
# at rest on the instance that serves now, with no rollback, and then does its
# own step (`Record.ended_by_force`).
#
# Ports `systemd/mod.rs` of the Rust release
# (crates/tierstore/src/server/update_hook/systemd/mod.rs).
# =============================================================================

from std.collections import Optional

from .args import Step
from .old_layout import refuse_record
from .params import Params
from .ports import Instance, SystemdPorts
from .record import Marker, Record, Stale
from .report import Done, Reason
from .systemd_base import (
    DRAIN_RETRY_SECS as _BASE_DRAIN_RETRY_SECS,
    Flags,
    another_update,
    commits,
    next_of,
    save,
    unit_name as _base_unit_name,
)
from .systemd_prepare import prepare
from .systemd_rollback import rollback

comptime DRAIN_RETRY_SECS: UInt64 = _BASE_DRAIN_RETRY_SECS
"""How long hostkeeper waits before it runs a step again that waits for an
instance to drain."""


def unit_name(instance: Instance) -> String:
    """The unit's name as the details spell it: `tierstore@a`."""
    return _base_unit_name(instance)


def _not_in_this_release(step: Step) -> Done:
    """The answer of a step this release of the Mojo tierstore does not have."""
    return Done.fail(
        Reason.BAD_ARGS,
        String(
            "update-hook ",
            step.name(),
            " of the systemd arm is not in this release of the Mojo tierstore: only prepare and rollback are",
        ),
    )


def _decode(bytes: List[UInt8]) raises Done -> Record:
    """The record in `bytes`; a record that cannot be read is the failure of
    the step."""
    try:
        return Record.decode(Span(bytes))
    except e:
        raise e.done()


def _open[P: SystemdPorts](mut ports: P) raises Done -> Optional[Record]:
    """Reads the record, which holds to its rules; none when there is no
    record."""
    var loaded = ports.load()
    if not loaded:
        return None
    var record = _decode(loaded.value())
    try:
        record.check()
    except e:
        raise e.done()
    return Optional(record^)


def run_step[P: SystemdPorts](step: Step, params: Params, mut ports: P) -> Done:
    """Runs `step`. `params` is the parsed params file. The lock of the state
    directory is held for the whole step. The steps this release does not have
    are refused before the lock is taken and the record is read."""
    if step != Step.PREPARE and step != Step.ROLLBACK:
        return _not_in_this_release(step)
    try:
        ports.lock()
    except done:
        return done^
    var answer = _locked(step, params, ports)
    ports.unlock()
    return answer^


def _locked[P: SystemdPorts](step: Step, params: Params, mut ports: P) -> Done:
    """The step, with the lock held."""
    var record = Optional[Record]()
    try:
        record = _open(ports)
    except unreadable:
        return unreadable^
    # The record as it stands says whether the update is committed, at rest
    # included (`Record.commits`).
    var committed = False
    if record:
        committed = commits(record.value(), step, params)
    var flags = Flags(committed)
    var done: Done
    try:
        done = _dispatch(ports, flags, step, params, record)
    except failed:
        done = failed^
    done.report.reversible = done.report.reversible and not flags.committed
    return done^


def _dispatch[P: SystemdPorts](
    mut ports: P,
    mut flags: Flags,
    step: Step,
    params: Params,
    record: Optional[Record],
) raises Done -> Done:
    """The step itself, over the record as it was read."""
    if record:
        var ended = record.value().ended_by_force(step, params)
        if ended:
            return _set_aside(ports, flags, step, params, record.value(), ended.value())
        var past = _past_a_stale(ports, flags, step, params, record.value())
        if past:
            return past.value().copy()
    if step == Step.PREPARE:
        return prepare(ports, flags, params, record)
    # Only prepare and rollback get here: `run_step` refuses the others.
    if not record:
        return Done.ok("nothing to roll back: no update is recorded")
    ref found = record.value()
    var nothing = found.nothing_to_roll_back_over(params, True)
    if nothing:
        return Done.ok(nothing.value())
    return rollback(ports, flags, params, found)


def _past_a_stale[P: SystemdPorts](
    mut ports: P,
    mut flags: Flags,
    step: Step,
    params: Params,
    record: Record,
) raises Done -> Optional[Done]:
    """A `prepare` that finds another update past its cutover, and a
    `rollback` that finds another update in flight, neither committed, whose
    updater is gone (`Stale.OWN`): that update is rolled back first, by
    `rollback` with the params it was written under, and the step then runs on
    the record at rest. `None` lets the step go by its own rules: a record of
    the update the params name, at rest, or committed (a committed one is
    finished, never rolled back), a `prepare` over a record whose `cutover`
    never swapped (it prepares over it, as before), and a record that
    `Stale.KEPT` keeps, which a `rollback` refuses with why."""
    var asked = False
    if step == Step.PREPARE:
        asked = len(record.markers) > 0
    elif step == Step.ROLLBACK:
        asked = True
    if not asked:
        return None
    var stale = record.stale(params)
    if stale.kind == Stale.NOT:
        return None
    if stale.kind == Stale.KEPT:
        if step != Step.ROLLBACK:
            return None
        var refused = another_update(record, params)
        refused.report.detail = Optional(String(refused.detail_text(), ": ", stale.why))
        raise refused^
    refuse_record(record)
    return Optional(_roll_back_first(ports, flags, step, params, record, stale.params.value()))


def _roll_back_first[P: SystemdPorts](
    mut ports: P,
    mut flags: Flags,
    step: Step,
    params: Params,
    record: Record,
    own: Params,
) raises Done -> Done:
    """Rolls the update on record back with `own`, the params it was written
    under, then runs `step` on the record at rest. Both details are said, the
    rollback's first."""
    var whose = String(
        "the record is of the update to ",
        own.staged_release,
        " ",
        own.target_version,
        ", not ",
        params.staged_release,
        " ",
        params.target_version,
    )
    var back = Done.ok(String())
    try:
        back = rollback(ports, flags, own, record)
    except failed:
        raise failed.led_by(
            String(whose, ", and its rollback with its own target and releases is not done")
        )
    var note = String(
        whose,
        ": rolled back with its own target and releases (",
        back.detail_text(),
        ")",
    )
    # `rollback` saved the record at rest.
    var loaded = ports.load()
    var bytes = List[UInt8]()
    if loaded:
        bytes = loaded.value().copy()
    var at_rest = _decode(bytes)
    try:
        return _dispatch(ports, flags, step, params, Optional(at_rest^)).led_by(note)
    except failed:
        raise failed.led_by(note)


def _set_aside[P: SystemdPorts](
    mut ports: P,
    mut flags: Flags,
    step: Step,
    params: Params,
    record: Record,
    ended: String,
) raises Done -> Done:
    """A `prepare`, `rollback` or boot step that finds an update a force ended
    (`Record.ended_by_force`; `ended` says which): the record is set at rest
    on the instance that serves now, the markers are made to say so, and
    `step` runs on the record at rest, its detail led by `ended`. Nothing is
    started or stopped here, and the update's rollback is not run: the force
    put the host on the release `current` names. The instance that serves is
    the one that runs; when none does (a force stops the units before its boot
    step) or both do, it is the one the boot step starts: `next` past the
    update's cutover, `live` before it."""
    var next = next_of(record)
    var a = ports.state(Instance.A).running()
    var b = ports.state(Instance.B).running()
    var live = next.other()
    if a and not b:
        live = Instance.A
    elif b and not a:
        live = Instance.B
    elif record.has(Marker.SWAPPED):
        live = next
    elif record.live:
        live = record.live.value()
    ports.clear_marker(live.other())
    ports.set_marker(live)
    var idle = Record.idle(Optional(live))
    # Read, never set: a record that names an fs instance keeps naming it, so
    # that `prepare` still refuses the node.
    idle.fs_live = record.fs_live
    save(ports, flags, idle)
    var note = String(ended, ", ", unit_name(live), " live")
    try:
        return _dispatch(ports, flags, step, params, Optional(idle^)).led_by(note)
    except failed:
        raise failed.led_by(note)
