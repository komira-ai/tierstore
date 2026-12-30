# =============================================================================
# outbox_format.mojo: the record of a lane file, version 1 (the Rust release's
# crates/tierstore/src/server/outbox/format.rs; docs/design/ack-levels.md 6.1;
# docs/stored-formats.md, "Outbox lane file"). Every integer is little-endian.
#
#   Header   the magic `TSOR`; the length of the rest of the header (u32, from
#            3 to LANE_MAX_HEADER_BYTES); the format version (u8, 1); the kind
#            (u8: 1 put, 2 delete); the flags (u8: bit 0, must-understand).
#            Then, for a put or a delete: the asked level (u8: 1 `page`, 2
#            `disk`), the write mode (u8: 0 plain, 1 create-only), whether the
#            request declared the body's length (u8: 0 or 1) and that length
#            (u64, 0 when it did not), the key (u16 length, UTF-8 bytes) and
#            the order group (u16 length, UTF-8 bytes; empty for the policy's
#            own group). Then, only when it is not 0, the generation of the
#            claim the record was written under (u64): a record written under
#            no claim ends at the group. A reader passes over bytes after the
#            fields it knows, so a field is added at the end.
#   Body     chunks, each its length (u32, 1 to LANE_CHUNK_BYTES), the CRC32C
#            of its bytes (u32) and the bytes; an empty chunk (length 0, CRC
#            0) ends it. A delete's body is that empty chunk alone.
#   Trailer  the magic `TSOT`; the length of the rest of the trailer (u16,
#            from LANE_TRAILER_V1_BYTES to LANE_MAX_TRAILER_BYTES); the
#            sequence number (u64; 0 in a void record, which takes none); the
#            body's length (u64); its SHA-256 (32 bytes; zeros in a void
#            record); the outcome (u8: 1 live, 2 void); and, as its last 4
#            bytes, the CRC32C of the header's bytes and of the trailer's
#            bytes before it.
#
# A record whose CRCs hold but which this release cannot read (a later
# version, kind, level, mode or outcome) is never dropped: it is kept
# untouched, except one of a kind this release does not know whose
# must-understand flag is clear, which is passed over.
#
# A key or a group this format cannot hold is refused by `encode`, raising a
# `LaneError`.
# =============================================================================

from hashing import crc32c, crc32c_append

from .lane_bytes import (
    digest_equal,
    push_le16,
    push_le32,
    push_le64,
    put_le32,
    read_digest,
    read_name,
    read_u16,
    read_u32,
    read_u64,
    read_u8,
)
from .lane_error import LaneError

comptime OUTBOX_VERSION = UInt8(1)
"""The format version this release writes."""

comptime LANE_CHUNK_BYTES: Int = 1 << 20
"""The most bytes of body in one chunk."""

comptime LANE_MAX_NAME_BYTES: Int = 1024
"""The most bytes of a key, and of an order group's name (S3's limit on a
key)."""

comptime LANE_MAX_HEADER_BYTES: Int = 64 * 1024
"""The most bytes of a header after its magic and length that a reader
takes."""

comptime LANE_TRAILER_V1_BYTES: Int = 8 + 8 + 32 + 1 + 4
"""The bytes of a trailer of version 1 after its magic and length."""

comptime LANE_MAX_TRAILER_BYTES: Int = 4096
"""The most bytes of a trailer after its magic and length that a reader
takes."""

comptime LANE_FRAME_BYTES: Int = 8
"""The bytes of a chunk's frame: its length and its CRC32C."""

comptime LANE_HEADER_PREFIX_BYTES: Int = 8
"""The bytes of a header's magic and length."""

comptime LANE_TRAILER_PREFIX_BYTES: Int = 6
"""The bytes of a trailer's magic and length."""

comptime _KIND_PUT = UInt8(1)
comptime _KIND_DELETE = UInt8(2)
comptime _FLAG_MUST_UNDERSTAND = UInt8(1)
comptime _OUTCOME_LIVE = UInt8(1)
comptime _OUTCOME_VOID = UInt8(2)


def record_magic() -> List[UInt8]:
    """The magic of a record's header: `TSOR`."""
    return [UInt8(0x54), UInt8(0x53), UInt8(0x4F), UInt8(0x52)]


def trailer_magic() -> List[UInt8]:
    """The magic of a record's trailer: `TSOT`."""
    return [UInt8(0x54), UInt8(0x53), UInt8(0x4F), UInt8(0x54)]


struct OutboxKind(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a record asks of the upstream."""

    var _id: UInt8

    comptime PUT = OutboxKind(id=UInt8(0))
    """A put of the record's body under its key."""
    comptime DELETE = OutboxKind(id=UInt8(1))
    """A delete of its key; the body is empty."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: OutboxKind) -> Bool:
        return self._id == other._id

    def __ne__(self, other: OutboxKind) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """`put` or `delete`."""
        if self._id == 0:
            writer.write("put")
        else:
            writer.write("delete")


struct BehindLevel(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The level a write-behind put or delete asked for
    (docs/design/ack-levels.md 1.1): whether it is answered once written
    (`page`) or once its lane is synced (`disk`)."""

    var _id: UInt8

    comptime PAGE = BehindLevel(id=UInt8(0))
    """Answered once the record is in the lane file, in the page cache."""
    comptime DISK = BehindLevel(id=UInt8(1))
    """Answered once a group commit synced the lane file."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: BehindLevel) -> Bool:
        return self._id == other._id

    def __ne__(self, other: BehindLevel) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """`page` or `disk`."""
        if self._id == 0:
            writer.write("page")
        else:
            writer.write("disk")


struct OutboxWriteMode(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How the copier sends a put upstream (docs/design/ack-levels.md 4.3)."""

    var _id: UInt8

    comptime PLAIN = OutboxWriteMode(id=UInt8(0))
    """A put that replaces the key."""
    comptime CREATE_ONLY = OutboxWriteMode(id=UInt8(1))
    """A create-only put (`If-None-Match: *`)."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: OutboxWriteMode) -> Bool:
        return self._id == other._id

    def __ne__(self, other: OutboxWriteMode) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """`plain` or `create-only`."""
        if self._id == 0:
            writer.write("plain")
        else:
            writer.write("create-only")


struct RecordOutcome(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How a record ended."""

    var _id: UInt8

    comptime LIVE = RecordOutcome(id=UInt8(0))
    """Its body was whole: the record is committed, with a sequence number."""
    comptime VOID = RecordOutcome(id=UInt8(1))
    """Its body failed (the client went away, or its checksum did not match):
    the record's space is dead and nothing of it is visible."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: RecordOutcome) -> Bool:
        return self._id == other._id

    def __ne__(self, other: RecordOutcome) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """`live` or `void`."""
        if self._id == 0:
            writer.write("live")
        else:
            writer.write("void")


def _same_outcome(a: Optional[RecordOutcome], b: Optional[RecordOutcome]) -> Bool:
    if a and b:
        return a.value() == b.value()
    return not a and not b


def _same_length(a: Optional[UInt64], b: Optional[UInt64]) -> Bool:
    if a and b:
        return a.value() == b.value()
    return not a and not b


struct RecordHeader(Copyable, Equatable, Movable, Writable):
    """The header of a put or delete record."""

    var kind: OutboxKind
    """A put or a delete."""
    var level: BehindLevel
    """The level the request asked for."""
    var mode: OutboxWriteMode
    """Plain or create-only."""
    var key: String
    """The object's key."""
    var group: String
    """The order group's name; empty for the policy's own group."""
    var declared_len: Optional[UInt64]
    """The body's length, when the request declared it."""
    var generation: UInt64
    """The generation of the claim the record was written under (at least 1),
    or 0 for a record written under none."""

    def __init__(
        out self,
        kind: OutboxKind,
        level: BehindLevel,
        mode: OutboxWriteMode,
        var key: String,
        var group: String,
        declared_len: Optional[UInt64],
        generation: UInt64,
    ):
        self.kind = kind
        self.level = level
        self.mode = mode
        self.key = key^
        self.group = group^
        self.declared_len = declared_len
        self.generation = generation

    def encode(self) raises LaneError -> List[UInt8]:
        """The header's bytes, magic and length first. Raises a `LaneError`
        for an empty key and for a key or a group this format cannot hold."""
        if self.key.byte_length() == 0:
            raise LaneError.empty_key()
        if self.key.byte_length() > LANE_MAX_NAME_BYTES:
            raise LaneError.key_too_long(self.key.byte_length())
        if self.group.byte_length() > LANE_MAX_NAME_BYTES:
            raise LaneError.group_too_long(self.group.byte_length())
        var b = List[UInt8](capacity=40 + self.key.byte_length() + self.group.byte_length())
        b.extend(record_magic())
        push_le32(b, 0)
        b.append(OUTBOX_VERSION)
        if self.kind == OutboxKind.PUT:
            b.append(_KIND_PUT)
        else:
            b.append(_KIND_DELETE)
        b.append(_FLAG_MUST_UNDERSTAND)
        if self.level == BehindLevel.PAGE:
            b.append(UInt8(1))
        else:
            b.append(UInt8(2))
        if self.mode == OutboxWriteMode.PLAIN:
            b.append(UInt8(0))
        else:
            b.append(UInt8(1))
        var declared = UInt64(0)
        if self.declared_len:
            b.append(UInt8(1))
            declared = self.declared_len.value()
        else:
            b.append(UInt8(0))
        push_le64(b, declared)
        # Both names are at most LANE_MAX_NAME_BYTES, checked above.
        push_le16(b, UInt16(self.key.byte_length()))
        b.extend(self.key.as_bytes())
        push_le16(b, UInt16(self.group.byte_length()))
        b.extend(self.group.as_bytes())
        if self.generation != 0:
            push_le64(b, self.generation)
        put_le32(b, 4, UInt32(len(b) - LANE_HEADER_PREFIX_BYTES))
        return b^

    def __eq__(self, other: RecordHeader) -> Bool:
        return (
            self.kind == other.kind
            and self.level == other.level
            and self.mode == other.mode
            and self.key == other.key
            and self.group == other.group
            and _same_length(self.declared_len, other.declared_len)
            and self.generation == other.generation
        )

    def __ne__(self, other: RecordHeader) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The fields, for a failed comparison."""
        writer.write(
            "RecordHeader(", self.kind, " ", self.level, " ", self.mode, " key ", self.key, " group ", self.group
        )
        if self.declared_len:
            writer.write(" declared ", self.declared_len.value())
        writer.write(" generation ", self.generation, ")")


struct HeaderDecoded(Copyable, Equatable, Movable, Writable):
    """What a reader makes of a header whose record checked: a put or a delete
    of version 1 (`is_record`, with its `header`), or a record this release
    cannot read (of another version or kind, or with a field value it does
    not know), which is kept untouched when `must_understand` and else passed
    over; only a kind this release does not know, of version 1 with the flag
    clear, is passed over."""

    var is_record: Bool
    var header: RecordHeader
    """The header of a record; a placeholder otherwise."""
    var version: UInt8
    """The format version of an unknown record."""
    var kind: UInt8
    """The kind's code of an unknown record."""
    var must_understand: Bool
    """Whether a reader that cannot read an unknown record must keep it."""

    def __init__(
        out self,
        is_record: Bool,
        var header: RecordHeader,
        version: UInt8,
        kind: UInt8,
        must_understand: Bool,
    ):
        self.is_record = is_record
        self.header = header^
        self.version = version
        self.kind = kind
        self.must_understand = must_understand

    @staticmethod
    def record(var header: RecordHeader) -> HeaderDecoded:
        """A put or a delete of version 1."""
        return HeaderDecoded(True, header^, 0, 0, False)

    @staticmethod
    def unknown(version: UInt8, kind: UInt8, must_understand: Bool) -> HeaderDecoded:
        """A record this release cannot read."""
        var placeholder = RecordHeader(
            OutboxKind.PUT, BehindLevel.PAGE, OutboxWriteMode.PLAIN, String(), String(), None, 0
        )
        return HeaderDecoded(False, placeholder^, version, kind, must_understand)

    def __eq__(self, other: HeaderDecoded) -> Bool:
        if self.is_record != other.is_record:
            return False
        if self.is_record:
            return self.header == other.header
        return (
            self.version == other.version
            and self.kind == other.kind
            and self.must_understand == other.must_understand
        )

    def __ne__(self, other: HeaderDecoded) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The fields, for a failed comparison."""
        if self.is_record:
            writer.write("Record(", self.header, ")")
        else:
            writer.write("Unknown(version ", self.version, " kind ", self.kind, " must_understand ", self.must_understand, ")")


def decode_header(rest: Span[UInt8, _]) -> HeaderDecoded:
    """Reads a header from its bytes after the magic and the length (at least 3
    of them: the reader checks that before it checks the CRC)."""
    var pos = 0
    var version = read_u8(rest, pos).or_else(0)
    var kind = read_u8(rest, pos).or_else(0)
    var flags = read_u8(rest, pos).or_else(0)
    var known = version == OUTBOX_VERSION and (kind == _KIND_PUT or kind == _KIND_DELETE)
    if known:
        var header = _fields_v1(kind, rest, pos)
        if header:
            return HeaderDecoded.record(header.take())
    return HeaderDecoded.unknown(
        version, kind, (flags & _FLAG_MUST_UNDERSTAND) != 0 or version != OUTBOX_VERSION or known
    )


def _fields_v1(kind: UInt8, rest: Span[UInt8, _], mut pos: Int) -> Optional[RecordHeader]:
    """The fields of a put or delete of version 1, or none when one does not
    read."""
    var level_code = read_u8(rest, pos)
    if not level_code:
        return None
    var level = BehindLevel.PAGE
    if level_code.value() == 2:
        level = BehindLevel.DISK
    elif level_code.value() != 1:
        return None
    var mode_code = read_u8(rest, pos)
    if not mode_code:
        return None
    var mode = OutboxWriteMode.PLAIN
    if mode_code.value() == 1:
        mode = OutboxWriteMode.CREATE_ONLY
    elif mode_code.value() != 0:
        return None
    var declared = read_u8(rest, pos)
    if not declared:
        return None
    var length = read_u64(rest, pos)
    if not length:
        return None
    var declared_len = Optional[UInt64]()
    if declared.value() == 1:
        declared_len = length.value()
    elif declared.value() != 0:
        return None
    var key = read_name(rest, pos)
    if not key:
        return None
    var group = read_name(rest, pos)
    if not group:
        return None
    # A record written before the field, or under no claim, ends at the group:
    # fewer than 8 bytes after it read as no generation, and never fail the
    # header.
    var generation = read_u64(rest, pos).or_else(0)
    var out_kind = OutboxKind.DELETE
    if kind == _KIND_PUT:
        out_kind = OutboxKind.PUT
    return RecordHeader(out_kind, level, mode, key.take(), group.take(), declared_len, generation)


struct RecordTrailer(Copyable, Equatable, Movable, Writable):
    """The trailer of a record."""

    var seq: UInt64
    """The sequence number; 0 in a void record."""
    var body_len: UInt64
    """The body's length."""
    var sha256: Array[UInt8, 32]
    """The body's SHA-256; zeros in a void record."""
    var outcome: RecordOutcome
    """Live or void."""

    def __init__(out self, seq: UInt64, body_len: UInt64, sha256: Array[UInt8, 32], outcome: RecordOutcome):
        self.seq = seq
        self.body_len = body_len
        self.sha256 = sha256.copy()
        self.outcome = outcome

    def encode(self, header_crc: UInt32) -> List[UInt8]:
        """The trailer's bytes, magic first and CRC last; `header_crc` is the
        CRC32C of the record's header bytes."""
        var b = List[UInt8](capacity=LANE_TRAILER_PREFIX_BYTES + LANE_TRAILER_V1_BYTES)
        b.extend(trailer_magic())
        push_le16(b, UInt16(LANE_TRAILER_V1_BYTES))
        push_le64(b, self.seq)
        push_le64(b, self.body_len)
        for i in range(32):
            b.append(self.sha256[i])
        if self.outcome == RecordOutcome.LIVE:
            b.append(_OUTCOME_LIVE)
        else:
            b.append(_OUTCOME_VOID)
        push_le32(b, crc32c_append(header_crc, Span(b)))
        return b^

    def __eq__(self, other: RecordTrailer) -> Bool:
        return (
            self.seq == other.seq
            and self.body_len == other.body_len
            and digest_equal(self.sha256, other.sha256)
            and self.outcome == other.outcome
        )

    def __ne__(self, other: RecordTrailer) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The fields, for a failed comparison."""
        writer.write("RecordTrailer(seq ", self.seq, " body ", self.body_len, " ", self.outcome, ")")


struct TrailerRead(Copyable, Equatable, Movable, Writable):
    """A trailer as read, its outcome a code this release may not know."""

    var seq: UInt64
    """The sequence number."""
    var body_len: UInt64
    """The body's length."""
    var sha256: Array[UInt8, 32]
    """The body's SHA-256."""
    var outcome: Optional[RecordOutcome]
    """The outcome, or none for a code this release does not know."""

    def __init__(
        out self, seq: UInt64, body_len: UInt64, sha256: Array[UInt8, 32], outcome: Optional[RecordOutcome]
    ):
        self.seq = seq
        self.body_len = body_len
        self.sha256 = sha256.copy()
        self.outcome = outcome

    def __eq__(self, other: TrailerRead) -> Bool:
        return (
            self.seq == other.seq
            and self.body_len == other.body_len
            and digest_equal(self.sha256, other.sha256)
            and _same_outcome(self.outcome, other.outcome)
        )

    def __ne__(self, other: TrailerRead) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The fields, for a failed comparison."""
        writer.write("TrailerRead(seq ", self.seq, " body ", self.body_len)
        if self.outcome:
            writer.write(" ", self.outcome.value())
        else:
            writer.write(" unknown outcome")
        writer.write(")")


def decode_trailer(rest: Span[UInt8, _]) -> TrailerRead:
    """Reads a trailer from its bytes after the magic and the length (at least
    `LANE_TRAILER_V1_BYTES` of them: the reader checks that before it checks
    the CRC)."""
    var pos = 0
    var seq = read_u64(rest, pos).or_else(0)
    var body_len = read_u64(rest, pos).or_else(0)
    var sha256 = read_digest(rest, pos).or_else(Array[UInt8, 32](fill=0))
    var outcome = Optional[RecordOutcome]()
    var code = read_u8(rest, pos)
    if code:
        if code.value() == _OUTCOME_LIVE:
            outcome = RecordOutcome.LIVE
        elif code.value() == _OUTCOME_VOID:
            outcome = RecordOutcome.VOID
    return TrailerRead(seq, body_len, sha256, outcome)


def chunk_frame(bytes: Span[UInt8, _]) -> List[UInt8]:
    """The frame of a chunk of `bytes`: its length and its CRC32C. An empty
    chunk's frame (all zeros) ends a body."""
    var frame = List[UInt8](capacity=LANE_FRAME_BYTES)
    push_le32(frame, UInt32(len(bytes)))
    push_le32(frame, crc32c(bytes))
    return frame^


def decode_frame(frame: Span[UInt8, _]) -> Tuple[UInt32, UInt32]:
    """A frame as read: the chunk's length and its CRC32C."""
    var pos = 0
    var length = read_u32(frame, pos).or_else(0)
    var crc = read_u32(frame, pos).or_else(0)
    return (length, crc)
