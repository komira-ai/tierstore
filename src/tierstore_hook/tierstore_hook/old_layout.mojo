# =============================================================================
# old_layout.mojo: the refusal of a node that still runs the two-process
# layout: the S3 process and, beside it, `tierstore fs` as the second unit
# `tierstore-fs@a` or `tierstore-fs@b`.
#
# This release has no step for that unit. It only looks at it (its units'
# state, its start markers `run-fs-a` and `run-fs-b`, and the record keys
# `fs_live` and `fs_next`) and, when it finds the layout, refuses with
# `Reason.MODE_UNSUPPORTED` before anything is saved, started or stopped. The
# way out is the release that switches the node to the `fs` interface, in the
# one process of the node's file.
#
# Ports `old_layout.rs` of the Rust release
# (crates/tierstore/src/server/update_hook/old_layout.rs).
# =============================================================================

from std.collections import Optional

from .ports import Family, Instance, SystemdPorts
from .record import Record
from .report import Done, Reason


def _joined(parts: List[String], separator: String) -> String:
    """`parts` with `separator` between them."""
    var text = String()
    for i in range(len(parts)):
        if i > 0:
            text += separator
        text += parts[i]
    return text^


def refusal(found: List[String]) -> Done:
    """The refusal of a node that still runs the two-process layout, for what
    was `found` of it."""
    return Done.fail(
        Reason.MODE_UNSUPPORTED,
        String(
            "this node still runs the two-process layout (",
            _joined(found, "; "),
            "): switch this node to the fs interface with release M first",
        ),
    )


def running_units[P: SystemdPorts](mut ports: P) raises Done -> List[String]:
    """The units of the second template that run, as the refusal says them."""
    var running = List[String]()
    for instance in Instance.all():
        var state = ports.fs_state(instance)
        if state.running():
            running.append(
                String(Family.FS.unit(instance), " is ", state.debug_name().lower())
            )
    return running^


def _found[P: SystemdPorts](mut ports: P, record: Optional[Record]) raises Done -> List[String]:
    """What shows that the node still runs the two-process layout: a running
    unit of the second template, a marker of it, or a record that names its
    instance. Nothing is started or stopped."""
    var found = running_units(ports)
    for instance in Instance.all():
        if ports.fs_marker_present(instance):
            found.append(
                String("the marker ", Family.FS.marker_file(instance), " is present")
            )
    if record:
        var live = record.value().fs_live
        if live:
            found.append(String("the record names fs_live ", live.value()))
    return found^


def refuse[P: SystemdPorts](mut ports: P, record: Optional[Record]) raises Done:
    """Raises when the node still runs the two-process layout, by what its fs
    units, its fs markers and `record` (the record at rest) say."""
    var found = _found(ports, record)
    if len(found) > 0:
        raise refusal(found)


def refuse_record(record: Record) raises Done:
    """Raises when `record` is of an update in flight that moved the fs
    process (`fs_next`) or gave it up (`fs_switch`): only an earlier release
    wrote such a record, and its way back goes through the fs process, which
    this release does not touch. The callers pass only a record whose update
    is in flight."""
    var found = List[String]()
    if record.fs_next:
        found.append(
            String("the update in flight names fs_next ", record.fs_next.value())
        )
    if record.fs_switch:
        found.append(String("the update in flight says fs_switch"))
    if len(found) > 0:
        raise refusal(found)
