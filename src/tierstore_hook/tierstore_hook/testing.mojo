# =============================================================================
# testing.mojo: the fake machine of the systemd arm, for the tests of the hook:
# both instances, their start markers, the copy of a release's binary the
# units run, hostkeeper's link `current`, the node's configuration, the
# releases' capabilities, the record and the clock, in one world in memory.
#
# Ports `systemd_tests/fake.rs`, `fake_unit.rs` and `fake_fs.rs` of the Rust
# release (crates/tierstore/src/server/update_hook/), without the mount
# provider and the cache lock (`fake_cache.rs`). The world is one struct,
# `FakeSystemd`, which is the `SystemdPorts` of a step; the Rust fake's shared
# `Rc<RefCell<World>>` has no counterpart here.
#
# The hook never reads the link `current`, only the releases the params name;
# the link is in the world because the unit's root `ExecStartPre=` installs
# the binary of the release it names at every start. `run` moves it as
# hostkeeper does around each step, and `set_current` moves it with no step of
# the hook, as a force does.
#
# `start(x)` models systemd and the binary: the template has no condition, so
# the unit starts whether or not a marker is there; its `ExecStartPre=`
# commands run (the root install of the binary of `current`, then the check of
# the node's file by the installed copy; the Rust fake reads them from the
# packaged unit file, this one knows these two), then the program of its
# `ExecStart=`, which runs the release whose binary is installed. When the
# other instance serves, a hand-over makes the new one serve and the old one
# drain, which is running without serving for a chosen number of `state` looks
# and then inactive (exit 0, not restarted); with no hand-over the new
# instance cannot bind and fails. `set_takeover_looks(n)` makes a hand-over
# slow: the new instance runs without serving, the old one answering, for `n`
# looks at `/readyz`. `reboot` starts both instances, one after the other, so
# the later one serves in the end; `restart` ends one instance and starts it
# again. The instances answer `/readyz` and `/metricz` of port 9300 from the
# serving one. The clock is a number that `pause_ms` moves on.
#
# Every call of a port except the clock, `marker_present`, `fs_marker_present`
# and the lookups of `program` and `exists` is counted and logged. `halt_at(n)`
# makes that call and every later one fail without effect (a crash);
# `fail_on(prefix)` makes the calls whose log line starts with `prefix` fail
# without effect, and `late_on(prefix)` makes them fail after their effect.
#
# `cutover` and `verify` are not steps of this release of the hook: `drive`
# applies the fake's own model of them (`testing_steps.mojo`).
# =============================================================================

from std.collections import Optional

from .args import Step
from .look import CacheMode
from .params import Params
from .plain import join_path
from .ports import (
    CACHE_HANDOFF_CAPABILITY,
    HANDOFF_CAPABILITY,
    HANDOFF_STATE_DIR_CAPABILITY,
    Instance,
    PortError,
    PortKind,
    Reply,
    SystemdPorts,
    UnitState,
)
from .record import Record
from .report import Done, Outcome, Reason
from .systemd import run_step
from .testing_steps import model_step
from .testing_world import FakeWorld, Unit, ix

comptime OLD = "/var/lib/hostkeeper/packages/tierstore/0.3.0"
"""The release that runs at first."""
comptime NEW = "/var/lib/hostkeeper/packages/tierstore/0.4.0"
"""The release the first update installs."""
comptime NEWER = "/var/lib/hostkeeper/packages/tierstore/0.5.0"
"""The release a second update installs."""
comptime NEWEST = "/var/lib/hostkeeper/packages/tierstore/0.6.0"
"""The release a third update installs."""
comptime CONFIG = "/etc/tierstore/config.toml"
"""The node's configuration file."""
comptime WITH_SOCKET = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n"
"""A configuration that names the hand-over socket."""
comptime WITH_CACHE_SOCKET = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n\n[local_cache]\npath = \"/var/lib/tierstore/cache\"\n"
"""A configuration of a cache node or a storage node with a cache that names
the hand-over socket."""
comptime WITHOUT_SOCKET = "[server]\nproxy_id = \"p1\"\n"
"""A configuration that leaves the hand-over socket out: its default is the
socket."""
comptime DIR_HOT = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n\n[hot_store]\nkind = \"dir\"\npath = \"/var/lib/tierstore/hot\"\n"
"""A configuration with a directory as the hot tier, and the hand-over socket
named."""
comptime _COMMIT = "0123456789ab"
"""The commit of every release's build."""


def version_of(release: String) -> String:
    """The version of a release: its directory is named after the crate
    version, then `+` and the commit of every build."""
    var bytes = release.as_bytes()
    var start = 0
    for i in range(len(bytes)):
        if bytes[i] == 47:
            start = i + 1
    return String(release[byte=start:], "+", _COMMIT)


def params_text(staged: String, previous: Optional[String], optional: String) -> String:
    """The text of the params file of `params_with`, as hostkeeper writes it:
    the staged release and its version, the previous ones when there are any,
    then the lines of `optional`."""
    var text = String(
        '"updater.staged_release" = "', staged, '"\n"updater.target_version" = "', version_of(staged), '"\n'
    )
    if previous:
        var release = previous.value()
        text += String(
            '"updater.previous_release" = "',
            release,
            '"\n"updater.previous_version" = "',
            version_of(release),
            '"\n',
        )
    text += optional
    return text^


def params_with(staged: String, previous: Optional[String], optional: String) raises -> Params:
    """The params of an update to `staged` (a first install when `previous` is
    none), with the optional lines `optional`."""
    try:
        return Params.parse(params_text(staged, previous, optional))
    except e:
        raise Error(String("the fake's params do not parse: ", e))


def params(staged: String, previous: Optional[String]) raises -> Params:
    """The params of an update to `staged`, with the node's configuration
    named."""
    return params_with(staged, previous, String('config_file = "', CONFIG, '"\n'))


def detail(done: Done) -> String:
    """The words a step says of what it did."""
    return done.detail_text()


def assert_ok(done: Done) raises:
    """Raises unless the step succeeded."""
    if done.outcome != Outcome.SUCCESS:
        raise Error(String("expected success, got: ", done))


def assert_failed(done: Done, reason: Reason) raises:
    """Raises unless the step failed (exit 1) with `reason`."""
    if done.outcome != Outcome.FAILURE:
        raise Error(String("expected a failure of ", reason, ", got: ", done))
    if not done.report.reason or done.report.reason.value() != reason:
        raise Error(String("expected a failure of ", reason, ", got: ", done))


def assert_deferred(done: Done, reason: Reason, retry: UInt64) raises:
    """Raises unless the step deferred (exit 75) with `reason`, to be run again
    after `retry` seconds."""
    if done.outcome != Outcome.DEFERRED:
        raise Error(String("expected a deferral of ", reason, ", got: ", done))
    if not done.report.reason or done.report.reason.value() != reason:
        raise Error(String("expected a deferral of ", reason, ", got: ", done))
    if not done.report.retry_after_secs or done.report.retry_after_secs.value() != retry:
        raise Error(String("expected a retry after ", retry, " seconds, got: ", done))


struct Snapshot(Copyable, Equatable, Movable, Writable):
    """What the world looks like, without the counters: the record's bytes,
    each instance's unit (state, release), the markers, the units and markers
    of `tierstore-fs`, and the release whose binary is installed. Two
    snapshots are equal when nothing the steps change differs."""

    var text: String
    """The world as one text."""

    def __init__(out self, var text: String):
        self.text = text^

    def __eq__(self, other: Snapshot) -> Bool:
        return self.text == other.text

    def __ne__(self, other: Snapshot) -> Bool:
        return self.text != other.text

    def write_to[W: Writer](self, mut writer: W):
        """The text of the snapshot."""
        writer.write(self.text)


def _gauge(version: String, commit: String) -> String:
    """The build gauge the server renders, as `/metricz` shows it."""
    return String(
        "# TYPE tierstore_build_info gauge\ntierstore_build_info{version=\"",
        version,
        '",commit="',
        commit,
        '"} 1\n',
    )


struct FakeSystemd(Movable, SystemdPorts):
    """The world, and every port over it: the `SystemdPorts` a step of the
    systemd arm runs on. The methods that are not ports set up or look at the
    world, as the Rust fake's `SystemdFake` does."""

    var w: FakeWorld
    """The world: units, markers, files, record, log and the fault switches."""

    def __init__(out self):
        """A host with nothing installed: no instance, no marker, no binary, no
        record, the releases `OLD`, `NEW`, `NEWER` and `NEWEST` able to hand
        over, and `WITH_SOCKET` as the node's file."""
        self.w = FakeWorld()
        self.w.config = Optional[String](String(WITH_SOCKET))
        var releases: List[String] = [String(OLD), String(NEW), String(NEWER), String(NEWEST)]
        for release in releases:
            var capable = List[String]()
            capable.append(String(HANDOFF_CAPABILITY))
            capable.append(String(CACHE_HANDOFF_CAPABILITY))
            capable.append(String(HANDOFF_STATE_DIR_CAPABILITY))
            self.w.capabilities[release] = capable^

    @staticmethod
    def empty() -> FakeSystemd:
        """A host with nothing installed: no instance, no marker, no binary,
        no record."""
        return FakeSystemd()

    @staticmethod
    def installed() -> FakeSystemd:
        """A host that runs `OLD` on instance a, with nothing in flight."""
        var fake = FakeSystemd()
        fake.w.current = Optional[String](String(OLD))
        fake.w.markers[0] = True
        fake.w.start_unit(Instance.A)
        fake.w.record = Optional[List[UInt8]](Record.idle(Optional[Instance](Instance.A)).encode())
        fake.w.log.clear()
        return fake^

    @staticmethod
    def fs_installed() raises -> FakeSystemd:
        """A host that runs `OLD` on instance a, with the second unit of the
        earlier layout running too, on instance a, with its marker and the
        record saying so."""
        var fake = FakeSystemd.installed()
        fake.set_fs_unit(Instance.A, UnitState.ACTIVE)
        fake.set_fs_marker(Instance.A)
        fake.set_fs_live(Optional[Instance](Instance.A))
        return fake^

    # ------------------------------------------------------------------ steps

    def _move_current(mut self, step: Step, params: Params):
        """Moves the link as hostkeeper does around `step`: `prepare` finds it
        on the previous release (a first install has none yet); `cutover`,
        `verify`, `cleanup` and `restore` on the staged one; `rollback` on the
        previous one (none on a first install, whose package is taken off the
        host)."""
        var previous = Optional[String]()
        if params.previous:
            previous = Optional[String](params.previous.value().release)
        if step == Step.PREPARE:
            if previous:
                self.w.current = previous^
        elif step == Step.ROLLBACK:
            self.w.current = previous^
        else:
            self.w.current = Optional[String](params.staged_release)

    def run(mut self, step: Step, params: Params) -> Done:
        """Runs `step` with `params`, moving the link `current` as hostkeeper
        does around it, through the hook's `run_step`."""
        self._move_current(step, params)
        return run_step(step, params, self)

    def run_as_hostkeeper(mut self, step: Step, params: Params) -> Done:
        """Runs `step` as `drive` does, and gives its result."""
        return self.run(step, params)

    def set_current(mut self, release: Optional[String]):
        """The link `current` names `release` (none: no release), with no step
        of the hook: what hostkeeper's force does."""
        self.w.current = release.copy()

    def restart(mut self, instance: Instance):
        """systemd ends the unit of `instance` and starts it again by itself
        (a crash, or `systemctl restart`), with no step of the hook."""
        self.w.units[ix(instance)] = Unit.off()
        self.w.start_unit(instance)

    def serving(self) -> Optional[Instance]:
        """The instance that answers on the public port, if one does."""
        for instance in Instance.all():
            ref unit = self.w.units[ix(instance)]
            if unit.serving and unit.state == UnitState.ACTIVE:
                return Optional[Instance](instance)
        return None

    def serving_version(self) -> Optional[String]:
        """The version the instance that answers on the public port reports, if
        one does."""
        var release = self.w.serving_release()
        if not release:
            return None
        return Optional[String](version_of(release.value()))

    def drive(mut self, params: Params, steps: List[Step]) raises:
        """Runs `steps` in order as hostkeeper does. Each must succeed.
        `prepare` and `rollback` run through the hook; `cutover` and `verify`
        are the fake's models (`fake_cutover`, `fake_verify`); the other steps
        raise an `Error` that names them."""
        for step in steps:
            if step == Step.PREPARE or step == Step.ROLLBACK:
                assert_ok(self.run_as_hostkeeper(step, params))
            elif step == Step.CUTOVER:
                self._move_current(step, params)
                self.fake_cutover(params)
            elif step == Step.VERIFY:
                self._move_current(step, params)
                self.fake_verify(params)
            else:
                raise Error(String("drive: the step ", step.name(), " is not modelled by this fake"))

    def fake_cutover(mut self, params: Params) raises:
        """The fake's model of Rust's `systemd/cutover.rs` when it succeeds,
        for setting up a test; it is not the hook, which has no `cutover` in
        this release. Installs the staged release's binary, lays down the
        marker of `next`, starts it (a restart stops `live` first; a
        hand-over lets `next` take the sockets, `live` draining; a first
        install just starts `next`), waits for it to serve, and saves the
        record with `swapped`. The calls are logged as the Rust step's are."""
        self._move_current(Step.CUTOVER, params)
        model_step(self, params, Step.CUTOVER)

    def fake_verify(mut self, params: Params) raises:
        """The fake's model of Rust's `systemd/verify.rs` when it succeeds,
        for setting up a test; it is not the hook, which has no `verify` in
        this release. Looks at the unit of `next`, observes the target version
        and saves the record with `verified`."""
        self._move_current(Step.VERIFY, params)
        model_step(self, params, Step.VERIFY)

    # ------------------------------------------------------- setting the world

    def set_config(mut self, text: Optional[String]):
        """The node's configuration; none is no file."""
        self.w.config = text.copy()

    def set_capabilities(mut self, release: String, words: List[String]):
        """What `release` says it can do."""
        self.w.capabilities[release] = words.copy()

    def set_refusal(mut self, release: String, line: String):
        """`release` refuses the node's configuration when asked to check it,
        with `line`; every release accepts it unless this says otherwise."""
        self.w.refusals[release] = line

    def config_checks(self) -> List[Tuple[String, String]]:
        """The `(release, configuration)` pairs the step asked to check, in
        order (a list of pairs)."""
        var out = List[Tuple[String, String]]()
        var prefix = "host.check_config "
        for line in self.w.log:
            if not line.startswith(prefix):
                continue
            var rest = String(line[byte = prefix.byte_length() :])
            var at = rest.find(" ")
            if at < 0:
                continue
            out.append((String(rest[byte=0:at]), String(rest[byte = at + 1 :])))
        return out^

    def set_record_bytes(mut self, bytes: Optional[List[UInt8]]):
        """The record on disk, as bytes; none is no record."""
        self.w.record = bytes.copy()

    def set_record(mut self, record: Record):
        """The record on disk."""
        self.w.record = Optional[List[UInt8]](record.encode())

    def record(self) raises -> Record:
        """The record on disk, decoded; raises when there is none or it does
        not decode."""
        if not self.w.record:
            raise Error("the fake has no record")
        try:
            return Record.decode(Span(self.w.record.value()))
        except e:
            raise Error(String("the record on disk does not decode: ", e))

    def set_busy(mut self, busy: Bool):
        """Another step holds the lock."""
        self.w.busy = busy

    def set_drain_looks(mut self, looks: UInt32):
        """How many `state` looks a draining instance is still seen running."""
        self.w.drain_looks = looks

    def set_takeover_looks(mut self, looks: UInt32):
        """A new instance of a hand-over opens its cache and takes the sockets
        after `looks` looks at `/readyz`, which the old instance answers; 0
        (the default) is at once."""
        self.w.takeover_looks = looks

    def mute(mut self, release: String):
        """The instance of `release` never answers."""
        if release not in self.w.mute:
            self.w.mute.append(release)

    def set_draining(mut self, instance: Instance, release: String, looks: UInt32):
        """Sets `instance` deactivating, running `release`, for `looks` asks of
        its state: the old instance of a hand-over that drains and then ends
        by itself."""
        self.set_unit(instance, UnitState.DEACTIVATING, Optional[String](release), False)
        self.w.units[ix(instance)].left = looks

    def set_unit(mut self, instance: Instance, state: UnitState, release: Optional[String], serving: Bool = False):
        """Puts `instance` in a state, running `release` and serving or not
        (`serving` is the fourth argument of the Rust fake, here defaulted to
        not serving); a hand-over under way ends there."""
        self.w.taking = False
        self.w.units[ix(instance)] = Unit(state, release.copy(), serving, UInt32(0))

    def set_marker(mut self, instance: Instance, present: Bool):
        """Lays down or removes the marker of `instance`, as a person or an old
        run did."""
        self.w.markers[ix(instance)] = present

    def reboot(mut self):
        """The host boots: no instance runs, and systemd starts both
        instances, `a` first. The later one takes the sockets of the earlier
        one, which then drains."""
        for instance in Instance.all():
            self.w.units[ix(instance)] = Unit.off()
        for instance in Instance.all():
            self.w.start_unit(instance)

    def peek(self, instance: Instance) -> UnitState:
        """The state of `instance`, without a look that counts."""
        return self.w.units[ix(instance)].state

    def running(self) -> List[Instance]:
        """The instances whose process may run."""
        var out = List[Instance]()
        for instance in Instance.all():
            if self.w.units[ix(instance)].state.running():
                out.append(instance)
        return out^

    def markers(self) -> List[Instance]:
        """The instances that have their marker."""
        var out = List[Instance]()
        for instance in Instance.all():
            if self.w.markers[ix(instance)]:
                out.append(instance)
        return out^

    def snapshot(self) -> Snapshot:
        """The world without the counters."""
        var text = String("record=")
        if self.w.record:
            for byte in self.w.record.value():
                text += String(byte, ",")
        else:
            text += "none"
        for instance in Instance.all():
            ref unit = self.w.units[ix(instance)]
            text += String(" unit.", instance.letter(), "=", unit.state, "/")
            if unit.release:
                text += unit.release.value()
            text += String(" marker.", instance.letter(), "=", self.w.markers[ix(instance)])
            text += String(" fs_unit.", instance.letter(), "=", self.w.fs_units[ix(instance)])
            text += String(" fs_marker.", instance.letter(), "=", self.w.fs_markers[ix(instance)])
        text += " installed="
        if self.w.installed:
            text += self.w.installed.value()
        return Snapshot(text^)

    def set_installed(mut self, release: Optional[String]):
        """The release whose binary is at `SERVICE_BINARY`, as a person or an
        old run left it."""
        self.w.installed = release.copy()

    def binary_acts(self) -> List[String]:
        """The calls that put a binary in place, remove it, or start an
        instance, in order."""
        var prefixes: List[String] = ["host.install_binary", "host.remove_binary", "units.start"]
        return self.w.logged(prefixes)

    def log(self) -> List[String]:
        """Every call so far, in order."""
        return self.w.log.copy()

    def actions(self) -> List[String]:
        """The calls that change a unit or a marker, in order."""
        var prefixes: List[String] = ["units.start", "units.stop", "markers.set", "markers.clear"]
        return self.w.logged(prefixes)

    def config_paths(self) -> List[String]:
        """The paths the step asked the host for the configuration of."""
        var out = List[String]()
        var prefix = "host.config "
        for line in self.w.log:
            if line.startswith(prefix):
                out.append(String(line[byte = prefix.byte_length() :]))
        return out^

    def add_program(mut self, name: String):
        """Puts the program `name` on the host, in `/usr/sbin`."""
        if name not in self.w.programs:
            self.w.programs.append(name)

    def add_file(mut self, path: String):
        """Puts a file at `path` on the host."""
        if path not in self.w.files:
            self.w.files.append(path)

    def lookups(self) -> List[String]:
        """Every look at the host's programs and files, in order: `program
        <name>` and `exists <path>`."""
        return self.w.lookups.copy()

    def calls(self) -> Int:
        """How many calls so far."""
        return self.w.calls

    def halt_at(mut self, n: Optional[Int]):
        """The n-th call from now fails, and so does every later one, without
        effect; none lets every call through."""
        if n:
            self.w.halt_from = Optional[Int](self.w.calls + n.value())
        else:
            self.w.halt_from = Optional[Int]()

    def fail_on(mut self, prefix: Optional[String]):
        """The calls whose log line starts with `prefix` fail without effect."""
        self.w.fail_prefix = prefix.copy()

    def late_on(mut self, prefix: Optional[String]):
        """The calls whose log line starts with `prefix` fail after their
        effect."""
        self.w.late_prefix = prefix.copy()

    # ---------------------------------------------------- the second unit (fs)

    def set_fs_unit(mut self, instance: Instance, state: UnitState):
        """Puts the fs instance `instance` in a state."""
        self.w.fs_units[ix(instance)] = state

    def set_fs_marker(mut self, instance: Instance):
        """Lays down the start marker of the fs instance `instance`."""
        self.w.fs_markers[ix(instance)] = True

    def set_fs_live(mut self, live: Optional[Instance]) raises:
        """Sets `fs_live` of the record on disk."""
        var record = self.record()
        record.fs_live = live.copy()
        self.set_record(record)

    def fs_actions(self) -> List[String]:
        """The calls that change an fs unit or marker, in order: none, for a
        step of this release makes none (the ports of the second unit are
        looks only)."""
        var prefixes: List[String] = ["fs_units.start", "fs_units.stop", "fs_markers.set", "fs_markers.clear"]
        return self.w.logged(prefixes)

    # --------------------------------------------------------------- internals

    # ------------------------------------------------------------- the ports

    def get(mut self, port: UInt16, path: String) raises Done -> Reply:
        """The answer of the serving instance to a GET of the public port:
        `/readyz` says the cache mode, anything else the build gauge of the
        instance's release. No serving instance
        is a refused connection; a muted release never answers."""
        _ = self.w.count(String("get ", path), PortKind.INSTANCES)
        if path == "/readyz":
            self.w.tick_takeover()
        var found = self.w.serving_release()
        if not found:
            raise PortError.failed(PortKind.INSTANCES, "connection refused").done()
        var release = found.value()
        if release in self.w.mute:
            raise PortError.failed(PortKind.INSTANCES, "timed out").done()
        if path == "/readyz":
            return Reply(200, String(CacheMode.READ_WRITE))
        # Every release's version is its directory's name, `+` and the commit.
        var full = version_of(release)
        var plus = full.find("+")
        return Reply(200, _gauge(String(full[byte=0:plus]), String(full[byte = plus + 1 :])))

    def pause_ms(mut self, ms: UInt64):
        """The clock moves on by `ms`."""
        self.w.now += ms

    def now_ms(self) -> UInt64:
        """The clock of the world."""
        return self.w.now

    def start(mut self, instance: Instance) raises Done:
        """Starts the unit of `instance` (see the header for the model)."""
        var late = self.w.count(String("units.start ", instance.letter()), PortKind.UNITS)
        self.w.start_unit(instance)
        self.w.after(late, PortKind.UNITS)

    def stop(mut self, instance: Instance) raises Done:
        """Stops the unit of `instance`: it is off at once."""
        var late = self.w.count(String("units.stop ", instance.letter()), PortKind.UNITS)
        self.w.units[ix(instance)] = Unit.off()
        self.w.after(late, PortKind.UNITS)

    def state(mut self, instance: Instance) raises Done -> UnitState:
        """The state of the unit; a draining one is seen running for the
        looks it has left, and then inactive."""
        _ = self.w.count(String("units.state ", instance.letter()), PortKind.UNITS)
        var ix = ix(instance)
        if self.w.units[ix].state == UnitState.DEACTIVATING:
            if self.w.units[ix].left == 0:
                self.w.units[ix] = Unit.off()
            else:
                self.w.units[ix].left -= 1
        return self.w.units[ix].state

    def marker_present(mut self, instance: Instance) raises Done -> Bool:
        """Whether the start marker of `instance` is there (not counted)."""
        return self.w.markers[ix(instance)]

    def set_marker(mut self, instance: Instance) raises Done:
        """Lays down the start marker of `instance`."""
        var late = self.w.count(String("markers.set ", instance.letter()), PortKind.MARKERS)
        self.w.markers[ix(instance)] = True
        self.w.after(late, PortKind.MARKERS)

    def clear_marker(mut self, instance: Instance) raises Done:
        """Removes the start marker of `instance`."""
        var late = self.w.count(String("markers.clear ", instance.letter()), PortKind.MARKERS)
        self.w.markers[ix(instance)] = False
        self.w.after(late, PortKind.MARKERS)

    def fs_state(mut self, instance: Instance) raises Done -> UnitState:
        """A look at the second unit's state: counted, and logged as
        `fs_units.state`."""
        _ = self.w.count(String("fs_units.state ", instance.letter()), PortKind.UNITS)
        return self.w.fs_units[ix(instance)]

    def fs_marker_present(mut self, instance: Instance) raises Done -> Bool:
        """Whether the second unit's start marker is there (not counted)."""
        return self.w.fs_markers[ix(instance)]

    def config(mut self, path: String) raises Done -> Optional[String]:
        """The node's configuration file; none is no file."""
        _ = self.w.count(String("host.config ", path), PortKind.HOST)
        return self.w.config.copy()

    def capabilities(mut self, release: String) raises Done -> List[String]:
        """What `release` says it can do; a release the host does not hold
        fails."""
        _ = self.w.count(String("host.capabilities ", release), PortKind.HOST)
        var words = self.w.capabilities.get(release)
        if not words:
            raise PortError.failed(PortKind.HOST, "not a release of this host").done()
        return words.value().copy()

    def check_config(mut self, release: String, config: String) raises Done -> Optional[String]:
        """The line `release` refuses the file with, none when it accepts."""
        _ = self.w.count(String("host.check_config ", release, " ", config), PortKind.HOST)
        var line = self.w.refusals.get(release)
        if line:
            return Optional[String](line.value())
        return None

    def install_binary(mut self, release: String) raises Done:
        """Puts the binary of `release` at `SERVICE_BINARY`."""
        var late = self.w.count(String("host.install_binary ", release), PortKind.HOST)
        self.w.installed = Optional[String](release)
        self.w.after(late, PortKind.HOST)

    def remove_binary(mut self) raises Done:
        """Takes the binary at `SERVICE_BINARY` away."""
        var late = self.w.count("host.remove_binary", PortKind.HOST)
        self.w.installed = Optional[String]()
        self.w.after(late, PortKind.HOST)

    def program(mut self, name: String) raises Done -> Optional[String]:
        """The path of the program `name` in `/usr/sbin`, none when the host
        has none; the look is kept in `lookups` (not counted)."""
        self.w.lookups.append(String("program ", name))
        if name in self.w.programs:
            return Optional[String](join_path("/usr/sbin", name))
        return None

    def exists(mut self, path: String) raises Done -> Bool:
        """Whether a file is at `path` (a program of the host counts); the look
        is kept in `lookups` (not counted)."""
        self.w.lookups.append(String("exists ", path))
        if path in self.w.files:
            return True
        for name in self.w.programs:
            if join_path("/usr/sbin", name) == path:
                return True
        return False

    def lock(mut self) raises Done:
        """Takes the state directory's lock; held by another step: `LOCKED`."""
        _ = self.w.count("state.lock", PortKind.STATE)
        if self.w.busy:
            raise PortError.locked().done()

    def unlock(mut self):
        """Lets the lock go (not counted)."""
        pass

    def load(mut self) raises Done -> Optional[List[UInt8]]:
        """The record's bytes, none when there is no record."""
        _ = self.w.count("state.load", PortKind.STATE)
        return self.w.record.copy()

    def save(mut self, bytes: Span[UInt8, _]) raises Done:
        """Stores the record's bytes."""
        var late = self.w.count("state.save", PortKind.STATE)
        var copy = List[UInt8]()
        copy.extend(bytes)
        self.w.record = Optional[List[UInt8]](copy^)
        self.w.after(late, PortKind.STATE)
