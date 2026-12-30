# =============================================================================
# outbox_record.mojo: where a committed record is in its lane file, and what
# is known of it (the Rust release's `RecordAt` and `Stored` of
# crates/tierstore/src/server/outbox/lanes.rs). Both the lanes
# (outbox_lanes.mojo), which write records, and the replay
# (outbox_replay.mojo), which finds them again, make them.
# =============================================================================

from .lane_bytes import digest_equal
from .lane_files import LaneName


struct RecordAt(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Where a record is: its lane file, the offset of its header, of its
    body's first chunk, and its length from the header to the end of its
    trailer."""

    var file: LaneName
    """The lane file."""
    var offset: UInt64
    """The offset of the header."""
    var body: UInt64
    """The offset of the body's first chunk frame."""
    var len: UInt64
    """The bytes from the header to the end of the trailer."""

    def __init__(out self, file: LaneName, offset: UInt64, body: UInt64, len: UInt64):
        self.file = file
        self.offset = offset
        self.body = body
        self.len = len

    def end(self) -> UInt64:
        """The offset just past the record."""
        return self.offset + self.len

    def __eq__(self, other: RecordAt) -> Bool:
        return (
            self.file == other.file
            and self.offset == other.offset
            and self.body == other.body
            and self.len == other.len
        )

    def __ne__(self, other: RecordAt) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`<file> at <offset> (body <body>, <len> bytes)`."""
        writer.write(self.file, " at ", self.offset, " (body ", self.body, ", ", self.len, " bytes)")


struct StoredRecord(Copyable, Equatable, Movable, Writable):
    """A committed record: where it is, its sequence number, and its body's
    length and SHA-256."""

    var seq: UInt64
    """Its sequence number, from 1, in commit order."""
    var at: RecordAt
    """Where it is."""
    var body_len: UInt64
    """The body's length."""
    var sha256: Array[UInt8, 32]
    """The body's SHA-256."""

    def __init__(out self, seq: UInt64, at: RecordAt, body_len: UInt64, sha256: Array[UInt8, 32]):
        self.seq = seq
        self.at = at
        self.body_len = body_len
        self.sha256 = sha256.copy()

    def __eq__(self, other: StoredRecord) -> Bool:
        return (
            self.seq == other.seq
            and self.at == other.at
            and self.body_len == other.body_len
            and digest_equal(self.sha256, other.sha256)
        )

    def __ne__(self, other: StoredRecord) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`seq <n> <place>, body <len> bytes`."""
        writer.write("seq ", self.seq, " ", self.at, ", body ", self.body_len, " bytes")
