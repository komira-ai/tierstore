# =============================================================================
# outbox_floor.mojo: the floor of an outbox (the Rust release's
# crates/tierstore/src/server/outbox/floor.rs; docs/stored-formats.md,
# "Outbox floor file"): a sequence number below which every record has
# passed. A replay drops the records below it, so a restart copies again only
# the records at or above it; and a lane file may be removed only once every
# record in it is below the floor that is on the disk.
#
# The file is `floor` in the outbox directory, replaced whole
# (`LaneFiles.write_floor`). Version 1, little-endian: the magic `TSOF`, the
# version (u8, 1), the floor (u64) and the CRC32C of the bytes before it
# (u32). A later version may add fields between the floor and the CRC: a
# reader takes the floor and passes over them.
# =============================================================================

from hashing import crc32c

from .lane_bytes import le32_at, le64_at, push_le32, push_le64

comptime LANE_FLOOR_VERSION = UInt8(1)
"""The version of the floor file this release writes."""

comptime LANE_FLOOR_V1_BYTES: Int = 4 + 1 + 8 + 4
"""The bytes of a floor file of version 1."""

# The magic `TSOF`.
comptime _MAGIC_T = UInt8(0x54)
comptime _MAGIC_S = UInt8(0x53)
comptime _MAGIC_O = UInt8(0x4F)
comptime _MAGIC_F = UInt8(0x46)


struct FloorError(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Why a floor file does not read: a start refuses to go on, since a floor
    lower than the one written could bring back records whose later records
    were removed with their files."""

    var _kind: UInt8

    comptime NOT_A_FLOOR = FloorError(kind=UInt8(0))
    """The file is shorter than a floor of version 1, or does not start with
    the magic."""
    comptime CRC = FloorError(kind=UInt8(1))
    """The CRC does not match."""

    def __init__(out self, *, kind: UInt8):
        self._kind = kind

    def __eq__(self, other: FloorError) -> Bool:
        return self._kind == other._kind

    def __ne__(self, other: FloorError) -> Bool:
        return self._kind != other._kind

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's text."""
        if self._kind == 0:
            writer.write("the outbox's floor file is not a floor file")
        else:
            writer.write("the outbox's floor file does not match its CRC32C")


def encode_floor(floor: UInt64) -> List[UInt8]:
    """The bytes of the floor file that says every record below `floor` has
    passed."""
    var b = List[UInt8](capacity=LANE_FLOOR_V1_BYTES)
    b.append(_MAGIC_T)
    b.append(_MAGIC_S)
    b.append(_MAGIC_O)
    b.append(_MAGIC_F)
    b.append(LANE_FLOOR_VERSION)
    push_le64(b, floor)
    push_le32(b, crc32c(Span(b)))
    return b^


def decode_floor(bytes: Span[UInt8, _]) raises FloorError -> UInt64:
    """The floor the bytes of a floor file give. Raises `FloorError.NOT_A_FLOOR`
    for bytes shorter than version 1 or without the magic, and
    `FloorError.CRC` when the CRC of the bytes before the last four does not
    match them."""
    if (
        len(bytes) < LANE_FLOOR_V1_BYTES
        or bytes[0] != _MAGIC_T
        or bytes[1] != _MAGIC_S
        or bytes[2] != _MAGIC_O
        or bytes[3] != _MAGIC_F
    ):
        raise FloorError.NOT_A_FLOOR
    var covered = len(bytes) - 4
    if crc32c(bytes[:covered]) != le32_at(bytes, covered):
        raise FloorError.CRC
    return le64_at(bytes, 5)
