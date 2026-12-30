# =============================================================================
# body_reader.mojo: `BodyReader`, the body of a record read a chunk at a time,
# checking as it goes (the Rust release's `BodyReader` of
# crates/tierstore/src/server/outbox/lanes.rs).
#
# A reader of the whole body checks each chunk's CRC32C, the body's length
# and its SHA-256. A reader of a window (`first` and a length) steps over the
# chunks before it reading only their frames, checks the CRC32C of each chunk
# it reads, and gives only the bytes of the window; the SHA-256 of the whole
# body is not checked. A check that fails is a `LaneError.body` naming the
# file, the offset and the check (`BodyFault`), and a reader that failed or
# ended reads nothing more.
# =============================================================================

from crypto import Sha256
from hashing import crc32c

from .lane_bytes import digest_equal
from .lane_core import LanesCore
from .lane_error import BodyFault, LaneError
from .lane_files import LaneFiles, LaneName
from .outbox_format import LANE_CHUNK_BYTES, LANE_FRAME_BYTES, decode_frame
from .outbox_record import StoredRecord


struct BodyReader[F: LaneFiles](Movable):
    """Reads the body of a record a chunk at a time, checking as it goes."""

    var _core: LanesCore[Self.F]
    var _file: LaneName
    var _pos: UInt64
    var _body_len: UInt64
    var _sha256: Array[UInt8, 32]
    var _read: UInt64
    var _hasher: Sha256
    var _done: Bool
    # The bytes of the body to give, from and to, when not the whole of it.
    var _windowed: Bool
    var _first: UInt64
    var _end: UInt64

    def __init__(out self, var core: LanesCore[Self.F], record: StoredRecord):
        """A reader of the body of `record` (`Lanes.body` is the way in)."""
        self._core = core^
        self._file = record.at.file
        self._pos = record.at.body
        self._body_len = record.body_len
        self._sha256 = record.sha256.copy()
        self._read = 0
        self._hasher = Sha256()
        self._done = False
        self._windowed = False
        self._first = 0
        self._end = 0

    def window(mut self, first: UInt64, length: UInt64):
        """Limits the reader to `length` bytes of the body from its byte
        `first` (`Lanes.body_window` is the way in)."""
        self._windowed = True
        self._first = first
        self._end = UInt64(0xFFFFFFFFFFFFFFFF)
        if length < self._end - first:
            self._end = first + length
        self._done = length == 0

    def next_chunk(mut self) raises LaneError -> Optional[List[UInt8]]:
        """The next chunk's bytes, or none at the end, once the body's length
        and SHA-256 are those of the trailer; raises the first check that
        failed."""
        if self._done:
            return None
        var frame = self._read_exact(LANE_FRAME_BYTES)
        var decoded = decode_frame(Span(frame))
        var length = decoded[0]
        var crc = decoded[1]
        if self._windowed:
            return self._next_in_window(length, crc)
        if length == 0:
            if self._read != self._body_len:
                raise self._fault(BodyFault.LENGTH)
            var sha256 = Array[UInt8, 32](fill=0)
            self._hasher.finalize_into(sha256)
            if not digest_equal(sha256, self._sha256):
                raise self._fault(BodyFault.DIGEST)
            self._done = True
            return None
        if Int(length) > LANE_CHUNK_BYTES or self._read + UInt64(length) > self._body_len:
            raise self._fault(BodyFault.LENGTH)
        self._pos += UInt64(LANE_FRAME_BYTES)
        var bytes = self._read_exact(Int(length))
        if crc32c(Span(bytes)) != crc:
            raise self._fault(BodyFault.CRC)
        self._pos += UInt64(length)
        self._read += UInt64(length)
        self._hasher.update(Span(bytes))
        return bytes^

    def _next_in_window(mut self, var length: UInt32, var crc: UInt32) raises LaneError -> Optional[List[UInt8]]:
        """The next chunk of the window, whose frame, of a chunk of `length`
        bytes and CRC `crc`, was just read: the chunks before the window are
        stepped over unread."""
        while True:
            if length == 0 or Int(length) > LANE_CHUNK_BYTES:
                # The body ended before the window did, or a frame is not one.
                raise self._fault(BodyFault.LENGTH)
            var chunk_end = self._read + UInt64(length)
            self._pos += UInt64(LANE_FRAME_BYTES)
            if chunk_end > self._first:
                break
            self._pos += UInt64(length)
            self._read = chunk_end
            var frame = self._read_exact(LANE_FRAME_BYTES)
            var decoded = decode_frame(Span(frame))
            length = decoded[0]
            crc = decoded[1]
        var bytes = self._read_exact(Int(length))
        if crc32c(Span(bytes)) != crc:
            raise self._fault(BodyFault.CRC)
        var start = self._read
        self._pos += UInt64(length)
        self._read += UInt64(length)
        if self._read >= self._end:
            self._done = True
        var from_at = Int(max(self._first, start) - start)
        var to_at = Int(min(self._end, self._read) - start)
        return List[UInt8](Span(bytes)[from_at:to_at])

    def read_all(mut self) raises LaneError -> List[UInt8]:
        """The whole body (or the whole window), checked: for bodies that are
        small."""
        var all = List[UInt8]()
        while True:
            var chunk = self.next_chunk()
            if not chunk:
                break
            all.extend(Span(chunk.value()))
        return all^

    def _read_exact(mut self, n: Int) raises LaneError -> List[UInt8]:
        var bytes = List[UInt8]()
        try:
            bytes = self._core._state[].files.read_at(self._file, self._pos, n)
        except e:
            raise LaneError.on_file("read", self._file, e)
        if len(bytes) < n:
            raise self._fault(BodyFault.SHORT)
        return bytes^

    def _fault(mut self, fault: BodyFault) -> LaneError:
        self._done = True
        return LaneError.body(self._file, self._pos, fault)
