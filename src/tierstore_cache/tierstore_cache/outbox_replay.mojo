# =============================================================================
# outbox_replay.mojo: the replay of the lane files at a start (the Rust
# release's crates/tierstore/src/server/outbox/replay.rs;
# docs/design/ack-levels.md 6.4). For each file, from its start, it reads each
# record's header and trailer, stepping over the body a chunk frame at a time
# (one small read per MiB of body), and checks the CRC of the header and the
# trailer; the chunks' CRCs and the SHA-256 are checked when a body is read
# (`BodyReader`, outbox_lanes.mojo), not here.
#
# The cut rule. Replay of a file stops at its first bad record (torn, zeroed
# or cut short), and the rest of the file is dead. That loses no `disk`
# record: an `fdatasync` of a lane file makes every byte before it durable, so
# a bad record had no completed sync after it in its file, and every record
# after it was unsynced as well. Each cut is one `ReplayCut`.
#
# The floor. A record below the outbox's floor (outbox_floor.mojo) has
# passed: it is dropped, and the next sequence number is above the floor even
# when every file was removed.
#
# `check_record` checks that a record is in its lane file as it was written.
# =============================================================================

from hashing import crc32c, crc32c_append

from .lane_bytes import digest_equal, le16_at, le32_at
from .lane_error import LaneError
from .lane_files import LaneFiles, LaneIoError, LaneName
from .outbox_floor import FloorError, decode_floor
from .outbox_format import (
    LANE_CHUNK_BYTES,
    LANE_FRAME_BYTES,
    LANE_HEADER_PREFIX_BYTES,
    LANE_MAX_HEADER_BYTES,
    LANE_MAX_TRAILER_BYTES,
    LANE_TRAILER_PREFIX_BYTES,
    LANE_TRAILER_V1_BYTES,
    HeaderDecoded,
    RecordHeader,
    RecordOutcome,
    TrailerRead,
    decode_frame,
    decode_header,
    decode_trailer,
    record_magic,
    trailer_magic,
)
from .outbox_record import RecordAt, StoredRecord


struct ReplayedRecord(Copyable, Equatable, Movable, Writable):
    """A live put or delete record found by a replay."""

    var header: RecordHeader
    """Its header."""
    var stored: StoredRecord
    """Where it is, its sequence number and its body's length and SHA-256."""

    def __init__(out self, var header: RecordHeader, var stored: StoredRecord):
        self.header = header^
        self.stored = stored^

    def __eq__(self, other: ReplayedRecord) -> Bool:
        return self.header == other.header and self.stored == other.stored

    def __ne__(self, other: ReplayedRecord) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The header and the place."""
        writer.write(self.header, " ", self.stored)


struct ReplayKept(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A record this release cannot read and must not drop: it is never copied
    or freed, and while one is live the outbox takes no write-behind put."""

    var at: RecordAt
    """Where it is."""
    var version: UInt8
    """Its format version."""
    var kind: UInt8
    """Its kind's code."""
    var seq: UInt64
    """Its sequence number."""

    def __init__(out self, at: RecordAt, version: UInt8, kind: UInt8, seq: UInt64):
        self.at = at
        self.version = version
        self.kind = kind
        self.seq = seq

    def __eq__(self, other: ReplayKept) -> Bool:
        return (
            self.at == other.at
            and self.version == other.version
            and self.kind == other.kind
            and self.seq == other.seq
        )

    def write_to[W: Writer](self, mut writer: W):
        """The place, version, kind and sequence number."""
        writer.write("kept ", self.at, " version ", self.version, " kind ", self.kind, " seq ", self.seq)


struct ReplayCut(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Where a lane file was cut: the offset of its first bad record."""

    var file: LaneName
    """The lane file."""
    var offset: UInt64
    """The offset of the first bad record; the file is dead from there."""

    def __init__(out self, file: LaneName, offset: UInt64):
        self.file = file
        self.offset = offset

    def __eq__(self, other: ReplayCut) -> Bool:
        return self.file == other.file and self.offset == other.offset

    def write_to[W: Writer](self, mut writer: W):
        """`<file> cut at <offset>`."""
        writer.write(self.file, " cut at ", self.offset)


struct LaneReplay(Copyable, Equatable, Movable, Writable):
    """What a replay found in an outbox directory."""

    var files: List[LaneName]
    """The lane files, in order of name."""
    var records: List[ReplayedRecord]
    """The live put and delete records, in sequence order."""
    var kept: List[ReplayKept]
    """The records kept untouched."""
    var skipped: UInt64
    """The records of a kind this release does not know whose must-understand
    flag was clear, passed over."""
    var voids: UInt64
    """The void records."""
    var cuts: List[ReplayCut]
    """The files cut at a bad record."""
    var next_seq: UInt64
    """The sequence number the next record takes: one past the highest found,
    from 1, and not below the floor."""
    var floor: UInt64
    """The floor found, 0 when there is none: every record below it has
    passed."""
    var below_floor: UInt64
    """The live put and delete records dropped because they are below the
    floor."""

    def __init__(out self):
        """A replay that found nothing."""
        self.files = List[LaneName]()
        self.records = List[ReplayedRecord]()
        self.kept = List[ReplayKept]()
        self.skipped = 0
        self.voids = 0
        self.cuts = List[ReplayCut]()
        self.next_seq = 1
        self.floor = 0
        self.below_floor = 0

    def __eq__(self, other: LaneReplay) -> Bool:
        if (
            len(self.files) != len(other.files)
            or len(self.records) != len(other.records)
            or len(self.kept) != len(other.kept)
            or len(self.cuts) != len(other.cuts)
        ):
            return False
        for i in range(len(self.files)):
            if self.files[i] != other.files[i]:
                return False
        for i in range(len(self.records)):
            if self.records[i] != other.records[i]:
                return False
        for i in range(len(self.kept)):
            if self.kept[i] != other.kept[i]:
                return False
        for i in range(len(self.cuts)):
            if self.cuts[i] != other.cuts[i]:
                return False
        return (
            self.skipped == other.skipped
            and self.voids == other.voids
            and self.next_seq == other.next_seq
            and self.floor == other.floor
            and self.below_floor == other.below_floor
        )

    def __ne__(self, other: LaneReplay) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The counts, for a failed comparison."""
        writer.write(
            "LaneReplay(",
            len(self.files),
            " files, ",
            len(self.records),
            " records, ",
            len(self.kept),
            " kept, ",
            self.skipped,
            " skipped, ",
            self.voids,
            " voids, ",
            len(self.cuts),
            " cuts, next seq ",
            self.next_seq,
            ", floor ",
            self.floor,
            ", below floor ",
            self.below_floor,
            ")",
        )


def _order_by_seq(seqs: List[UInt64]) -> List[Int]:
    """The indexes of `seqs` in order of their numbers, equal numbers in the
    order they were given: a bottom-up merge sort."""
    var n = len(seqs)
    var src = List[Int](capacity=n)
    for i in range(n):
        src.append(i)
    var dst = List[Int](length=n, fill=0)
    var width = 1
    while width < n:
        var lo = 0
        while lo < n:
            var mid = min(lo + width, n)
            var hi = min(lo + 2 * width, n)
            var a = lo
            var b = mid
            var k = lo
            while a < mid and b < hi:
                if seqs[src[b]] < seqs[src[a]]:
                    dst[k] = src[b]
                    b += 1
                else:
                    dst[k] = src[a]
                    a += 1
                k += 1
            while a < mid:
                dst[k] = src[a]
                a += 1
                k += 1
            while b < hi:
                dst[k] = src[b]
                b += 1
                k += 1
            lo += 2 * width
        src = dst.copy()
        width *= 2
    return src^


def replay_lanes[F: LaneFiles](mut files: F) raises LaneError -> LaneReplay:
    """Replays every lane file of `files`. Raises a `LaneError` for a floor
    file that does not read, for a directory that cannot be listed, and for a
    read of a lane file that fails."""
    var found = Optional[List[UInt8]]()
    try:
        found = files.read_floor()
    except e:
        raise LaneError.on_dir(e)
    var floor = UInt64(0)
    if found:
        try:
            floor = decode_floor(Span(found.value()))
        except e:
            raise LaneError.of_floor(e)
    var out = LaneReplay()
    try:
        out.files = files.list()
    except e:
        raise LaneError.on_dir(e)
    out.next_seq = max(floor, UInt64(1))
    out.floor = floor
    var names = out.files.copy()
    for i in range(len(names)):
        _replay_file(files, names[i], out)
    var seqs = List[UInt64]()
    var kept = List[ReplayedRecord]()
    for i in range(len(out.records)):
        if out.records[i].stored.seq >= floor:
            seqs.append(out.records[i].stored.seq)
            kept.append(out.records[i].copy())
    out.below_floor = UInt64(len(out.records) - len(kept))
    var order = _order_by_seq(seqs)
    out.records = List[ReplayedRecord]()
    for i in range(len(order)):
        out.records.append(kept[order[i]].copy())
    return out^


def _replay_file[F: LaneFiles](mut files: F, file: LaneName, mut out: LaneReplay) raises LaneError:
    var length = UInt64(0)
    try:
        length = files.len(file)
    except e:
        raise LaneError.on_file("read", file, e)
    var offset = UInt64(0)
    while offset < length:
        var scanned = _scan_record(files, file, length, offset)
        if not scanned:
            out.cuts.append(ReplayCut(file, offset))
            return
        var found = scanned.take()
        offset = found.at.end()
        var trailer = decode_trailer(Span(found.trailer))
        var decoded = decode_header(Span(found.header))
        if trailer.outcome and trailer.outcome.value() == RecordOutcome.VOID:
            out.voids += 1
            continue
        var after = UInt64(0xFFFFFFFFFFFFFFFF)
        if trailer.seq != after:
            after = trailer.seq + 1
        out.next_seq = max(out.next_seq, after)
        if trailer.outcome and trailer.outcome.value() == RecordOutcome.LIVE and decoded.is_record:
            out.records.append(
                ReplayedRecord(
                    decoded.header.copy(),
                    StoredRecord(trailer.seq, found.at, trailer.body_len, trailer.sha256),
                )
            )
        elif not decoded.is_record and not decoded.must_understand:
            out.skipped += 1
        else:
            var version = decoded.version
            var kind = decoded.kind
            if decoded.is_record:
                version = found.header[0]
                kind = found.header[1]
            out.kept.append(ReplayKept(found.at, version, kind, trailer.seq))


def check_record[F: LaneFiles](mut files: F, stored: StoredRecord) raises LaneError:
    """Checks that the record `stored` is in its lane file as it was written:
    a record whose framing and CRC hold at its offset, of its length, whose
    trailer has its sequence number, body length and SHA-256 and the outcome
    `live`. Its body's chunks are not read. Raises `LaneError.record` when it
    is not, and the error of a read of the file that failed."""
    var file = stored.at.file
    var length = UInt64(0)
    try:
        length = files.len(file)
    except e:
        raise LaneError.on_file("read", file, e)
    var scanned = _scan_record(files, file, length, stored.at.offset)
    var written = TrailerRead(stored.seq, stored.body_len, stored.sha256, RecordOutcome.LIVE)
    if scanned:
        var found = scanned.take()
        if found.at == stored.at and decode_trailer(Span(found.trailer)) == written:
            return
    raise LaneError.record(file, stored.at.offset)


struct _Found(Copyable, Movable):
    """A record whose framing and CRC hold: its header and trailer bytes after
    their magic and length, and where it is."""

    var header: List[UInt8]
    var trailer: List[UInt8]
    var at: RecordAt

    def __init__(out self, var header: List[UInt8], var trailer: List[UInt8], at: RecordAt):
        self.header = header^
        self.trailer = trailer^
        self.at = at


def _read[
    F: LaneFiles
](mut files: F, file: LaneName, offset: UInt64, n: Int) raises LaneError -> Optional[List[UInt8]]:
    """`n` bytes from `offset`, or none when the file ends first."""
    var bytes = List[UInt8]()
    try:
        bytes = files.read_at(file, offset, n)
    except e:
        raise LaneError.on_file("read", file, e)
    if len(bytes) != n:
        return None
    return bytes^


def _magic_is(bytes: List[UInt8], magic: List[UInt8]) -> Bool:
    for i in range(4):
        if bytes[i] != magic[i]:
            return False
    return True


def _scan_record[
    F: LaneFiles
](mut files: F, file: LaneName, length: UInt64, offset: UInt64) raises LaneError -> Optional[_Found]:
    """The record at `offset` of the lane file `file` of `length` bytes, or none
    when it is bad."""
    var prefix_read = _read(files, file, offset, LANE_HEADER_PREFIX_BYTES)
    if not prefix_read:
        return None
    var prefix = prefix_read.take()
    var header_len = Int(le32_at(prefix, 4))
    if not _magic_is(prefix, record_magic()) or header_len < 3 or header_len > LANE_MAX_HEADER_BYTES:
        return None
    var body = offset + UInt64(LANE_HEADER_PREFIX_BYTES) + UInt64(header_len)
    var header_read = _read(files, file, offset + UInt64(LANE_HEADER_PREFIX_BYTES), header_len)
    if not header_read:
        return None
    var header = header_read.take()
    var trailer_at = _step_over_body(files, file, length, body)
    if not trailer_at:
        return None
    var tprefix_read = _read(files, file, trailer_at.value(), LANE_TRAILER_PREFIX_BYTES)
    if not tprefix_read:
        return None
    var tprefix = tprefix_read.take()
    var trailer_len = Int(le16_at(tprefix, 4))
    if (
        not _magic_is(tprefix, trailer_magic())
        or trailer_len < LANE_TRAILER_V1_BYTES
        or trailer_len > LANE_MAX_TRAILER_BYTES
    ):
        return None
    var rest_at = trailer_at.value() + UInt64(LANE_TRAILER_PREFIX_BYTES)
    var trailer_read = _read(files, file, rest_at, trailer_len)
    if not trailer_read:
        return None
    var trailer = trailer_read.take()
    var crc_at = len(trailer) - 4
    var crc = le32_at(trailer, crc_at)
    var sum = crc32c(Span(prefix))
    sum = crc32c_append(sum, Span(header))
    sum = crc32c_append(sum, Span(tprefix))
    sum = crc32c_append(sum, Span(trailer)[:crc_at])
    if sum != crc:
        return None
    trailer.resize(crc_at, UInt8(0))
    var end = rest_at + UInt64(trailer_len)
    return _Found(header^, trailer^, RecordAt(file, offset, body, end - offset))


def _step_over_body[
    F: LaneFiles
](mut files: F, file: LaneName, length: UInt64, start: UInt64) raises LaneError -> Optional[UInt64]:
    """Steps over the chunks of a body that starts at `start`, reading only
    their frames; the offset of the trailer, or none when a frame is bad or
    the file ends first."""
    var at = start
    while True:
        var frame = _read(files, file, at, LANE_FRAME_BYTES)
        if not frame:
            return None
        var decoded = decode_frame(Span(frame.value()))
        var chunk = decoded[0]
        var crc = decoded[1]
        at += UInt64(LANE_FRAME_BYTES)
        if chunk == 0:
            if crc == 0:
                return at
            return None
        at += UInt64(chunk)
        if Int(chunk) > LANE_CHUNK_BYTES or at > length:
            return None
