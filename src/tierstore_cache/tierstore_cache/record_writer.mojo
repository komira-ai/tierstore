# =============================================================================
# record_writer.mojo: `RecordWriter`, a record being written into a lane (the
# Rust release's `RecordWriter` of
# crates/tierstore/src/server/outbox/lanes.rs; docs/design/ack-levels.md 6.1).
# Its bytes go to the lane file a chunk at a time; at most one chunk and the
# header are held. `commit_gated` ends it live, and `abort`, or a drop without
# either, ends it void.
#
# The sequence number is assigned as the trailer is written, so sequence order
# is commit order, and a void record takes none. A chunk of up to 1 MiB is
# written when it fills; the rest of the body and the trailer are written in
# one write at the end.
#
# What differs from the Rust release, whose `commit_gated` takes two closures
# and, for a `disk` record, waits for its group commit round:
#
#   - `live` is a plain `Bool`: the owner asks whether the node's claim still
#     holds at the instant of the call, and nothing can change it between
#     the question and the trailer's write.
#   - `then`, which the Rust release runs under the lock of the sequence
#     numbers once the trailer is written, is the owner's code after the call
#     returns: nothing runs between them, so the records reach it in sequence
#     order.
#   - A live `disk` record's answer waits for a round of the group commit.
#     `commit_gated` does not wait: it answers with the round
#     (`RecordEnded.round`), and the owner calls `Lanes.wait_round`, which runs
#     the round (syncing each file written since the round before, one after
#     the other) when none is open. `commit` is the two calls in one.
#
# A record dropped before it ended (its client went away) ends void: the
# destructor gives it up, as the Rust release's `Drop` does.
# =============================================================================

from crypto import Sha256
from hashing import crc32c

from .group_commit import CommitRound
from .lane_core import LaneSlot, LanesCore
from .lane_error import LaneError
from .lane_files import LaneFiles, LaneName
from .outbox_format import (
    LANE_CHUNK_BYTES,
    LANE_FRAME_BYTES,
    BehindLevel,
    OutboxKind,
    RecordHeader,
    RecordOutcome,
    RecordTrailer,
    chunk_frame,
)
from .outbox_record import RecordAt, StoredRecord


struct RecordEnded(Copyable, Movable, Writable):
    """How a record that reached its trailer ended (`RecordWriter.commit_gated`):
    live (indexed, served and copied) or void at its trailer (its body is in
    its lane, and nothing of it is indexed or copied; `stored.seq` is 0 and its
    body's length and SHA-256 are the real ones, so that its body can be read
    back from its lane once)."""

    var live: Bool
    var stored: StoredRecord
    var round: Optional[CommitRound]
    """For a live `disk` record, the round of the group commit its answer waits
    for (`Lanes.wait_round`); none otherwise."""

    def __init__(out self, live: Bool, var stored: StoredRecord, round: Optional[CommitRound]):
        self.live = live
        self.stored = stored^
        self.round = round

    def write_to[W: Writer](self, mut writer: W):
        """`live` or `void`, then the record."""
        if self.live:
            writer.write("live ")
        else:
            writer.write("void ")
        writer.write(self.stored)


struct RecordWriter[F: LaneFiles](Movable):
    """A record being written into a lane."""

    var _core: LanesCore[Self.F]
    # The lane, until the record ends.
    var _lane: Optional[LaneSlot]
    var _kind: OutboxKind
    var _level: BehindLevel
    var _declared_len: Optional[UInt64]
    # The CRC32C of the header's bytes.
    var _header_crc: UInt32
    var _header_len: UInt64
    # The bytes of the record written to the file so far.
    var _flushed: UInt64
    # The record's bytes not yet written; the current chunk's frame is at
    # `_chunk_at`, its bytes after it.
    var _pending: List[UInt8]
    var _chunk_at: Int
    var _hasher: Sha256
    var _body_len: UInt64
    # A write of the record failed: it can only be given up, and its lane is
    # broken.
    var _failed: Bool

    def __init__(
        out self,
        var core: LanesCore[Self.F],
        lane: LaneSlot,
        header: RecordHeader,
        var encoded: List[UInt8],
    ):
        """`Lanes.begin` is the way in: a record of `header`, whose
        bytes are `encoded`, in `lane`."""
        var header_crc = crc32c(Span(encoded))
        var header_len = UInt64(len(encoded))
        var chunk_at = len(encoded)
        for _ in range(LANE_FRAME_BYTES):
            encoded.append(UInt8(0))
        self._core = core^
        self._lane = lane
        self._kind = header.kind
        self._level = header.level
        self._declared_len = header.declared_len
        self._header_crc = header_crc
        self._header_len = header_len
        self._flushed = 0
        self._pending = encoded^
        self._chunk_at = chunk_at
        self._hasher = Sha256()
        self._body_len = 0
        self._failed = False

    def __deinit__(deinit self):
        """A record dropped before it ended ends void."""
        try:
            self._give_up()
        except:
            pass

    def write(mut self, data: Span[UInt8, _]) raises LaneError:
        """Appends `data` to the body, writing each chunk that fills. Raises
        `LaneError.failed` for a record that ended or whose write failed,
        `delete_body` for a delete given bytes, and `length` for a body that
        passes the length its request declared (the record is then still
        usable)."""
        self._usable()
        if self._kind == OutboxKind.DELETE and len(data) > 0:
            raise LaneError.delete_body()
        var got = self._body_len + UInt64(len(data))
        if self._declared_len and got > self._declared_len.value():
            raise LaneError.length(self._declared_len.value(), got)
        var at = 0
        while at < len(data):
            var room = LANE_CHUNK_BYTES - self._chunk_bytes()
            var now = min(room, len(data) - at)
            var part = data[at : at + now]
            self._pending.extend(part)
            self._hasher.update(part)
            self._body_len += UInt64(now)
            at += now
            if self._chunk_bytes() == LANE_CHUNK_BYTES:
                self._seal()
                var lane = self._lane_now()
                self._write_out(lane, self._chunk_at)

    def commit(var self) raises LaneError -> StoredRecord:
        """Ends the record live: `commit_gated` with the claim held, then, for
        a `disk` record, the wait for its round (the round is run here when
        none is open). A body whose length is not the one the request
        declared ends void. Raises `LaneError.round_held` when the round is
        open (`Lanes.begin_round`): the owner ends it and waits again with
        `Lanes.wait_round`."""
        var core = self._core.copy()
        var ended = self^.commit_gated(True)
        if ended.round:
            if not core._state[].wait_round(ended.round.value()):
                raise LaneError.round_held()
        return ended.stored.copy()

    def commit_gated(var self, live: Bool) raises LaneError -> RecordEnded:
        """Ends the record: writes what is left of the body and the trailer,
        with the next sequence number, in one write. When `live` is false (the
        node's claim lapsed: `docs/design/write-behind-ownership.md` 4.2) the
        record ends void instead, takes no sequence number and is not synced.
        A body whose length is not the one the request declared ends void, and
        raises `LaneError.length`. A sync that failed before raises its
        failure, and the record ends void."""
        self._usable()
        if self._declared_len and self._declared_len.value() != self._body_len:
            self._give_up()
            raise LaneError.length(self._declared_len.value(), self._body_len)
        var lane = self._lane_now()
        self._end_body()
        var sha256 = Array[UInt8, 32](fill=0)
        self._hasher.finalize_into(sha256)
        self._core._state[].commit.check()
        var seq = UInt64(0)
        var digest = Array[UInt8, 32](fill=0)
        var outcome = RecordOutcome.VOID
        if live:
            seq = self._core._state[].next_seq
            digest = sha256.copy()
            outcome = RecordOutcome.LIVE
        var trailer = RecordTrailer(seq, self._body_len, digest, outcome)
        self._pending.extend(trailer.encode(self._header_crc))
        self._write_out(lane, len(self._pending))
        if live:
            self._core._state[].next_seq += 1
        var at = RecordAt(lane.file, lane.end, lane.end + self._header_len, self._flushed)
        var stored = StoredRecord(seq, at, self._body_len, sha256)
        var round = Optional[CommitRound]()
        if live:
            round = self._core._state[].commit.written(lane.file)
        self._lane = None
        self._core._state[].give_back(LaneSlot(lane.file, at.end(), False))
        if not live:
            return RecordEnded(False, stored^, None)
        if self._level == BehindLevel.DISK:
            return RecordEnded(True, stored^, round)
        return RecordEnded(True, stored^, None)

    def abort(var self) raises LaneError:
        """Ends the record void: nothing of it is indexed or visible, and its
        space is dead. Raises the error of the write of the void trailer when
        it fails."""
        self._give_up()

    def _give_up(mut self) raises LaneError:
        """Writes the void trailer and gives the lane back; a lane whose write
        failed is given back broken, with nothing more written. Does nothing
        once the record has ended."""
        if not self._lane:
            return
        var lane = self._lane.value()
        self._lane = None
        var failure = Optional[LaneError]()
        if not self._failed:
            self._end_body()
            var trailer = RecordTrailer(
                0, self._body_len, Array[UInt8, 32](fill=0), RecordOutcome.VOID
            )
            self._pending.extend(trailer.encode(self._header_crc))
            try:
                self._write_out(lane, len(self._pending))
            except e:
                failure = e^
        lane.broken = self._failed
        lane.end += self._flushed
        self._core._state[].give_back(lane)
        if failure:
            raise failure.take()

    def _usable(self) raises LaneError:
        if self._failed or not self._lane:
            raise LaneError.failed()

    def _lane_now(self) -> LaneSlot:
        """The lane of a record that has not ended (`_usable` was called)."""
        return self._lane.value()

    def _chunk_bytes(self) -> Int:
        """The bytes of the current chunk."""
        return len(self._pending) - self._chunk_at - LANE_FRAME_BYTES

    def _seal(mut self):
        """Fills in the current chunk's frame and starts the next chunk."""
        var frame = chunk_frame(Span(self._pending)[self._chunk_at + LANE_FRAME_BYTES :])
        for i in range(LANE_FRAME_BYTES):
            self._pending[self._chunk_at + i] = frame[i]
        self._chunk_at = len(self._pending)
        for _ in range(LANE_FRAME_BYTES):
            self._pending.append(UInt8(0))

    def _end_body(mut self):
        """Seals the current chunk unless it is empty: the empty chunk after it
        ends the body."""
        if self._chunk_bytes() > 0:
            self._seal()

    def _write_out(mut self, lane: LaneSlot, upto: Int) raises LaneError:
        """Writes the first `upto` pending bytes at the record's next offset in
        `lane`'s file; a failure breaks the record and its lane."""
        var offset = lane.end + self._flushed
        try:
            self._core._state[].files.write_at(lane.file, offset, List[UInt8](Span(self._pending)[:upto]))
        except e:
            self._failed = True
            raise LaneError.on_file("write", lane.file, e)
        self._flushed += UInt64(upto)
        var rest = List[UInt8](Span(self._pending)[upto:])
        self._pending = rest^
        self._chunk_at -= min(upto, self._chunk_at)

