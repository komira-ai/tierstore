# =============================================================================
# systemd_prepare.mojo: `prepare` of the systemd arm: can the node take the
# update, and which way; the record of the update. Nothing is started.
#
# A first install waits for the programs the units of the package will run
# before it changes anything: while `mkfs.xfs` is not on the host and the
# file's `[local_cache.volume]` names an image that is not there yet, in a
# release that has the cache volume's unit, or `/usr/sbin/nft` is not there
# and the host has `/etc/tierstore/guard.nft`, it defers with
# `Reason.HOST_NOT_READY`, naming each program, and hostkeeper asks again. It
# never fails for them: on a new host they come with the host's own packages.
#
# Ports `systemd/prepare.rs` of the Rust release
# (crates/tierstore/src/server/update_hook/systemd/prepare.rs).
# =============================================================================

from std.collections import Optional

from tierstore_config.units import quoted

from .old_layout import refuse
from .params import CONFIG_FILE_KEY, Params, Previous
from .plain import join_path
from .ports import (
    CACHE_HANDOFF_CAPABILITY,
    GUARD_FILE,
    HANDOFF_CAPABILITY,
    HANDOFF_SERVICE_CAPABILITY,
    HANDOFF_STATE_DIR_CAPABILITY,
    MKFS_XFS,
    NFT_PROGRAM,
    VOLUME_UNIT_IN_RELEASE,
    Instance,
    SystemdPorts,
)
from .record import Mode, Record
from .report import Done, Reason
from .shape import NodeShape, node_shape, volume_image
from .systemd_base import Flags, drain_note, finish, joined, save, unit_name

comptime BOTH_RUNNING_RETRY_SECS: UInt64 = 30
"""How long hostkeeper waits before it asks again when both instances run."""
comptime PROGRAM_RETRY_SECS: UInt64 = 60
"""How long hostkeeper waits before it asks again when a first install waits
for a program."""


def prepare[P: SystemdPorts](
    mut ports: P, mut flags: Flags, params: Params, record: Optional[Record]
) raises Done -> Done:
    """The `prepare` step, over `record`, the record as it was read."""
    # A first install that a program of a unit is missing for waits, before
    # anything is done.
    if not params.previous:
        _wait_for_programs(ports, params)
    # A committed update still in flight is an earlier one whose `cleanup`
    # did not finish: nothing of it can be undone, and it is finished first,
    # as `cleanup` finishes it. The update is then prepared from the record at
    # rest, on what the units say now.
    var current = record.copy()
    var done_note = String()
    if record:
        ref earlier = record.value()
        if earlier.updating and earlier.committed():
            var finished = finish(ports, flags, earlier)
            var version = String("an unknown version")
            if earlier.version:
                version = earlier.version.value()
            done_note = String(
                "finished the committed update to ", version, drain_note(finished.drains), "; "
            )
            current = Optional(finished.record.copy())
    if current:
        ref seen = current.value()
        if seen.updating and len(seen.markers) > 0:
            raise Done.fail(
                Reason.OUT_OF_ORDER,
                "an update is past its cutover: finish or roll it back first",
            )
    # Before anything is saved or asked of a release: a node that still runs
    # the two-process layout is not updated by this release.
    refuse(ports, current)
    var needed = List[String]()
    needed.append(String(HANDOFF_CAPABILITY))
    var restart = params.declared_restart
    # The node holds a mount: its file has an `fs` interface. A restart would
    # drop the mount under running jobs, so such an update is a hand-over or
    # it is refused.
    var mount = False
    if params.previous and not params.declared_restart:
        var shape = _read_shape(ports, params)
        # A node with a local cache hands over only between releases whose
        # cache shapes do, and a node whose file leaves the socket out only
        # between releases that default it.
        if shape.fs:
            needed.append(String(HANDOFF_SERVICE_CAPABILITY))
            mount = True
        if shape.cache:
            needed.append(String(CACHE_HANDOFF_CAPABILITY))
        if not shape.socket_named:
            needed.append(String(HANDOFF_STATE_DIR_CAPABILITY))
        # Two instances must not share a dir hot tier: its lease is atomic in
        # one process only.
        restart = shape.dir_hot
    # The staged binary is asked on a first install too: it proves
    # `bin/tierstore` is there and runs.
    var staged = ports.capabilities(params.staged_release)
    var mode = Optional[Mode]()
    if params.previous:
        ref previous = params.previous.value()
        if restart:
            if mount:
                raise _refuse_restart(
                    "its hot tier is a directory, which two instances must not share"
                )
            mode = Optional(Mode.RESTART)
        else:
            var list = ports.capabilities(previous.release)
            if _can(needed, staged) and _can(needed, list):
                mode = Optional(Mode.HANDOVER)
            elif mount:
                var lacking = List[String]()
                var staged_lack = _lacks("staged", params.staged_release, needed, staged)
                if staged_lack:
                    lacking.append(staged_lack.value())
                var previous_lack = _lacks("previous", previous.release, needed, list)
                if previous_lack:
                    lacking.append(previous_lack.value())
                raise _refuse_restart(joined(lacking, "; "))
            else:
                mode = Optional(Mode.RESTART)
    # Before anything is recorded or stopped, each release that will run the
    # configuration says whether it accepts it: a refusal found later leaves a
    # unit that exits 2 and is not retried.
    if params.config_file:
        ref config = params.config_file.value()
        _check_config(ports, "staged", params.staged_release, config)
        if params.previous:
            _check_config(ports, "previous", params.previous.value().release, config)
    # The instances are what systemd says now, also over a record of an
    # update in flight: a `cutover` that failed before `swapped` may have
    # started its instance, which then took the sockets, and the record of
    # that update still names the other one as live. A run again with nothing
    # started since finds the same instances.
    var live = _serving(ports, Bool(params.previous), current)
    var next = Instance.A
    if live:
        next = live.value().other()
    var fresh = Record.idle(live)
    fresh.updating = True
    if params.previous:
        fresh.from_release = Optional(params.previous.value().release.copy())
    fresh.to = Optional(params.staged_release.copy())
    fresh.version = Optional(params.target_version.copy())
    fresh.next = Optional(next)
    fresh.mode = mode
    save(ports, flags, fresh)
    var mode_word = String("first install")
    if mode:
        mode_word = mode.value().as_str()
    var live_word = String("none")
    if live:
        live_word = unit_name(live.value())
    return Done.ok(
        String(
            done_note,
            "prepared ",
            params.target_version,
            ": ",
            mode_word,
            ", serving ",
            live_word,
            ", next ",
            unit_name(next),
        )
    )


def _can(needed: List[String], words: List[String]) -> Bool:
    """Whether `words` has every word of `needed`."""
    for need in needed:
        var found = False
        for word in words:
            if word == need:
                found = True
                break
        if not found:
            return False
    return True


def _lacks(
    which: String, release: String, needed: List[String], words: List[String]
) -> Optional[String]:
    """What the `which` release lacks of `needed`, as the refusal says it;
    none when it lacks nothing."""
    var missing = List[String]()
    for need in needed:
        var found = False
        for word in words:
            if word == need:
                found = True
                break
        if not found:
            missing.append(need)
    if len(missing) == 0:
        return None
    return Optional(String("the ", which, " release ", release, " lacks ", joined(missing, ", ")))


def _wait_for_programs[P: SystemdPorts](mut ports: P, params: Params) raises Done:
    """Defers a first install while a program a unit of the package will run
    is not on the host: `mkfs.xfs` for an image of `[local_cache.volume]` that
    is still to be made, and `nft` for a host with the guard's ruleset. A file
    that cannot be read for its volume is left to the release's check of it,
    later in the step."""
    var missing = List[String]()
    # The file is read only for a release whose unit formats an image: an
    # archive release reads nothing here.
    if ports.exists(join_path(params.staged_release, VOLUME_UNIT_IN_RELEASE)):
        var image = _image_to_make(ports, params)
        if image:
            var mkfs = ports.program(MKFS_XFS)
            if not mkfs:
                missing.append(
                    String(
                        MKFS_XFS,
                        ", which formats the cache image ",
                        image.value(),
                        " that [local_cache.volume] names",
                    )
                )
    if ports.exists(GUARD_FILE) and not ports.exists(NFT_PROGRAM):
        missing.append(
            String(NFT_PROGRAM, ", which loads ", GUARD_FILE, " (tierstore-guard.service)")
        )
    if len(missing) == 0:
        return
    var there = String("they are")
    if len(missing) == 1:
        there = String("it is")
    raise Done.deferred(
        Reason.HOST_NOT_READY,
        String(
            "a first install waits for ",
            joined(missing, "; and for "),
            ": it goes on once ",
            there,
            " installed",
        ),
        PROGRAM_RETRY_SECS,
    )


def _image_to_make[P: SystemdPorts](mut ports: P, params: Params) raises Done -> Optional[String]:
    """The image of `[local_cache.volume]` in the configuration file the
    params name, when it is not on the host yet; none when there is no file,
    no such table, no image in it, or a file that does not load."""
    if not params.config_file:
        return None
    var text = ports.config(params.config_file.value())
    if not text:
        return None
    var image = volume_image(text.value())
    if not image:
        return None
    if ports.exists(image.value()):
        return None
    return image^


def _refuse_restart(why: String) -> Done:
    """The refusal of an update of a node that holds a mount and would be a
    restart, for the reason `why`."""
    return Done.fail(
        Reason.MODE_UNSUPPORTED,
        String(
            "the node holds a mount (its file has an fs interface) and this update would be a ",
            'restart: ',
            why,
            ". A restart would drop the mount under running jobs; mode = \"restart\" ",
            "in the params overrides this for a node whose jobs are drained",
        ),
    )


def _check_config[P: SystemdPorts](
    mut ports: P, which: String, release: String, config: String
) raises Done:
    """Has `release` check `config`; a release that refuses it fails `prepare`
    with the line it said."""
    var line = ports.check_config(release, config)
    if line:
        raise Done.fail(
            Reason.CONFIG_REFUSED,
            String("the ", which, " release ", release, " refuses ", config, ": ", line.value()),
        )


def _serving[P: SystemdPorts](
    mut ports: P, update: Bool, record: Optional[Record]
) raises Done -> Optional[Instance]:
    """The instance that serves now. Both running is not a state to start an
    update from: the old instance of an earlier update still drains."""
    var a = ports.state(Instance.A).running()
    var b = ports.state(Instance.B).running()
    if a and b:
        raise Done.deferred(
            Reason.HOST_NOT_READY,
            "both instances run: the old one of an earlier update still drains",
            BOTH_RUNNING_RETRY_SECS,
        )
    if a:
        return Optional(Instance.A)
    if b:
        return Optional(Instance.B)
    # Nothing runs: an update goes on from the instance the record says served
    # last.
    if update and record:
        return record.value().live
    return None


def _read_shape[P: SystemdPorts](mut ports: P, params: Params) raises Done -> NodeShape:
    """Reads the node's configuration for its shape. A `handoff_socket` that
    is an empty string is refused, as it names no socket; one that is left out
    is the release's default."""
    if not params.config_file:
        raise Done.fail(
            Reason.BAD_PARAMS,
            String(
                "params key ",
                quoted(CONFIG_FILE_KEY),
                " is required: it names the configuration",
            ),
        )
    var path = params.config_file.value()
    var text = ports.config(path)
    if not text:
        raise Done.fail(
            Reason.CONFIG_MISSING,
            String("there is no configuration file at ", path),
        )
    return node_shape(path, text.value())
