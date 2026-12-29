# =============================================================================
# upstream.mojo: where an object's bytes are and how the upstream answers.
#
# A port of the types of crates/tierstore-fetch-api/src/upstream.rs and of
# `PackSpec`, `PackDigests` and `WaitOutcome` (engine.rs): devices, the
# copies of an object (`Source`) and its location, what LOCATE answers, the
# drive signals a response carries, the errors of a part, a part's request,
# and the pack an engine fills. The upstream itself is the engine's caller: the
# engine asks it through actions (action.mojo).
# =============================================================================

from std.memory import ArcPointer

from tierstore_cache import PackId

from .ids import ByteRange, Class, ClientId, DriveId, Generation, Id16, NodeId, Rank

comptime DEVICE_HOT = UInt8(0)
"""A hot device: the NVMe of a storage node."""
comptime DEVICE_DRIVE = UInt8(1)
"""A cold drive of a storage node."""


struct DeviceRef(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A device that serves parts: a node's hot device or one of its
    drives."""

    var kind: UInt8
    var node: NodeId
    var drive: DriveId

    def __init__(out self, kind: UInt8, node: NodeId, drive: DriveId):
        self.kind = kind
        self.node = node
        self.drive = drive

    @staticmethod
    def hot(node: UInt8) -> DeviceRef:
        """The hot device of `node`."""
        return DeviceRef(DEVICE_HOT, NodeId(node), Id16.of(0))

    @staticmethod
    def drive_of(node: UInt8, drive: DriveId) -> DeviceRef:
        """Drive `drive` of `node`."""
        return DeviceRef(DEVICE_DRIVE, NodeId(node), drive)

    def node_id(self) -> NodeId:
        """The node the device is in."""
        return self.node

    def __eq__(self, other: DeviceRef) -> Bool:
        return self.kind == other.kind and self.node == other.node and self.drive == other.drive

    def __ne__(self, other: DeviceRef) -> Bool:
        return not self == other

    def __lt__(self, other: DeviceRef) -> Bool:
        """The order of the Rust `DeviceRef`: hot before drive, then node,
        then drive."""
        if self.kind != other.kind:
            return self.kind < other.kind
        if self.node.value != other.node.value:
            return self.node.value < other.node.value
        return self.drive < other.drive

    def write_to[W: Writer](self, mut writer: W):
        """`hot(N)` or `drive(N, <hex>)`."""
        if self.kind == DEVICE_HOT:
            writer.write("hot(", self.node.value, ")")
        else:
            writer.write("drive(", self.node.value, ", ", self.drive, ")")


comptime SOURCE_HOT_CLEAN = UInt8(0)
"""A promoted copy: a hint, listed first, never durable."""
comptime SOURCE_HOT = UInt8(1)
"""A hot copy in a node's segment file."""
comptime SOURCE_COLD = UInt8(2)
"""A cold extent: a shard of a block on a drive."""
comptime SOURCE_DEGRADED = UInt8(3)
"""A degraded read: a node rebuilds a block from its source drives."""


struct Source(Copyable, Equatable, Movable, Writable):
    """One copy of (a range of) an object: the device that serves it, its
    kind, and the object bytes it holds (`extent`)."""

    var device: DeviceRef
    var kind: UInt8
    """One of `SOURCE_*`."""
    var name: String
    """The file of a hot copy, the shard of a cold one; empty for a
    degraded read."""
    var offset: UInt64
    """The copy's offset in its file, shard or block."""
    var block: UInt64
    """The block of a cold or degraded source; 0 otherwise."""
    var sources: List[DeviceRef]
    """The source drives of a degraded read; empty otherwise."""
    var extent: ByteRange
    """The object bytes the copy holds."""

    def __init__(
        out self,
        device: DeviceRef,
        kind: UInt8,
        name: String,
        offset: UInt64,
        block: UInt64,
        var sources: List[DeviceRef],
        extent: ByteRange,
    ):
        self.device = device
        self.kind = kind
        self.name = name
        self.offset = offset
        self.block = block
        self.sources = sources^
        self.extent = extent

    @staticmethod
    def hot(node: UInt8, len: UInt64) -> Source:
        """A hot copy of bytes 0 to `len - 1` in `seg-<node>` of node
        `node`."""
        return Source(
            DeviceRef.hot(node), SOURCE_HOT, String("seg-", node), 0, 0, List[DeviceRef](), ByteRange(0, len)
        )

    @staticmethod
    def hot_clean(node: UInt8, len: UInt64) -> Source:
        """A promoted copy of bytes 0 to `len - 1` in `cache-<node>` of node
        `node`."""
        return Source(
            DeviceRef.hot(node),
            SOURCE_HOT_CLEAN,
            String("cache-", node),
            0,
            0,
            List[DeviceRef](),
            ByteRange(0, len),
        )

    @staticmethod
    def cold(node: UInt8, drive: UInt8, offset: UInt64, len: UInt64) -> Source:
        """A cold extent of `len` object bytes from `offset`, block `drive`
        in shard `shard-<drive>` of drive `drive` (every byte `drive`) of
        node `node`."""
        return Source(
            DeviceRef.drive_of(node, Id16.of(drive)),
            SOURCE_COLD,
            String("shard-", drive),
            0,
            UInt64(drive),
            List[DeviceRef](),
            ByteRange(offset, len),
        )

    @staticmethod
    def degraded(node: UInt8, var drives: List[DeviceRef], offset: UInt64, len: UInt64) -> Source:
        """A degraded read by node `node` of `len` object bytes from
        `offset`, from the drives `drives` (block 99)."""
        return Source(DeviceRef.hot(node), SOURCE_DEGRADED, String(), 0, 99, drives^, ByteRange(offset, len))

    def charge(self) -> UInt32:
        """The budget permits a part from this source takes: one per source
        drive of a degraded read, else one."""
        if self.kind == SOURCE_DEGRADED:
            return UInt32(len(self.sources))
        return 1

    def is_hot(self) -> Bool:
        """Whether the source is a hot or a promoted copy."""
        return self.kind == SOURCE_HOT or self.kind == SOURCE_HOT_CLEAN

    def __eq__(self, other: Source) -> Bool:
        if (
            self.device != other.device
            or self.kind != other.kind
            or self.name != other.name
            or self.offset != other.offset
            or self.block != other.block
            or self.extent != other.extent
            or len(self.sources) != len(other.sources)
        ):
            return False
        for i in range(len(self.sources)):
            if self.sources[i] != other.sources[i]:
                return False
        return True

    def __ne__(self, other: Source) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The device, the kind and the extent."""
        writer.write(self.device, " kind ", self.kind, " ", self.name, " ", self.extent)


struct Location(Copyable, Movable):
    """Where an object is: its generation and size, and every copy of it,
    best first."""

    var generation: Generation
    var size: Optional[UInt64]
    var sources: List[Source]
    var conflicts: List[Generation]
    """Other generations the key also holds (a write in flight)."""

    def __init__(
        out self,
        generation: Generation,
        size: Optional[UInt64],
        var sources: List[Source],
        var conflicts: List[Generation],
    ):
        self.generation = generation
        self.size = size
        self.sources = sources^
        self.conflicts = conflicts^

    @staticmethod
    def of(generation: Generation, size: UInt64, var sources: List[Source]) -> Location:
        """A location of `size` bytes with no conflicts (the tests'
        `location`)."""
        return Location(generation, Optional[UInt64](size), sources^, List[Generation]())


comptime LOCATED_FOUND = UInt8(0)
"""LOCATE found the object."""
comptime LOCATED_DEFINITIVE_MISS = UInt8(1)
"""No node has the object, and every node answered."""
comptime LOCATED_NOT_DEFINITIVE = UInt8(2)
"""No copy found, but the miss is not definitive."""

comptime NOT_DEFINITIVE_INDEXING = UInt8(0)
"""A node is still indexing."""
comptime NOT_DEFINITIVE_TOO_FEW_ANSWERS = UInt8(1)
"""Too few nodes answered."""


struct Located(Copyable, Movable):
    """What LOCATE answered: `LOCATED_*`, with the location when found and
    the reason (`NOT_DEFINITIVE_*`) when not definitive."""

    var kind: UInt8
    var reason: UInt8
    var location: Optional[Location]

    def __init__(out self, kind: UInt8, reason: UInt8, var location: Optional[Location]):
        self.kind = kind
        self.reason = reason
        self.location = location^

    @staticmethod
    def found(var location: Location) -> Located:
        """The object is at `location`."""
        return Located(LOCATED_FOUND, 0, Optional[Location](location^))

    @staticmethod
    def definitive_miss() -> Located:
        """No node has the object."""
        return Located(LOCATED_DEFINITIVE_MISS, 0, Optional[Location]())

    @staticmethod
    def not_definitive(reason: UInt8) -> Located:
        """No copy found yet, for `reason`."""
        return Located(LOCATED_NOT_DEFINITIVE, reason, Optional[Location]())


comptime DRIVE_UP = UInt8(0)
comptime DRIVE_INDEXING = UInt8(1)
comptime DRIVE_STALLED = UInt8(2)
comptime DRIVE_SUSPECT = UInt8(3)
comptime DRIVE_DOWN = UInt8(4)
comptime DRIVE_FAILED = UInt8(5)
comptime DRIVE_DRAIN = UInt8(6)
comptime DRIVE_OUT = UInt8(7)


def is_load_signal(state: UInt8) -> Bool:
    """Whether a `503` from a drive in `state` says it is loaded: not when
    it is `stalled` or `indexing`."""
    return state != DRIVE_STALLED and state != DRIVE_INDEXING


@fieldwise_init
struct DriveSignals(Copyable, ImplicitlyCopyable, Movable):
    """What a storage node says about the drive that served a response:
    its queue wait, service time, queue length and state, each when said."""

    var queue_wait_ms: Optional[UInt32]
    var service_ms: Optional[UInt32]
    var drive_queue: Optional[UInt32]
    var drive_state: Optional[UInt8]
    """One of `DRIVE_*`."""

    @staticmethod
    def none() -> DriveSignals:
        """Signals that say nothing."""
        return DriveSignals(
            Optional[UInt32](), Optional[UInt32](), Optional[UInt32](), Optional[UInt8]()
        )

    @staticmethod
    def queue_wait(ms: UInt32) -> DriveSignals:
        """Signals that say only the queue wait."""
        var s = DriveSignals.none()
        s.queue_wait_ms = Optional[UInt32](ms)
        return s

    @staticmethod
    def drive_queue_of(n: UInt32) -> DriveSignals:
        """Signals that say only the drive's queue length."""
        var s = DriveSignals.none()
        s.drive_queue = Optional[UInt32](n)
        return s

    @staticmethod
    def state(state: UInt8) -> DriveSignals:
        """Signals that say only the drive's state."""
        var s = DriveSignals.none()
        s.drive_state = Optional[UInt8](state)
        return s


comptime UPSTREAM_NOT_FOUND = UInt8(0)
"""404: the copy does not have the object."""
comptime UPSTREAM_PRECONDITION_FAILED = UInt8(1)
"""412: the copy holds another generation."""
comptime UPSTREAM_UNAVAILABLE = UInt8(2)
"""503: busy, with a `Retry-After`."""
comptime UPSTREAM_CORRUPT = UInt8(3)
"""The serving node found a crc mismatch at `offset`."""
comptime UPSTREAM_TRANSPORT = UInt8(4)
"""A reset, a refused connection, a node down, a stream cut."""


struct UpstreamError(Copyable, Movable, Writable):
    """Why a part or a LOCATE failed: `UPSTREAM_*`, with the fields of its
    kind."""

    var kind: UInt8
    var key: String
    var device: DeviceRef
    var actual: Optional[Generation]
    """The generation the copy holds (`PRECONDITION_FAILED`), when said."""
    var retry_after_ms: UInt64
    """`UNAVAILABLE`: how long to wait."""
    var signals: DriveSignals
    """`UNAVAILABLE`: what the drive said."""
    var offset: UInt64
    """`CORRUPT`: the object offset of the bad bytes."""
    var reason: String
    """`TRANSPORT`: the transport's words."""

    def __init__(out self, kind: UInt8, key: String, device: DeviceRef):
        self.kind = kind
        self.key = key
        self.device = device
        self.actual = None
        self.retry_after_ms = 0
        self.signals = DriveSignals.none()
        self.offset = 0
        self.reason = String()

    @staticmethod
    def not_found(key: String, device: DeviceRef) -> UpstreamError:
        """404 from `device`."""
        return UpstreamError(UPSTREAM_NOT_FOUND, key, device)

    @staticmethod
    def precondition_failed(key: String, device: DeviceRef, actual: Optional[Generation]) -> UpstreamError:
        """412 from `device`, which holds `actual`."""
        var e = UpstreamError(UPSTREAM_PRECONDITION_FAILED, key, device)
        e.actual = actual
        return e^

    @staticmethod
    def unavailable(key: String, device: DeviceRef, retry_after_ms: UInt64, signals: DriveSignals) -> UpstreamError:
        """503 from `device`: ask again after `retry_after_ms`."""
        var e = UpstreamError(UPSTREAM_UNAVAILABLE, key, device)
        e.retry_after_ms = retry_after_ms
        e.signals = signals
        return e^

    @staticmethod
    def corrupt(key: String, device: DeviceRef, offset: UInt64) -> UpstreamError:
        """`device` found the bytes at object offset `offset` bad."""
        var e = UpstreamError(UPSTREAM_CORRUPT, key, device)
        e.offset = offset
        return e^

    @staticmethod
    def transport(key: String, device: DeviceRef, reason: String) -> UpstreamError:
        """The transport failed, for `reason`."""
        var e = UpstreamError(UPSTREAM_TRANSPORT, key, device)
        e.reason = reason
        return e^

    def write_to[W: Writer](self, mut writer: W):
        """The message of the Rust `UpstreamError` of the same kind: the key,
        the device and the kind's fields."""
        writer.write('"', self.key, '": ')
        if self.kind == UPSTREAM_NOT_FOUND:
            writer.write("not found at ", self.device)
        elif self.kind == UPSTREAM_PRECONDITION_FAILED:
            writer.write(self.device, " holds another generation (")
            if self.actual:
                writer.write(self.actual.value())
            else:
                writer.write("not said")
            writer.write(")")
        elif self.kind == UPSTREAM_UNAVAILABLE:
            writer.write(self.device, " unavailable (retry after ", self.retry_after_ms, " ms)")
        elif self.kind == UPSTREAM_CORRUPT:
            writer.write(self.device, " found a crc mismatch at ", self.offset)
        else:
            writer.write("transport to ", self.device, ": ", self.reason)


@fieldwise_init
struct GetRequest(Copyable, Movable):
    """One part's GET: the object bytes `range` of `key` from `source`,
    only if the copy holds `generation` (`If-Match`), for the want of
    `client` at `class_` and `rank`."""

    var key: String
    var source: Source
    var range: ByteRange
    var generation: Generation
    var class_: Class
    var client: ClientId
    var rank: Rank


comptime REPORT_BITROT = UInt8(0)
"""The bytes of a range failed the client's check (`x-ts-report: bitrot`)."""

comptime Digest = Array[UInt8, 32]
"""The SHA-256 of a cell, as komira's `crypto.sha256` gives it."""


struct PackDigests(Copyable, Movable):
    """The cell digests of a pack, from its tree list: cell `c`'s is
    `cells[c]`; a cell past the list has none."""

    var cells: ArcPointer[List[Digest]]

    def __init__(out self, var cells: List[Digest]):
        self.cells = ArcPointer(cells^)

    def cell_digest(self, cell: UInt32) -> Optional[Digest]:
        """The digest of `cell`, or none past the list."""
        if Int(cell) >= len(self.cells[]):
            return None
        return self.cells[][Int(cell)].copy()


@fieldwise_init
struct PackSpec(Copyable, Movable):
    """A pack to fill: its id, its size, and its cell digests (none: an
    object with no digests, whose bytes the serving node checked)."""

    var id: PackId
    var size: UInt64
    var digests: Optional[PackDigests]


comptime WAIT_READY = UInt8(0)
comptime WAIT_EIO = UInt8(1)
comptime WAIT_LOST = UInt8(2)


struct WaitOutcome(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How a wait ended: every cell is present (`ready`), a cell failed
    (`eio(cell)`), or the pack is lost."""

    var kind: UInt8
    var cell: UInt32

    def __init__(out self, kind: UInt8, cell: UInt32):
        self.kind = kind
        self.cell = cell

    @staticmethod
    def ready() -> WaitOutcome:
        """Every cell of the range is present."""
        return WaitOutcome(WAIT_READY, 0)

    @staticmethod
    def eio(cell: UInt32) -> WaitOutcome:
        """`cell` failed."""
        return WaitOutcome(WAIT_EIO, cell)

    @staticmethod
    def lost() -> WaitOutcome:
        """The pack is lost."""
        return WaitOutcome(WAIT_LOST, 0)

    def __eq__(self, other: WaitOutcome) -> Bool:
        return self.kind == other.kind and self.cell == other.cell

    def __ne__(self, other: WaitOutcome) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`ready`, `eio(N)` or `lost`."""
        if self.kind == WAIT_READY:
            writer.write("ready")
        elif self.kind == WAIT_EIO:
            writer.write("eio(", self.cell, ")")
        else:
            writer.write("lost")
