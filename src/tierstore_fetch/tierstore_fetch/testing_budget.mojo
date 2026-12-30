# =============================================================================
# testing_budget.mojo: the budget and the packs of the engine's tests.
#
# A port of the parts of crates/tierstore-fetch/tests/support/mod.rs that are
# not the upstream or the rig:
#
# - `TestBudget(permits)`: `permits` parts in flight. `acquire` takes
#   `max(parts, 1)` permits when that many are free, else none (the engine
#   keeps its askers in order and asks again); after `demand_free` a demand
#   charge takes none. Every charge asked and every observation is logged. The part size is the one a test set, else the
#   starting values of 4.4 (64 MiB for a pack over 512 MiB, else 32 MiB). It
#   is a handle: the test keeps a copy and reads the logs of the one the
#   engine owns.
# - `Pack`: a test pack, its spec and its bytes (`pattern`); `Pack.new` has
#   the SHA-256 of each 1 MiB cell as its digests, `Pack.etag` none.
# - The copies of the tests' locations: `hot`, `hot_clean`, `drive`, `cold`,
#   `degraded`, `location`, and `generation(b)`.
#
# A charge is logged when its asker first asks, granted or not, as the Rust
# budget logs it: the engine asks again for every waiting asker under the
# same number (`asker`), which is not logged twice.
# =============================================================================

from std.memory import ArcPointer

from crypto import sha256
from tierstore_cache import CELL_BYTES, PackId, PackRoot

from .budget import Budget, Charge, OBSERVATION_NETWORK, OBSERVATION_RESPONSE, Observation, Permit
from .ids import ByteRange, Class, Generation, Id16, NodeId
from .upstream import DeviceRef, Digest, Location, PackDigests, PackSpec, Source

comptime MIB = UInt64(1) << 20
"""One MiB: the size of a cell."""


# ---- The budget ----


struct _BudgetState(Movable):
    var free: Int
    var next_id: UInt64
    var part_size: Optional[UInt64]
    var charges: List[Charge]
    var observations: List[Observation]
    var refused: Int
    # The askers refused and not yet given a permit.
    var asking: List[UInt64]
    var demand_free: Bool

    def __init__(out self, permits: Int):
        self.free = permits
        self.next_id = 0
        self.part_size = None
        self.charges = List[Charge]()
        self.observations = List[Observation]()
        self.refused = 0
        self.asking = List[UInt64]()
        self.demand_free = False


struct TestBudget(Budget, Copyable, Movable):
    """A budget of a fixed number of permits that logs what it grants and
    hears (module header). Copies share the budget."""

    var _s: ArcPointer[_BudgetState]

    def __init__(out self, permits: Int):
        self._s = ArcPointer[_BudgetState](_BudgetState(permits))

    def set_part_size(self, p: UInt64):
        """The part size of every pack from now on."""
        self._s[].part_size = p

    def demand_free(self):
        """From now on a demand charge is granted at once and takes no
        permit (the `DemandFirst` budget of the Rust paths tests)."""
        self._s[].demand_free = True

    def add_permits(self, n: Int):
        """`n` more permits."""
        self._s[].free += n

    def free(self) -> Int:
        """The permits free now."""
        return self._s[].free

    def charges(self) -> List[Charge]:
        """The charges asked, in order (one per asker)."""
        return self._s[].charges.copy()

    def observations(self) -> List[Observation]:
        """What the engine told the budget, in order."""
        return self._s[].observations.copy()

    def refused(self) -> Int:
        """How often an `acquire` found too few permits."""
        return self._s[].refused

    # ---- Budget ----

    def acquire(mut self, asker: UInt64, charge: Charge) -> Optional[Permit]:
        var n = Int(max(charge.parts, UInt32(1)))
        if self._s[].demand_free and charge.class_ == Class.DEMAND:
            n = 0
        var at = -1
        for k in range(len(self._s[].asking)):
            if self._s[].asking[k] == asker:
                at = k
        if at < 0:
            self._s[].charges.append(charge.copy())
        if self._s[].free < n:
            self._s[].refused += 1
            if at < 0:
                self._s[].asking.append(asker)
            return None
        if at >= 0:
            _ = self._s[].asking.pop(at)
        self._s[].free -= n
        self._s[].next_id += 1
        return Permit(self._s[].next_id, UInt32(n))

    def release(mut self, permit: Permit):
        self._s[].free += Int(permit.count)

    def observe(mut self, observation: Observation):
        self._s[].observations.append(observation.copy())

    def part_size(self, pack_size: UInt64) -> UInt64:
        if self._s[].part_size:
            return self._s[].part_size.value()
        if pack_size > 512 * MIB:
            return 64 * MIB
        return 32 * MIB


def same_charge(a: Charge, b: Charge) -> Bool:
    """Whether two charges are equal: class, parts, devices and node."""
    if a.class_ != b.class_ or a.parts != b.parts or len(a.devices) != len(b.devices):
        return False
    for i in range(len(a.devices)):
        if a.devices[i] != b.devices[i]:
            return False
    if Bool(a.node) != Bool(b.node):
        return False
    return not a.node or a.node.value() == b.node.value()


@fieldwise_init
struct Response(Copyable, Equatable, Movable, Writable):
    """A response the budget was told of: its outcome and its first-byte
    time (none when no byte came)."""

    var outcome: UInt8
    var first_byte_ms: Optional[UInt32]

    def __eq__(self, other: Response) -> Bool:
        if self.outcome != other.outcome or Bool(self.first_byte_ms) != Bool(other.first_byte_ms):
            return False
        if self.first_byte_ms:
            return self.first_byte_ms.value() == other.first_byte_ms.value()
        return True

    def __ne__(self, other: Response) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write("(", self.outcome, ", ")
        if self.first_byte_ms:
            writer.write(self.first_byte_ms.value())
        else:
            writer.write("none")
        writer.write(")")


def responses_of(budget: TestBudget, device: DeviceRef) -> List[Response]:
    """The responses of `device` the budget was told of, in order."""
    var out = List[Response]()
    var seen = budget.observations()
    for i in range(len(seen)):
        if seen[i].kind == OBSERVATION_RESPONSE and seen[i].device == device:
            out.append(Response(seen[i].outcome, seen[i].first_byte_ms))
    return out^


def networks_of(budget: TestBudget, node: NodeId) -> List[UInt32]:
    """The network times per MiB of node `node` the budget was told of."""
    var out = List[UInt32]()
    var seen = budget.observations()
    for i in range(len(seen)):
        if seen[i].kind == OBSERVATION_NETWORK and seen[i].node and seen[i].node.value() == node:
            out.append(seen[i].ms_per_mib)
    return out^


# ---- The packs ----


def pattern(size: UInt64, seed: UInt8) -> List[UInt8]:
    """The bytes of a test pack: byte `i` is `UInt8(i) * 31 ^ UInt8(i >> 20)
    ^ seed`, so every cell differs."""
    var out = List[UInt8](capacity=Int(size))
    for i in range(Int(size)):
        out.append((UInt8(i & 0xFF) * 31) ^ UInt8((i >> 20) & 0xFF) ^ seed)
    return out^


def generation(b: UInt8) -> Generation:
    """The generation whose 16 bytes are all `b`."""
    return Id16.of(b)


def digests_of(bytes: List[UInt8]) -> List[Digest]:
    """The SHA-256 of each 1 MiB cell of `bytes`."""
    var out = List[Digest]()
    var at = 0
    while at < len(bytes):
        var end = min(at + Int(MIB), len(bytes))
        out.append(sha256(Span(bytes)[at:end]))
        at = end
    return out^


def same_digest(a: Digest, b: Digest) -> Bool:
    """Whether two digests are the same bytes."""
    for i in range(32):
        if a[i] != b[i]:
            return False
    return True


struct Pack(Copyable, Movable):
    """A pack of the tests: its spec and its bytes. Copies share the
    bytes."""

    var spec: PackSpec
    var _bytes: ArcPointer[List[UInt8]]

    def __init__(out self, var spec: PackSpec, var bytes: List[UInt8]):
        self.spec = spec^
        self._bytes = ArcPointer(bytes^)

    @staticmethod
    def new(key: String, size: UInt64, seed: UInt8) raises -> Pack:
        """A pack of `size` bytes under `key`, rooted at 32 bytes of `seed`,
        with the digests of its cells."""
        var bytes = pattern(size, seed)
        var digests = PackDigests(digests_of(bytes))
        var root = PackRoot.digest(List[UInt8](length=32, fill=seed))
        return Pack(PackSpec(PackId(key, root^), size, Optional[PackDigests](digests^)), bytes^)

    @staticmethod
    def etag(key: String, size: UInt64, seed: UInt8, g: Generation) raises -> Pack:
        """An object with no digests: its id is `(key, g)`."""
        var bytes = pattern(size, seed)
        var root = PackRoot.etag(g.bytes())
        return Pack(PackSpec(PackId(key, root^), size, Optional[PackDigests]()), bytes^)

    @staticmethod
    def with_digests(key: String, size: UInt64, seed: UInt8, var digests: List[Digest]) raises -> Pack:
        """A pack like `Pack.new` whose list has only `digests` (a short
        list: a cell past it has none)."""
        var bytes = pattern(size, seed)
        var root = PackRoot.digest(List[UInt8](length=32, fill=seed))
        return Pack(PackSpec(PackId(key, root^), size, Optional[PackDigests](PackDigests(digests^))), bytes^)

    def key(self) -> String:
        """The pack's key."""
        return self.spec.id.key

    def id(self) -> PackId:
        """The pack's id."""
        return self.spec.id.copy()

    def size(self) -> UInt64:
        """The pack's size."""
        return self.spec.size

    def range(self, offset: UInt64, len: UInt64) -> ByteRange:
        """The bytes `offset` to `offset + len - 1`."""
        return ByteRange(offset, len)

    def all(self) -> ByteRange:
        """Every byte of the pack."""
        return ByteRange(0, self.spec.size)

    def bytes(self) -> List[UInt8]:
        """All the pack's bytes."""
        return self._bytes[].copy()

    def slice(self, offset: UInt64, len: UInt64) -> List[UInt8]:
        """The bytes `offset` to `offset + len - 1`."""
        var out = List[UInt8](capacity=Int(len))
        for i in range(Int(offset), Int(offset + len)):
            out.append(self._bytes[][i])
        return out^

    def byte_at(self, i: Int) -> UInt8:
        """Byte `i`."""
        return self._bytes[][i]


# ---- The copies of the tests' locations ----


def hot(node: UInt8, len: UInt64) -> Source:
    """A hot copy of `len` bytes on node `node`."""
    return Source.hot(node, len)


def hot_clean(node: UInt8, len: UInt64) -> Source:
    """A promoted copy of `len` bytes on node `node`."""
    return Source.hot_clean(node, len)


def hot_dev(node: UInt8) -> DeviceRef:
    """The hot device of node `node`."""
    return DeviceRef.hot(node)


def drive(node: UInt8, d: UInt8) -> DeviceRef:
    """Drive `d` (16 bytes of `d`) of node `node`."""
    return DeviceRef.drive_of(node, Id16.of(d))


def cold(node: UInt8, d: UInt8, offset: UInt64, len: UInt64) -> Source:
    """A cold extent of `len` object bytes from `offset` on drive `d` of
    node `node`."""
    return Source.cold(node, d, offset, len)


def degraded(node: UInt8, sources: List[DeviceRef], offset: UInt64, len: UInt64) -> Source:
    """A degraded read by node `node` of the drives `sources`."""
    return Source.degraded(node, sources.copy(), offset, len)


def location(g: Generation, size: UInt64, var sources: List[Source]) -> Location:
    """The location of an object of `size` bytes at generation `g` with
    `sources`, no conflicts."""
    return Location.of(g, size, sources^)
