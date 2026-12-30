# =============================================================================
# outbox_index_error.mojo: what the outbox index refuses (the Rust release's
# crates/tierstore-outbox-index/src/error.rs).
#
# A change the index refuses raises an `OutboxIndexError` and leaves the index as it
# was. The error is a typed value, as `LocationError` is: `kind` says which of
# the eight refusals it is, the fields the Rust variant has are set, and it
# writes the Rust error's text word for word (the Display of the Rust `Error`), with the
# key in the quotes and escapes of Rust's `{:?}`.
# =============================================================================

from .outbox_index_types import IndexState, LaneId
from .outbox_seq import OutboxSeq


def _hex_digit(value: UInt8) -> String:
    if value < 10:
        return String(chr(Int(UInt8(48) + value)))
    return String(chr(Int(UInt8(87) + value)))


def _debug_text(text: String) -> String:
    """`text` in double quotes with the escapes of Rust's `{:?}` for a string:
    `\\"`, `\\\\`, `\\n`, `\\r`, `\\t`, `\\0`, and `\\u{x}` for any other ASCII
    control character. Other characters are written as they are."""
    var bytes = text.as_bytes()
    var out = String("\"")
    var run = 0
    for i in range(len(bytes)):
        var b = bytes[i]
        var escape = String()
        if b == 34:
            escape = String("\\\"")
        elif b == 92:
            escape = String("\\\\")
        elif b == 10:
            escape = String("\\n")
        elif b == 13:
            escape = String("\\r")
        elif b == 9:
            escape = String("\\t")
        elif b == 0:
            escape = String("\\0")
        elif b < 32 or b == 127:
            escape = String("\\u{")
            if b >= 16:
                escape += _hex_digit(b >> 4)
            escape += _hex_digit(b & 15)
            escape += "}"
        if escape.byte_length() > 0:
            out += String(text[byte=run:i])
            out += escape
            run = i + 1
    out += String(text[byte=run : len(bytes)])
    out += "\""
    return out^


struct OutboxIndexError(Copyable, Equatable, Movable, Writable):
    """A change the index refuses; the index is unchanged by it. `kind` is one
    of the constants below, and only the fields its refusal names are set (the
    others hold their zero values)."""

    comptime FULL: UInt8 = 0
    """A new record when the index already holds `max_records`
    (`max_records`)."""
    comptime DUPLICATE_SEQ: UInt8 = 1
    """A record whose sequence number the index already holds (`seq`)."""
    comptime UNKNOWN_SEQ: UInt8 = 2
    """A sequence number the index does not hold (`seq`)."""
    comptime WRONG_STATE: UInt8 = 3
    """A change of state from a state that does not allow it (`seq`, its
    `state`, the state the change needs, `wanted`)."""
    comptime OUT_OF_KEY_ORDER: UInt8 = 4
    """A record passing while an older record of its key that is not fenced
    has not (`seq`, its `key`, the key's oldest record that is not fenced,
    `older`)."""
    comptime LANE_SEALED: UInt8 = 5
    """A record put into, or a second seal of, a sealed lane (`lane`)."""
    comptime NO_COMPACTION: UInt8 = 6
    """The end of a compaction when none was planned."""
    comptime MOVE_INTO_COMPACTED_LANE: UInt8 = 7
    """A compacted record moved to the lane it is compacted out of (`seq`,
    `lane`)."""

    var kind: UInt8
    var max_records: Int
    var seq: OutboxSeq
    var state: IndexState
    var wanted: IndexState
    var key: String
    var older: OutboxSeq
    var lane: LaneId

    def __init__(
        out self,
        *,
        kind: UInt8,
        max_records: Int = 0,
        seq: OutboxSeq = OutboxSeq.ZERO,
        state: IndexState = IndexState.WAITING,
        wanted: IndexState = IndexState.WAITING,
        var key: String = String(),
        older: OutboxSeq = OutboxSeq.ZERO,
        lane: LaneId = LaneId(UInt64(0)),
    ):
        self.kind = kind
        self.max_records = max_records
        self.seq = seq
        self.state = state
        self.wanted = wanted
        self.key = key^
        self.older = older
        self.lane = lane

    @staticmethod
    def full(max_records: Int) -> OutboxIndexError:
        """The index holds `max_records` records already."""
        return OutboxIndexError(kind=OutboxIndexError.FULL, max_records=max_records)

    @staticmethod
    def duplicate_seq(seq: OutboxSeq) -> OutboxIndexError:
        """The index holds `seq` already."""
        return OutboxIndexError(kind=OutboxIndexError.DUPLICATE_SEQ, seq=seq)

    @staticmethod
    def unknown_seq(seq: OutboxSeq) -> OutboxIndexError:
        """The index does not hold `seq`."""
        return OutboxIndexError(kind=OutboxIndexError.UNKNOWN_SEQ, seq=seq)

    @staticmethod
    def wrong_state(seq: OutboxSeq, state: IndexState, wanted: IndexState) -> OutboxIndexError:
        """`seq` is in `state`, and the change needs `wanted`."""
        return OutboxIndexError(kind=OutboxIndexError.WRONG_STATE, seq=seq, state=state, wanted=wanted)

    @staticmethod
    def out_of_key_order(seq: OutboxSeq, var key: String, older: OutboxSeq) -> OutboxIndexError:
        """`seq` of `key` cannot pass before the key's older record `older`."""
        return OutboxIndexError(kind=OutboxIndexError.OUT_OF_KEY_ORDER, seq=seq, key=key^, older=older)

    @staticmethod
    def lane_sealed(lane: LaneId) -> OutboxIndexError:
        """`lane` is sealed."""
        return OutboxIndexError(kind=OutboxIndexError.LANE_SEALED, lane=lane)

    @staticmethod
    def no_compaction() -> OutboxIndexError:
        """No lane is being compacted."""
        return OutboxIndexError(kind=OutboxIndexError.NO_COMPACTION)

    @staticmethod
    def move_into_compacted_lane(seq: OutboxSeq, lane: LaneId) -> OutboxIndexError:
        """`seq` cannot move into `lane`, the lane being compacted."""
        return OutboxIndexError(kind=OutboxIndexError.MOVE_INTO_COMPACTED_LANE, seq=seq, lane=lane)

    def __eq__(self, other: OutboxIndexError) -> Bool:
        return (
            self.kind == other.kind
            and self.max_records == other.max_records
            and self.seq == other.seq
            and self.state == other.state
            and self.wanted == other.wanted
            and self.key == other.key
            and self.older == other.older
            and self.lane == other.lane
        )

    def __ne__(self, other: OutboxIndexError) -> Bool:
        return not (self == other)

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's text of the refusal."""
        if self.kind == OutboxIndexError.FULL:
            writer.write("the outbox index holds ", self.max_records, " records, its max_records")
        elif self.kind == OutboxIndexError.DUPLICATE_SEQ:
            writer.write("record ", self.seq.value, " is already in the outbox index")
        elif self.kind == OutboxIndexError.UNKNOWN_SEQ:
            writer.write("record ", self.seq.value, " is not in the outbox index")
        elif self.kind == OutboxIndexError.WRONG_STATE:
            writer.write("record ", self.seq.value, " is ", self.state, ", not ", self.wanted)
        elif self.kind == OutboxIndexError.OUT_OF_KEY_ORDER:
            writer.write(
                "record ",
                self.seq.value,
                " of key ",
                _debug_text(self.key),
                " cannot pass before the key's older record ",
                self.older.value,
            )
        elif self.kind == OutboxIndexError.LANE_SEALED:
            writer.write("lane ", self.lane.value, " is sealed")
        elif self.kind == OutboxIndexError.NO_COMPACTION:
            writer.write("no lane is being compacted")
        else:
            writer.write(
                "record ", self.seq.value, " cannot move into lane ", self.lane.value, ", the lane being compacted"
            )
