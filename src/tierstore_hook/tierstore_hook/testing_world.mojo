# =============================================================================
# testing_world.mojo: the world of the fake machine in `testing.mojo`: the two
# instances' units, their markers, the binary the units run, the link
# `current`, the node's file, the record, the log of the calls and the switches
# that make a call fail, with the model of what systemd does when it starts a
# unit (the Rust release's systemd_tests/fake.rs and fake_unit.rs,
# crates/tierstore/src/server/update_hook/).
# =============================================================================

from std.collections import Dict, Optional
from toml import parse_toml

from .ports import (
    CACHE_HANDOFF_CAPABILITY,
    HANDOFF_CAPABILITY,
    Instance,
    LOCAL_CACHE_TABLE,
    PortError,
    PortKind,
    UnitState,
)
from .report import Done


struct Unit(Copyable, Movable):
    """One instance's unit in the world."""

    var state: UnitState
    """What systemd says of the unit."""
    var release: Optional[String]
    """The release of the binary it runs."""
    var serving: Bool
    """Whether it answers on the public port."""
    var left: UInt32
    """While draining: the `state` looks that still see it running."""

    def __init__(out self, state: UnitState, var release: Optional[String], serving: Bool, left: UInt32):
        self.state = state
        self.release = release^
        self.serving = serving
        self.left = left

    @staticmethod
    def off() -> Unit:
        """A unit that does not run."""
        return Unit(UnitState.INACTIVE, Optional[String](), False, UInt32(0))


def ix(instance: Instance) -> Int:
    """The place of `instance` in the world's lists."""
    if instance == Instance.A:
        return 0
    return 1


def matches(prefix: Optional[String], what: String) -> Bool:
    """Whether `what` starts with the prefix, when there is one."""
    if not prefix:
        return False
    return what.startswith(prefix.value())


def with_prefix(line: String, prefixes: List[String]) -> Bool:
    """Whether `line` starts with one of `prefixes`."""
    for prefix in prefixes:
        if line.startswith(prefix):
            return True
    return False


struct FakeWorld(Movable):
    """Everything the fake machine holds, with the model of a unit start. The
    fields are read and set by `FakeSystemd` and its tests' set-up."""

    var units: List[Unit]
    var markers: List[Bool]
    """The start markers of the two instances."""
    var installed: Optional[String]
    """The release whose binary is at `SERVICE_BINARY`: the hook put it there,
    or the unit's `ExecStartPre=` did."""
    var current: Optional[String]
    """The release hostkeeper's link `current` names: what the root
    `ExecStartPre=` of the unit installs."""
    var config: Optional[String]
    var capabilities: Dict[String, List[String]]
    var refusals: Dict[String, String]
    var mute: List[String]
    var record: Optional[List[UInt8]]
    var busy: Bool
    var now: UInt64
    var log: List[String]
    var calls: Int
    var halt_from: Optional[Int]
    var fail_prefix: Optional[String]
    var late_prefix: Optional[String]
    var drain_looks: UInt32
    var takeover_looks: UInt32
    """How many looks at `/readyz` a new instance of a hand-over takes to open
    its cache and take the sockets; the old instance answers them."""
    var taking: Bool
    """A hand-over is under way: the new instance, the old one and the looks
    left before the new one takes the sockets."""
    var taking_new: Instance
    var taking_old: Instance
    var taking_left: UInt32
    var fs_units: List[UnitState]
    """The units of `tierstore-fs`, only looked at."""
    var fs_markers: List[Bool]
    var programs: List[String]
    """The programs of the host, each in `/usr/sbin`."""
    var files: List[String]
    var lookups: List[String]

    def __init__(out self):
        """An empty world: no instance runs, no marker, no binary, no record, no
        file, no capability."""
        self.units = List[Unit]()
        self.units.append(Unit.off())
        self.units.append(Unit.off())
        self.markers = [False, False]
        self.installed = Optional[String]()
        self.current = Optional[String]()
        self.config = Optional[String]()
        self.capabilities = Dict[String, List[String]]()
        self.refusals = Dict[String, String]()
        self.mute = List[String]()
        self.record = Optional[List[UInt8]]()
        self.busy = False
        self.now = 0
        self.log = List[String]()
        self.calls = 0
        self.halt_from = Optional[Int]()
        self.fail_prefix = Optional[String]()
        self.late_prefix = Optional[String]()
        self.drain_looks = 0
        self.takeover_looks = 0
        self.taking = False
        self.taking_new = Instance.A
        self.taking_old = Instance.B
        self.taking_left = 0
        self.fs_units = [UnitState.INACTIVE, UnitState.INACTIVE]
        self.fs_markers = [False, False]
        self.programs = List[String]()
        self.files = List[String]()
        self.lookups = List[String]()

    def logged(self, prefixes: List[String]) -> List[String]:
        """The log lines that start with one of `prefixes`, in order."""
        var out = List[String]()
        for line in self.log:
            if with_prefix(line, prefixes):
                out.append(line.copy())
        return out^

    def serving_release(self) -> Optional[String]:
        """The release of the first instance that serves and is active."""
        for instance in Instance.all():
            ref unit = self.units[ix(instance)]
            if unit.serving and unit.state == UnitState.ACTIVE and unit.release:
                return unit.release.copy()
        return None

    def count(mut self, what: String, kind: PortKind) raises Done -> Bool:
        """Counts and logs one call, and says whether it is to fail after its
        effect. A call that is to fail without effect raises."""
        self.calls += 1
        var n = self.calls
        var refused = matches(self.fail_prefix, what)
        if self.halt_from and n >= self.halt_from.value():
            refused = True
        var late = matches(self.late_prefix, what)
        self.log.append(what)
        if refused:
            raise PortError.failed(kind, "injected failure").done()
        return late

    def after(self, late: Bool, kind: PortKind) raises Done:
        """The failure of a call whose effect has happened, if it is to
        fail."""
        if late:
            raise PortError.failed(kind, "injected failure after its effect").done()

    def fail_start(mut self, instance: Instance, why: String):
        """The unit of `instance` fails to start, for `why`."""
        self.log.append(String("failed ", instance.letter(), ": ", why))
        self.units[ix(instance)] = Unit(UnitState.FAILED, Optional[String](), False, UInt32(0))

    def run_start_pre(mut self) -> Optional[String]:
        """Runs the `ExecStartPre=` commands of the unit: the root install of
        the binary of the release `current` names, then the check of the
        node's file by the installed copy. The reason of the first that fails,
        none when both succeed."""
        if not self.current:
            return Optional[String]("current names no release")
        var current = self.current.value()
        self.log.append(String("unit.pre install-binary ", current))
        self.installed = Optional[String](current)
        var release = self.installed.value()
        var line = self.refusals.get(release)
        if line:
            return Optional[String](String(release, " refuses the file: ", line.value()))
        return None

    def capable(self, release: String, with_cache: Bool) -> Bool:
        """Whether `release` lists the hand-over words the node's file needs."""
        var words = self.capabilities.get(release)
        if not words:
            return False
        var has_base = False
        var has_cache = False
        for word in words.value():
            if word == HANDOFF_CAPABILITY:
                has_base = True
            if word == CACHE_HANDOFF_CAPABILITY:
                has_cache = True
        return has_base and (not with_cache or has_cache)

    def can_hand_over(self, old: Optional[String], new: String) -> Bool:
        """Whether the hand-over works between the releases of the two
        instances. A configuration with a `[local_cache]` table is a cache
        shape, which hands over only between releases that list the cache word
        too; a node with no configuration cannot start a successor that takes
        the sockets."""
        if not self.config or not old:
            return False
        var with_cache = False
        try:
            var table = parse_toml(self.config.value().as_bytes())
            with_cache = table.has(LOCAL_CACHE_TABLE)
        except:
            with_cache = False
        return self.capable(old.value(), with_cache) and self.capable(new, with_cache)

    def hand_over(mut self, old: Instance):
        """`old` gives its sockets away and drains."""
        var release = self.units[ix(old)].release.copy()
        self.units[ix(old)] = Unit(UnitState.DEACTIVATING, release^, False, self.drain_looks)

    def tick_takeover(mut self):
        """One look at `/readyz` during a hand-over under way: the old instance
        answers the looks left, and the first look after them finds the new
        instance holding the sockets."""
        if not self.taking:
            return
        if self.taking_left > 0:
            self.taking_left -= 1
            return
        self.taking = False
        self.units[ix(self.taking_new)].serving = True
        var old = self.taking_old
        self.hand_over(old)

    def start_unit(mut self, instance: Instance):
        """systemd starting `instance`: no condition holds it back; the
        commands of `ExecStartPre=` run, then the program of `ExecStart=` as
        the service account, which reaches only the copy at `SERVICE_BINARY`."""
        if self.units[ix(instance)].state == UnitState.ACTIVE:
            return
        var why = self.run_start_pre()
        if why:
            self.fail_start(instance, why.value())
            return
        var release = self.installed.value()
        var old = Optional[Instance]()
        for other in Instance.all():
            ref unit = self.units[ix(other)]
            if other != instance and unit.serving and unit.state == UnitState.ACTIVE:
                old = Optional[Instance](other)
                break
        if not old:
            self.units[ix(instance)] = Unit(UnitState.ACTIVE, Optional[String](release), True, UInt32(0))
            return
        var previous = old.value()
        var old_release = self.units[ix(previous)].release.copy()
        if not self.can_hand_over(old_release, release):
            self.fail_start(instance, "cannot bind: the other instance serves")
            return
        if self.takeover_looks > 0:
            # Still opening its cache: running, not serving; the old instance
            # answers.
            self.units[ix(instance)] = Unit(UnitState.ACTIVE, Optional[String](release), False, UInt32(0))
            self.taking = True
            self.taking_new = instance
            self.taking_old = previous
            self.taking_left = self.takeover_looks
        else:
            self.units[ix(instance)] = Unit(UnitState.ACTIVE, Optional[String](release), True, UInt32(0))
            self.hand_over(previous)

