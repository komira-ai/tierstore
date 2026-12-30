# =============================================================================
# ports.mojo: what the steps of the systemd arm do to the machine, as ports
# (the Rust release's crates/tierstore/src/server/update_hook/ports.rs, the
# systemd arm's part, and the constants of update_hook/mod.rs the steps use).
#
# The two systemd instances of the service's template and their start markers
# (and, only looked at, those of the earlier second template), the programs
# and files a first install looks for, the instances' HTTP answers, and the
# state directory with its lock. The Rust release has one trait for each;
# here they are ONE trait, `SystemdPorts`, with the looks at the service's
# HTTP answers (and the pause between two looks, and the clock) in `Answers`.
# A step takes a `SystemdPorts` and never reaches for the machine itself.
# Tests keep the machine's world in a fake. Nothing here reads an environment
# variable.
#
# A port that changes something is idempotent: starting a running instance,
# stopping a stopped one and removing an absent marker are not errors. A port
# method raises the `Done` of its `PortError` when it fails.
# =============================================================================

from .plain import join_path
from .report import Done, Reason

comptime PUBLIC_PORT: UInt16 = 9300
"""The port the service serves on, through both instances alike."""
comptime STATE_DIR = "/var/lib/tierstore-hook"
"""The hook's own state directory: the record and its lock."""
comptime MARKER_DIR = "/var/lib/tierstore"
"""The directory of the start markers of the systemd instances."""
comptime SERVICE_ACCOUNT = "tierstore"
"""The account the service runs as: the template's `User=`."""
comptime RELEASE_BINARY = "bin/tierstore"
"""The binary of a release, under its version directory."""
comptime PACKAGE_RELEASE_BINARY = "tree/usr/libexec/tierstore/tierstore"
"""The binary of a release of the Debian or RPM package, under its version
directory."""
comptime VOLUME_UNIT_IN_RELEASE = "tree/usr/lib/systemd/system/tierstore-cache-volume.service"
"""The cache volume's unit in a release of the Debian or RPM package, under its
version directory."""
comptime SERVICE_BINARY = "/usr/local/libexec/tierstore/tierstore"
"""Where the units of the archive package run the binary from."""
comptime HANDOFF_CAPABILITY = "handoff-socket-v1"
"""The capability of a release that offers and takes listening sockets over
`server.handoff_socket`."""
comptime CACHE_HANDOFF_CAPABILITY = "handoff-cache-v1"
"""The capability of a release whose cache node and storage node with
`[local_cache]` hand their sockets over too."""
comptime HANDOFF_STATE_DIR_CAPABILITY = "handoff-state-dir-v1"
"""The capability of a release whose `server.handoff_socket` defaults to
`handoff.sock` in the service's state directory."""
comptime HANDOFF_SERVICE_CAPABILITY = "handoff-service-v1"
"""The capability of a release whose cache node with an `fs` interface hands
its mount over with its sockets."""
comptime HANDOFF_EXEC_CAPABILITY = "handoff-exec-v1"
"""The capability of a release whose cache node hands over to the next image of
its program on SIGUSR2."""
comptime HOT_STORE_TABLE = "hot_store"
"""The table of the configuration that holds the hot tier."""
comptime DIR_TIER_KIND = "dir"
"""The `kind` of a tier that is a directory of the file system."""
comptime LOCAL_CACHE_TABLE = "local_cache"
"""The table of the configuration that makes a node one with a local cache."""
comptime HANDOFF_SOCKET_KEY = "handoff_socket"
"""The configuration key of the hand-over socket, in the `[server]` table."""
comptime GUARD_FILE = "/etc/tierstore/guard.nft"
"""The file of the node's firewall guard."""
comptime NFT_PROGRAM = "/usr/sbin/nft"
"""The program that loads the guard."""
comptime MKFS_XFS = "mkfs.xfs"
"""The program a first install waits for, to format a new cache volume."""


struct PortKind(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Which port failed."""

    var _id: UInt8

    comptime UNITS = PortKind(id=UInt8(0))
    """The systemd units."""
    comptime MARKERS = PortKind(id=UInt8(1))
    """The start markers of the instances."""
    comptime LAUNCHD = PortKind(id=UInt8(2))
    """The launchd job."""
    comptime INSTANCES = PortKind(id=UInt8(3))
    """The instances' HTTP answers."""
    comptime HOST = PortKind(id=UInt8(4))
    """What the host says of itself."""
    comptime STATE = PortKind(id=UInt8(5))
    """The state directory."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: PortKind) -> Bool:
        return self._id == other._id

    def __ne__(self, other: PortKind) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """The port's name: `units`, `markers`, `launchd`, `instances`, `host`
        or `state`."""
        if self._id == 0:
            writer.write("units")
        elif self._id == 1:
            writer.write("markers")
        elif self._id == 2:
            writer.write("launchd")
        elif self._id == 3:
            writer.write("instances")
        elif self._id == 4:
            writer.write("host")
        else:
            writer.write("state")


struct PortError(Copyable, Movable, Writable):
    """Why a port could not do what was asked of it: another step holds the
    lock (`busy`), or the call of `kind` failed with `message`."""

    var busy: Bool
    """Another step holds the lock of the state directory."""
    var kind: PortKind
    """Which port failed (of a failure; `STATE` of a busy lock)."""
    var message: String
    """What the port said (empty of a busy lock)."""

    def __init__(out self, busy: Bool, kind: PortKind, var message: String):
        self.busy = busy
        self.kind = kind
        self.message = message^

    @staticmethod
    def locked() -> PortError:
        """Another step holds the lock of the state directory."""
        return PortError(True, PortKind.STATE, String())

    @staticmethod
    def failed(kind: PortKind, message: String) -> PortError:
        """A failure of `kind`."""
        return PortError(False, kind, message)

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's message."""
        if self.busy:
            writer.write("another step holds the lock of the state directory")
        else:
            writer.write(self.kind, ": ", self.message)

    def done(self) -> Done:
        """The end of the step this error is: `locked` for a busy lock,
        `unit_failed` for the units, `state_io` for the markers and the state
        directory, `host_failed` for the instances and the host. The detail is
        the message."""
        var reason = Reason.LOCKED
        if not self.busy:
            if self.kind == PortKind.UNITS or self.kind == PortKind.LAUNCHD:
                reason = Reason.UNIT_FAILED
            elif self.kind == PortKind.MARKERS or self.kind == PortKind.STATE:
                reason = Reason.STATE_IO
            else:
                reason = Reason.HOST_FAILED
        return Done.fail(reason, String(self))


struct Instance(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """One of the two instances of a systemd template, `tierstore@.service`
    or `tierstore-fs@.service`."""

    var _id: UInt8

    comptime A = Instance(id=UInt8(0))
    """`tierstore@a.service`."""
    comptime B = Instance(id=UInt8(1))
    """`tierstore@b.service`."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Instance) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Instance) -> Bool:
        return self._id != other._id

    @staticmethod
    def all() -> List[Instance]:
        """Both instances."""
        var both = List[Instance]()
        both.append(Instance.A)
        both.append(Instance.B)
        return both^

    def letter(self) -> String:
        """The instance name, `%i` of the template: `a` or `b`."""
        if self._id == 0:
            return "a"
        return "b"

    def other(self) -> Instance:
        """The other instance."""
        if self._id == 0:
            return Instance.B
        return Instance.A

    @staticmethod
    def from_letter(word: String) -> Optional[Instance]:
        """The instance `word` names (`a` or `b`), or none."""
        if word == "a":
            return Optional(Instance.A)
        if word == "b":
            return Optional(Instance.B)
        return Optional[Instance]()

    def write_to[W: Writer](self, mut writer: W):
        """The instance's letter."""
        writer.write(self.letter())


struct Family(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """One of the two systemd templates the hook knows. Each has the instances
    `a` and `b`."""

    var _id: UInt8

    comptime STORE = Family(id=UInt8(0))
    """`tierstore@.service`, the service."""
    comptime FS = Family(id=UInt8(1))
    """`tierstore-fs@.service`, the second unit of the earlier two-process
    layout. The hook only looks at it, for the refusal of a node that still
    runs it: it never starts or stops it, and sets or clears none of its
    markers."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Family) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Family) -> Bool:
        return self._id != other._id

    def unit(self, instance: Instance) -> String:
        """The unit of `instance`: `tierstore@a.service` or
        `tierstore-fs@a.service`."""
        if self._id == 0:
            return String("tierstore@", instance.letter(), ".service")
        return String("tierstore-fs@", instance.letter(), ".service")

    def marker_file(self, instance: Instance) -> String:
        """The file name of `instance`'s start marker, `run-a` or `run-fs-a`:
        the name the `ConditionPathExists=` of the template gives with `%i`."""
        if self._id == 0:
            return String("run-", instance.letter())
        return String("run-fs-", instance.letter())

    def write_to[W: Writer](self, mut writer: W):
        """`store` or `fs`."""
        if self._id == 0:
            writer.write("store")
        else:
            writer.write("fs")


def marker_path(instance: Instance) -> String:
    """The start marker of `instance`, in `MARKER_DIR`: the path the
    template's `ConditionPathExists=` names with `%i`."""
    return join_path(MARKER_DIR, Family.STORE.marker_file(instance))


struct UnitState(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What systemd says of a unit (`ActiveState`)."""

    var _id: UInt8

    comptime ACTIVE = UnitState(id=UInt8(0))
    """`active` (or `reloading`): its process runs."""
    comptime ACTIVATING = UnitState(id=UInt8(1))
    """`activating`: it is starting, or waiting to be started again."""
    comptime DEACTIVATING = UnitState(id=UInt8(2))
    """`deactivating`: it is stopping."""
    comptime INACTIVE = UnitState(id=UInt8(3))
    """`inactive`: no process; a start whose condition failed leaves it so."""
    comptime FAILED = UnitState(id=UInt8(4))
    """`failed`: no process; it ended badly."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: UnitState) -> Bool:
        return self._id == other._id

    def __ne__(self, other: UnitState) -> Bool:
        return self._id != other._id

    def running(self) -> Bool:
        """Whether a process of the unit may run: active, activating or
        deactivating."""
        return self._id <= 2

    def debug_name(self) -> String:
        """The name as Rust's `{:?}` writes it: `Active`, `Activating`,
        `Deactivating`, `Inactive` or `Failed`."""
        if self._id == 0:
            return "Active"
        if self._id == 1:
            return "Activating"
        if self._id == 2:
            return "Deactivating"
        if self._id == 3:
            return "Inactive"
        return "Failed"

    def write_to[W: Writer](self, mut writer: W):
        """The name, as `debug_name` gives it."""
        writer.write(self.debug_name())


struct Reply(Copyable, Movable):
    """What a GET on the service's public port was answered."""

    var status: UInt16
    """The HTTP status."""
    var body: String
    """The body, as text."""

    def __init__(out self, status: UInt16, body: String):
        self.status = status
        self.body = body


trait Answers:
    """What the looks at the service need: its HTTP answers, a pause between
    two looks, and the clock. A fake gives them from a world in memory."""

    def get(mut self, port: UInt16, path: String) raises Done -> Reply:
        """The answer of the service on `port` to a GET of `path`. No answer
        raises the `Done` of a `HOST_FAILED`."""
        ...

    def pause_ms(mut self, ms: UInt64):
        """Waits `ms` milliseconds (a fake moves its clock instead)."""
        ...

    def now_ms(self) -> UInt64:
        """The clock, in milliseconds since an epoch of the port's choosing."""
        ...


trait SystemdPorts(Answers, Movable, Deinitable):
    """Everything a step of the systemd arm may touch; one method for each
    call of the Rust release's ports. Every one that can fail raises the
    `Done` of its `PortError`."""

    def start(mut self, instance: Instance) raises Done:
        """Starts the instance's unit and returns when systemd has started
        it. A start of a unit that runs is no change."""
        ...

    def stop(mut self, instance: Instance) raises Done:
        """Stops the instance's unit and returns when its process has exited
        (the drain included)."""
        ...

    def state(mut self, instance: Instance) raises Done -> UnitState:
        """What systemd says of the instance's unit."""
        ...

    def marker_present(mut self, instance: Instance) raises Done -> Bool:
        """Whether the instance's start marker is there."""
        ...

    def set_marker(mut self, instance: Instance) raises Done:
        """Makes the instance's start marker; one already there is no
        change."""
        ...

    def clear_marker(mut self, instance: Instance) raises Done:
        """Removes the instance's start marker; an absent one is no change."""
        ...

    def fs_state(mut self, instance: Instance) raises Done -> UnitState:
        """What systemd says of the instance's `tierstore-fs@` unit: looked at
        only."""
        ...

    def fs_marker_present(mut self, instance: Instance) raises Done -> Bool:
        """Whether the instance's `run-fs-` marker is there: looked at only."""
        ...

    def config(mut self, path: String) raises Done -> Optional[String]:
        """The text of the node's file at `path`, or none when there is no
        file."""
        ...

    def capabilities(mut self, release: String) raises Done -> List[String]:
        """The capabilities the release's binary lists
        (`--capabilities`)."""
        ...

    def check_config(mut self, release: String, config: String) raises Done -> Optional[String]:
        """Asks the release's binary to check the node's file at `config`:
        none when it takes it, else what it said."""
        ...

    def install_binary(mut self, release: String) raises Done:
        """Puts the binary of `release` where the units run it."""
        ...

    def remove_binary(mut self) raises Done:
        """Removes the copy of the binary `install_binary` made."""
        ...

    def program(mut self, name: String) raises Done -> Optional[String]:
        """The path of the program `name` on the host, or none."""
        ...

    def exists(mut self, path: String) raises Done -> Bool:
        """Whether something is at `path`."""
        ...

    def lock(mut self) raises Done:
        """Takes the state directory's lock, held until `unlock`. When another
        step holds it, raises the `Done` of a `LOCKED`."""
        ...

    def unlock(mut self):
        """Lets the state directory's lock go."""
        ...

    def load(mut self) raises Done -> Optional[List[UInt8]]:
        """The bytes of the record, or none when there is none."""
        ...

    def save(mut self, bytes: Span[UInt8, _]) raises Done:
        """Writes the record, whole, and makes it durable."""
        ...
