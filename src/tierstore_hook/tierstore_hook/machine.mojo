# =============================================================================
# machine.mojo: the real machine's ports: `Machine`, a `SystemdPorts` over a
# root directory and a `Runner` of programs (the Rust release's
# crates/tierstore/src/server/update_hook/machine/, which has one
# implementation of each port; here they are the one struct, as `SystemdPorts`
# is the one trait of them all).
#
# Every path is under the root given at construction (`/` on a host), so that a
# test runs the machine over a scratch directory. Every program, `systemctl`
# and the release's binary, is run through the `Runner` (an argument vector,
# never a shell), so that a test gives it a fake. Nothing here reads an
# environment variable.
#
# What each port does is in the module that holds it: the units through
# `systemctl` (machine_units.mojo), the markers, the state directory with its
# lock and record, the programs and files looked for and the node's file
# (machine_files.mojo), the GET of the instances' public port
# (machine_http.mojo), and a release's binary and the copy the units run
# (machine_binary.mojo). The two limits that are not in those modules are here:
# `--capabilities` and `--check-config` of a release's binary may each run 10
# seconds, and the whole of a GET 5 seconds.
#
# `capabilities` runs the release's binary as the user the hook runs as, after
# the binary and its directory have been checked: neither a link, both owned by
# the release owner (root on a host) and not writable by a group or others.
# `check_config` holds the same binary to the same checks on the descriptor it
# opens, and the child executes that open file (`/proc/self/fd/<n>`), which
# needs no search of the directories above it: hostkeeper keeps a staged package
# closed to every user but root, so the service account could not reach the
# binary by its path. When the hook runs as root the child runs as the service
# account, found in `etc/passwd` under the root: the check refuses key files the
# user it runs as does not own, and the service does not run as root. A hook
# that is not root runs the check as itself.
# =============================================================================

from std.collections import Optional
from std.time import sleep

from clock import now_ns
from libc.owned_fd import OwnedFd
from libc.process_calls import geteuid

from .machine_binary import (
    install_service_binary,
    open_binary,
    release_binary,
    remove_service_binary,
    service_account_ids,
    _archive_of,
)
from .machine_files import (
    StateFiles,
    marker_clear,
    marker_present,
    marker_set,
    path_exists,
    program_path,
    read_config,
    under,
)
from .machine_http import HttpCall
from .machine_units import (
    SYSTEMCTL_PROGRAM,
    UnitTimes,
    failure,
    checked,
    run,
    start as _unit_start,
    state as _unit_state,
    stop as _unit_stop,
)
from .plain import join_path
from .ports import (
    Family,
    Instance,
    MARKER_DIR,
    PortError,
    PortKind,
    Reply,
    SERVICE_ACCOUNT,
    SERVICE_BINARY,
    STATE_DIR,
    SystemdPorts,
    UnitState,
)
from .report import Done
from .runner import Call, Ids, Output, RunFailed, Runner

comptime CAPABILITIES_TIMEOUT_MS = 10000
"""The longest `<release>/bin/tierstore --capabilities`, and a check of the
node's file by it, may run."""
comptime READ_TIMEOUT_MS = 5000
"""The longest a whole GET of the service may take: its write and every read of
the answer."""
comptime _UNKNOWN_FLAG = 2
comptime _CONFIG_REFUSED = 2


struct MachineConfig(Copyable, Movable):
    """Where the machine is and who runs on it."""

    var root: String
    """The root the host's files are under (`/` on a host)."""
    var owner: UInt32
    """The user id that must own the state directory and the record."""
    var release_owner: UInt32
    """The user id that must own the binary of a staged release and the
    directories of the copy the units run (root, 0, on a host)."""
    var hook_uid: UInt32
    """The user id the hook runs as: a root hook (0) runs a release's check of
    the node's file as the service account."""
    var systemctl: String
    """The `systemctl` program, by path."""
    var units: UnitTimes
    """The limits of the calls of `systemctl`."""
    var capabilities_ms: Int
    """The limit of `--capabilities` and `--check-config`."""
    var read_ms: Int
    """The limit of a whole GET."""
    var record: String
    """The record's file name in the state directory."""

    def __init__(
        out self,
        var root: String,
        owner: UInt32,
        release_owner: UInt32,
        hook_uid: UInt32,
    ):
        self.root = root^
        self.owner = owner
        self.release_owner = release_owner
        self.hook_uid = hook_uid
        self.systemctl = SYSTEMCTL_PROGRAM
        self.units = UnitTimes.system()
        self.capabilities_ms = CAPABILITIES_TIMEOUT_MS
        self.read_ms = READ_TIMEOUT_MS
        self.record = "state.json"

    @staticmethod
    def system() -> MachineConfig:
        """This machine: the host's own files under `/`, a state directory
        owned by the user the hook runs as, a staged release owned by root, and
        the host's own `systemctl`."""
        var uid = geteuid()
        return MachineConfig(String("/"), uid, UInt32(0), uid)


struct Machine[R: Runner](Movable, SystemdPorts):
    """The ports of the systemd arm on a machine whose files are under
    `config.root` and whose programs `runner` runs."""

    var settings: MachineConfig
    """Where the machine is."""
    var runner: Self.R
    """What runs its programs; a test reads the calls it was given."""
    var _state: StateFiles
    var _markers: String

    def __init__(out self, var config: MachineConfig, var runner: Self.R):
        self._state = StateFiles(under(config.root, STATE_DIR), config.owner, config.record)
        self._markers = under(config.root, MARKER_DIR)
        self.settings = config^
        self.runner = runner^

    # ------------------------------------------------------------ the instances

    def get(mut self, port: UInt16, path: String) raises Done -> Reply:
        """A GET of `path` on `127.0.0.1:<port>`: HTTP/1.1, the answer read to
        its end, at most 1 MiB, the whole request within the read limit."""
        try:
            var call = HttpCall(port, path, self.settings.read_ms)
            var reply = call.finish()
            return reply^
        except e:
            raise failure(PortKind.INSTANCES, String("GET 127.0.0.1:", port, path, ": ", e))

    def pause_ms(mut self, ms: UInt64):
        """Waits `ms` milliseconds."""
        sleep(Float64(ms) / 1000.0)

    def now_ms(self) -> UInt64:
        """The monotonic clock, in milliseconds."""
        return now_ns() // UInt64(1_000_000)

    # ---------------------------------------------------------------- the units

    def start(mut self, instance: Instance) raises Done:
        """`systemctl start`; a start that times out while the unit is still
        starting or running is a start begun."""
        _unit_start(self.runner, self.settings.systemctl, Family.STORE, instance, self.settings.units)

    def stop(mut self, instance: Instance) raises Done:
        """`systemctl stop`, which returns when the process has exited."""
        _unit_stop(self.runner, self.settings.systemctl, Family.STORE, instance, self.settings.units)

    def state(mut self, instance: Instance) raises Done -> UnitState:
        """`systemctl show --property=ActiveState --value`."""
        return _unit_state(self.runner, self.settings.systemctl, Family.STORE, instance, self.settings.units)

    def fs_state(mut self, instance: Instance) raises Done -> UnitState:
        """The same for the `tierstore-fs@` unit: looked at only."""
        return _unit_state(self.runner, self.settings.systemctl, Family.FS, instance, self.settings.units)

    # -------------------------------------------------------------- the markers

    def marker_present(mut self, instance: Instance) raises Done -> Bool:
        """Whether the instance's marker file is there."""
        try:
            return marker_present(self._markers, Family.STORE, instance)
        except e:
            raise failure(PortKind.MARKERS, String(e))

    def set_marker(mut self, instance: Instance) raises Done:
        """Makes the instance's marker file; one already there is no change."""
        try:
            marker_set(self._markers, Family.STORE, instance)
        except e:
            raise failure(
                PortKind.MARKERS,
                String("make ", join_path(self._markers, Family.STORE.marker_file(instance)), ": ", e),
            )

    def clear_marker(mut self, instance: Instance) raises Done:
        """Removes the instance's marker file; an absent one is no change."""
        try:
            marker_clear(self._markers, Family.STORE, instance)
        except e:
            raise failure(
                PortKind.MARKERS,
                String("remove ", join_path(self._markers, Family.STORE.marker_file(instance)), ": ", e),
            )

    def fs_marker_present(mut self, instance: Instance) raises Done -> Bool:
        """Whether the `run-fs-` marker is there: looked at only."""
        try:
            return marker_present(self._markers, Family.FS, instance)
        except e:
            raise failure(PortKind.MARKERS, String(e))

    # ------------------------------------------------------------------ the host

    def config(mut self, path: String) raises Done -> Optional[String]:
        """The node's file at `path` under the root: at most 1 MiB of UTF-8;
        none when there is no file."""
        try:
            return read_config(self.settings.root, path)
        except e:
            raise failure(PortKind.HOST, String("read ", under(self.settings.root, path), ": ", e))

    def _binary(self, release: String) raises Done -> String:
        """The binary of `release`, checked."""
        try:
            return release_binary(self.settings.root, self.settings.release_owner, release)
        except e:
            raise failure(PortKind.HOST, String(e))

    def capabilities(mut self, release: String) raises Done -> List[String]:
        """Runs `<release>/bin/tierstore --capabilities` (or the package's
        binary): exit 0 and one capability per line. Exit 2, the status of an
        unknown flag, means a release that predates the flag: no capabilities.
        Any other status, a binary that cannot be started and one that does not
        end are errors."""
        var binary = self._binary(release)
        var words: List[String] = ["--capabilities"]
        var call = Call(binary, words, self.settings.capabilities_ms)
        var output = run(self.runner, call, PortKind.HOST)
        var lines = List[String]()
        if output.code and output.code.value() == _UNKNOWN_FLAG:
            return lines^
        output = checked(output^, call, PortKind.HOST)
        for line in output.stdout.split("\n"):
            var word = String(line.strip())
            if word.byte_length() > 0:
                lines.append(word^)
        return lines^

    def check_config(mut self, release: String, config: String) raises Done -> Optional[String]:
        """Runs `<release>/bin/tierstore --config <config> --check-config` (or
        the package's binary): exit 0 is a node's file it accepts, exit 2 one it
        refuses (its standard error is the line). Any other status, a binary
        that cannot be started and one that does not end are errors, so that a
        release that cannot say is not taken for one that refuses. An error
        names the command, the user it ran as and how it failed."""
        var binary = self._binary(release)
        var ids = Optional[Ids]()
        if self.settings.hook_uid == 0:
            try:
                ids = Optional(service_account_ids(self.settings.root))
            except e:
                raise failure(PortKind.HOST, String(e))
        var file = under(self.settings.root, config)
        var opened: OwnedFd
        try:
            opened = open_binary(binary, self.settings.release_owner)
        except e:
            raise failure(PortKind.HOST, String(e))
        var who = String("the hook's own user (uid ", Int(self.settings.hook_uid), ")")
        if ids:
            who = String(SERVICE_ACCOUNT, " (uid ", Int(ids.value().uid), ", gid ", Int(ids.value().gid), ")")
        var words: List[String] = ["--config", file, "--check-config"]
        var call = Call(String("/proc/self/fd/", Int(opened.raw())), words, self.settings.capabilities_ms)
        if ids:
            call = call^.running_as(ids.value())
        var shown = String(
            binary, " --config ", file, " --check-config (executed from the file the hook opened), as ", who
        )
        var output = Optional[Output]()
        var failed = Optional[RunFailed]()
        try:
            output = Optional(self.runner.run(call))
        except why:
            failed = Optional(why.copy())
        # The open file stays open until the child has executed it.
        _ = opened^
        if failed:
            raise failure(PortKind.HOST, String(shown, ": ", failed.value()))
        var result = output.take()
        if result.code:
            if result.code.value() == 0:
                return None
            if result.code.value() == _CONFIG_REFUSED:
                return Optional(result.stderr_text())
        var how = String("ended by a signal")
        if result.code:
            how = String("exited ", result.code.value())
        raise failure(PortKind.HOST, String(shown, ": ", how, ": ", result.stderr_text()))

    def install_binary(mut self, release: String) raises Done:
        """Copies the archive binary of `release` (its `bin/tierstore`, checked
        as for a check of the node's file, and read through a descriptor opened
        without following a link) to `SERVICE_BINARY` under the root; any other
        release (of the Debian or RPM package) is left to its package manager.
        The copy's directories must be the release owner's."""
        try:
            var found = _archive_of(self.settings.root, release)
            if not found[1]:
                return
            var binary = release_binary(self.settings.root, self.settings.release_owner, release)
            var fd = open_binary(binary, self.settings.release_owner)
            install_service_binary(self.settings.root, self.settings.release_owner, fd.raw())
            _ = fd^
        except e:
            raise failure(
                PortKind.HOST,
                String("the binary of ", release, " cannot be put at ", SERVICE_BINARY, ": ", e),
            )

    def remove_binary(mut self) raises Done:
        """Removes the copy at `SERVICE_BINARY` and a temporary file beside
        it."""
        try:
            remove_service_binary(self.settings.root, self.settings.release_owner)
        except e:
            raise failure(PortKind.HOST, String(SERVICE_BINARY, " cannot be removed: ", e))

    def program(mut self, name: String) raises Done -> Optional[String]:
        """The path of the program `name` in the first of `/usr/sbin`,
        `/usr/bin`, `/sbin` and `/bin` that has it under the root, or none."""
        try:
            return program_path(self.settings.root, name)
        except e:
            raise failure(PortKind.HOST, String(e))

    def exists(mut self, path: String) raises Done -> Bool:
        """Whether something is at `path` under the root (a link is not
        followed)."""
        try:
            return path_exists(self.settings.root, path)
        except e:
            raise failure(PortKind.HOST, String(path, ": ", e))

    # ----------------------------------------------------------- the state dir

    def lock(mut self) raises Done:
        """Takes the state directory's lock without waiting: another holder is
        the `Done` of a `LOCKED`."""
        var taken = False
        try:
            taken = self._state.lock()
        except e:
            raise failure(PortKind.STATE, String(e))
        if not taken:
            raise PortError.locked().done()

    def unlock(mut self):
        """Lets the lock go."""
        self._state.unlock()

    def load(mut self) raises Done -> Optional[List[UInt8]]:
        """The bytes of the record, or none when there is none."""
        try:
            return self._state.load()
        except e:
            raise failure(PortKind.STATE, String(e))

    def save(mut self, bytes: Span[UInt8, _]) raises Done:
        """Replaces the record by `bytes`, whole."""
        try:
            self._state.save(bytes)
        except e:
            raise failure(PortKind.STATE, String(e))
