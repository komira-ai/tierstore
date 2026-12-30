# =============================================================================
# ids.mojo: the identities of the parties of a fill, the classes of a want,
# byte ranges, and the 16-byte ids of generations and drives.
#
# A port of the parts of crates/tierstore-fetch-api/src/ids.rs the engine
# uses (`Class`, `ClientId`, `Rank`, `ByteRange`) and of the 16-byte ids of
# crates/tierstore-format (`Generation`, `DriveId`, `NodeId`). `PackId`,
# `PackRoot`, `HolderId`, `CellRun` and `CellState` are tierstore_cache's.
# =============================================================================

from tierstore_cache import CellRun
from tierstore_cache.cells import CELL_SHIFT


struct Class(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The class of a want or a part: `DEMAND` (a reader waits), `PREPARE`
    (a mount asked ahead) or `BACKGROUND`. A lower class goes first."""

    var _v: UInt8

    comptime DEMAND = Class(v=UInt8(0))
    comptime PREPARE = Class(v=UInt8(1))
    comptime BACKGROUND = Class(v=UInt8(2))

    def __init__(out self, *, v: UInt8):
        self._v = v

    def index(self) -> Int:
        """0 for demand, 1 for prepare, 2 for background: the class's
        queue."""
        return Int(self._v)

    @staticmethod
    def of_index(i: Int) -> Class:
        """The class of queue `i` (0, 1 or 2)."""
        return Class(v=UInt8(i))

    def __eq__(self, other: Class) -> Bool:
        return self._v == other._v

    def __ne__(self, other: Class) -> Bool:
        return self._v != other._v

    def __lt__(self, other: Class) -> Bool:
        return self._v < other._v

    def __le__(self, other: Class) -> Bool:
        return self._v <= other._v

    def __gt__(self, other: Class) -> Bool:
        return self._v > other._v

    def __ge__(self, other: Class) -> Bool:
        return self._v >= other._v

    def header(self) -> String:
        """The class's name on the wire: `demand`, `prepare` or
        `background`."""
        if self._v == 0:
            return String("demand")
        if self._v == 1:
            return String("prepare")
        return String("background")

    def write_to[W: Writer](self, mut writer: W):
        """The class's name, as `header()`."""
        writer.write(self.header())


@fieldwise_init
struct ClientId(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A client of the node (a job, a mount), for the fairness of the
    queues."""

    var value: UInt64

    def __eq__(self, other: ClientId) -> Bool:
        return self.value == other.value

    def __ne__(self, other: ClientId) -> Bool:
        return self.value != other.value

    def __lt__(self, other: ClientId) -> Bool:
        return self.value < other.value

    def write_to[W: Writer](self, mut writer: W):
        """`client(N)`."""
        writer.write("client(", self.value, ")")


@fieldwise_init
struct Rank(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The rank of a want within its client: lower goes sooner."""

    var value: UInt32

    def __eq__(self, other: Rank) -> Bool:
        return self.value == other.value

    def __ne__(self, other: Rank) -> Bool:
        return self.value != other.value

    def __lt__(self, other: Rank) -> Bool:
        return self.value < other.value

    def write_to[W: Writer](self, mut writer: W):
        """`rank(N)`."""
        writer.write("rank(", self.value, ")")


@fieldwise_init
struct NodeId(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A storage node."""

    var value: UInt8

    def __eq__(self, other: NodeId) -> Bool:
        return self.value == other.value

    def __ne__(self, other: NodeId) -> Bool:
        return self.value != other.value

    def write_to[W: Writer](self, mut writer: W):
        """`node(N)`."""
        writer.write("node(", self.value, ")")


@fieldwise_init
struct ByteRange(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The bytes `offset` to `offset + len - 1` of a pack."""

    var offset: UInt64
    var len: UInt64

    def end(self) -> Optional[UInt64]:
        """One past the last byte; none where that does not fit in 64 bits."""
        if self.len > UInt64.MAX - self.offset:
            return None
        return self.offset + self.len

    def cells(self) -> Optional[CellRun]:
        """The cells the range covers; none for an empty range, one whose end
        does not fit, or one past `UInt32.MAX` cells."""
        var end = self.end()
        if not end or self.len == 0:
            return None
        var first = self.offset >> UInt64(CELL_SHIFT)
        var last = (end.value() - 1) >> UInt64(CELL_SHIFT)
        if first > UInt64(UInt32.MAX) or last > UInt64(UInt32.MAX):
            return None
        return CellRun(UInt32(first), UInt32(last - first + 1))

    def __eq__(self, other: ByteRange) -> Bool:
        return self.offset == other.offset and self.len == other.len

    def __ne__(self, other: ByteRange) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`offset+len`."""
        writer.write(self.offset, "+", self.len)


struct Id16(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A 16-byte id (a generation, a drive), as two 64-bit halves: `hi` is
    bytes 0 to 7, big-endian, `lo` bytes 8 to 15."""

    var hi: UInt64
    var lo: UInt64

    def __init__(out self, hi: UInt64, lo: UInt64):
        self.hi = hi
        self.lo = lo

    @staticmethod
    def of(byte: UInt8) -> Id16:
        """The id whose 16 bytes are all `byte`."""
        var half = UInt64(0)
        for _ in range(8):
            half = (half << 8) | UInt64(byte)
        return Id16(half, half)

    @staticmethod
    def from_bytes(bytes: List[UInt8]) raises -> Id16:
        """The id of exactly 16 bytes; any other length is refused."""
        if len(bytes) != 16:
            raise Error(String("FetchError: an id is 16 bytes, ", len(bytes), " given"))
        var hi = UInt64(0)
        var lo = UInt64(0)
        for i in range(8):
            hi = (hi << 8) | UInt64(bytes[i])
            lo = (lo << 8) | UInt64(bytes[8 + i])
        return Id16(hi, lo)

    def bytes(self) -> List[UInt8]:
        """The id's 16 bytes."""
        var out = List[UInt8](capacity=16)
        for i in range(8):
            out.append(UInt8((self.hi >> UInt64(56 - 8 * i)) & 0xFF))
        for i in range(8):
            out.append(UInt8((self.lo >> UInt64(56 - 8 * i)) & 0xFF))
        return out^

    def __eq__(self, other: Id16) -> Bool:
        return self.hi == other.hi and self.lo == other.lo

    def __ne__(self, other: Id16) -> Bool:
        return not self == other

    def __lt__(self, other: Id16) -> Bool:
        if self.hi != other.hi:
            return self.hi < other.hi
        return self.lo < other.lo

    def write_to[W: Writer](self, mut writer: W):
        """The 32 lowercase hex digits."""
        var b = self.bytes()
        for i in range(16):
            writer.write(_hex_digit(b[i] >> 4), _hex_digit(b[i] & 0xF))


def _hex_digit(n: UInt8) -> String:
    """The lowercase hex digit of `n` (0 to 15)."""
    if n < 10:
        return chr(Int(n) + 48)
    return chr(Int(n) + 87)


comptime Generation = Id16
"""The generation of an object: which of the key's objects its bytes are."""
comptime DriveId = Id16
"""A drive of a storage node."""
