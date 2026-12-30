# =============================================================================
# lane_error.mojo: `LaneError`, why a call on the lanes failed (the Rust
# release's `LaneError` of crates/tierstore/src/server/outbox/mod.rs, the
# variants the lane modules raise), and `BodyFault`, why a body read back does
# not check.
#
# `kind` says which variant; the other fields hold what that variant carries.
# `String(error)` is the text: `LaneError: ` and the Rust release's words
# after its `outbox: `.
# =============================================================================

from .lane_files import LaneIoError, LaneName
from .outbox_floor import FloorError


struct BodyFault(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Why a body read back does not check."""

    var _id: UInt8

    comptime CRC = BodyFault(id=UInt8(0))
    """A chunk's bytes do not match its CRC32C."""
    comptime SHORT = BodyFault(id=UInt8(1))
    """The file ends inside the body."""
    comptime LENGTH = BodyFault(id=UInt8(2))
    """The chunks hold more or fewer bytes than the trailer says."""
    comptime DIGEST = BodyFault(id=UInt8(3))
    """The bytes do not hash to the trailer's SHA-256."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: BodyFault) -> Bool:
        return self._id == other._id

    def __ne__(self, other: BodyFault) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's text."""
        if self._id == 0:
            writer.write("a chunk does not match its CRC32C")
        elif self._id == 1:
            writer.write("the body is cut short")
        elif self._id == 2:
            writer.write("the body's length is not its trailer's")
        else:
            writer.write("the body's SHA-256 is not its trailer's")


struct LaneErrorKind(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Which `LaneError` it is."""

    var _id: UInt8

    comptime FILE = LaneErrorKind(id=UInt8(0))
    """A call on one lane file failed: `op`, `file` and `cause`."""
    comptime DIR = LaneErrorKind(id=UInt8(1))
    """The listing or the sync of the outbox directory failed: `cause`."""
    comptime SYNC_FAILED = LaneErrorKind(id=UInt8(2))
    """A group commit's sync failed: this outbox takes no record until the
    process restarts: `file` and `cause`."""
    comptime EMPTY_KEY = LaneErrorKind(id=UInt8(3))
    """A record's key is empty."""
    comptime KEY_TOO_LONG = LaneErrorKind(id=UInt8(4))
    """A record's key is longer than the format holds: `got` bytes."""
    comptime GROUP_TOO_LONG = LaneErrorKind(id=UInt8(5))
    """A record's order group is longer than the format holds: `got` bytes."""
    comptime DELETE_BODY = LaneErrorKind(id=UInt8(6))
    """A delete record was given a body."""
    comptime LENGTH = LaneErrorKind(id=UInt8(7))
    """A body is not of the length its request declared: `declared`, `got`."""
    comptime FAILED = LaneErrorKind(id=UInt8(8))
    """The record ended, or an earlier write of it failed: it can only be
    given up."""
    comptime FLOOR = LaneErrorKind(id=UInt8(9))
    """The floor file does not read: a start does not go on over it."""
    comptime RECORD = LaneErrorKind(id=UInt8(10))
    """A record read back is not as it was written: `file` and `offset`."""
    comptime BODY = LaneErrorKind(id=UInt8(11))
    """A body read back does not check: `file`, `offset` and `fault`."""
    comptime ROUND_HELD = LaneErrorKind(id=UInt8(12))
    """The record ended live and its `disk` answer waits for a group commit
    round the owner holds open: the owner ends the round and waits again."""
    comptime NO_LANES = LaneErrorKind(id=UInt8(13))
    """The configuration asks for fewer than 1 lane: its number is in
    `cause`."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: LaneErrorKind) -> Bool:
        return self._id == other._id

    def __ne__(self, other: LaneErrorKind) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """The variant's name."""
        writer.write(self._id)


struct LaneError(Copyable, Movable, Writable):
    """Why a call on the lanes failed. `kind` says which; the fields a kind
    does not carry are empty or 0."""

    var kind: LaneErrorKind
    # `create`, `read` or `write` for a FILE.
    var op: String
    # The lane file of a FILE, SYNC_FAILED, RECORD or BODY.
    var file: LaneName
    # The offset of a RECORD or a BODY.
    var offset: UInt64
    # What the file system answered, for a FILE, a DIR or a SYNC_FAILED.
    var cause: String
    # The length a request declared, for a LENGTH.
    var declared: UInt64
    # The bytes of a key or a group that is too long, or the bytes a body has.
    var got: UInt64
    var floor: FloorError
    var fault: BodyFault

    def __init__(
        out self,
        kind: LaneErrorKind,
        *,
        op: String = String(),
        file: LaneName = LaneName(0),
        offset: UInt64 = 0,
        cause: String = String(),
        declared: UInt64 = 0,
        got: UInt64 = 0,
        floor: FloorError = FloorError.NOT_A_FLOOR,
        fault: BodyFault = BodyFault.CRC,
    ):
        self.kind = kind
        self.op = op.copy()
        self.file = file
        self.offset = offset
        self.cause = cause.copy()
        self.declared = declared
        self.got = got
        self.floor = floor
        self.fault = fault

    @staticmethod
    def on_file(op: String, file: LaneName, source: LaneIoError) -> LaneError:
        """A call `op` on the lane file `file` that failed with `source`."""
        return LaneError(LaneErrorKind.FILE, op=op, file=file, cause=String(source))

    @staticmethod
    def on_dir(source: LaneIoError) -> LaneError:
        """The listing or the sync of the outbox directory failed."""
        return LaneError(LaneErrorKind.DIR, cause=String(source))

    @staticmethod
    def sync_failed(file: LaneName, cause: String) -> LaneError:
        """The sync of `file` failed first in a round, with `cause`."""
        return LaneError(LaneErrorKind.SYNC_FAILED, file=file, cause=cause)

    @staticmethod
    def empty_key() -> LaneError:
        """A record's key is empty."""
        return LaneError(LaneErrorKind.EMPTY_KEY)

    @staticmethod
    def key_too_long(bytes: Int) -> LaneError:
        """A key of `bytes` bytes."""
        return LaneError(LaneErrorKind.KEY_TOO_LONG, got=UInt64(bytes))

    @staticmethod
    def group_too_long(bytes: Int) -> LaneError:
        """An order group of `bytes` bytes."""
        return LaneError(LaneErrorKind.GROUP_TOO_LONG, got=UInt64(bytes))

    @staticmethod
    def delete_body() -> LaneError:
        """A delete record was given a body."""
        return LaneError(LaneErrorKind.DELETE_BODY)

    @staticmethod
    def length(declared: UInt64, got: UInt64) -> LaneError:
        """A body of `got` bytes where the request declared `declared`."""
        return LaneError(LaneErrorKind.LENGTH, declared=declared, got=got)

    @staticmethod
    def failed() -> LaneError:
        """The record ended, or an earlier write of it failed."""
        return LaneError(LaneErrorKind.FAILED)

    @staticmethod
    def of_floor(floor: FloorError) -> LaneError:
        """The floor file does not read."""
        return LaneError(LaneErrorKind.FLOOR, floor=floor)

    @staticmethod
    def record(file: LaneName, offset: UInt64) -> LaneError:
        """The record at `offset` of `file` is not as it was written."""
        return LaneError(LaneErrorKind.RECORD, file=file, offset=offset)

    @staticmethod
    def body(file: LaneName, offset: UInt64, fault: BodyFault) -> LaneError:
        """The body in `file` fails the check `fault` at `offset`."""
        return LaneError(LaneErrorKind.BODY, file=file, offset=offset, fault=fault)

    @staticmethod
    def round_held() -> LaneError:
        """The round a record's answer waits for is held open by its owner."""
        return LaneError(LaneErrorKind.ROUND_HELD)

    @staticmethod
    def no_lanes(lanes: Int) -> LaneError:
        """A configuration of `lanes` lanes, which is less than 1."""
        return LaneError(LaneErrorKind.NO_LANES, cause=String(lanes))

    def write_to[W: Writer](self, mut writer: W):
        """`LaneError: ` and the Rust release's words."""
        writer.write("LaneError: ")
        if self.kind == LaneErrorKind.FILE:
            writer.write(self.op, " of lane file ", self.file, ": ", self.cause)
        elif self.kind == LaneErrorKind.DIR:
            writer.write("the outbox directory: ", self.cause)
        elif self.kind == LaneErrorKind.SYNC_FAILED:
            writer.write(
                "the sync of lane file ",
                self.file,
                " failed (",
                self.cause,
                "); the outbox takes no record until it restarts",
            )
        elif self.kind == LaneErrorKind.EMPTY_KEY:
            writer.write("a record's key is empty")
        elif self.kind == LaneErrorKind.KEY_TOO_LONG:
            writer.write("a key of ", self.got, " bytes is longer than 1024")
        elif self.kind == LaneErrorKind.GROUP_TOO_LONG:
            writer.write("an order group of ", self.got, " bytes is longer than 1024")
        elif self.kind == LaneErrorKind.DELETE_BODY:
            writer.write("a delete record has no body")
        elif self.kind == LaneErrorKind.LENGTH:
            writer.write("a body of ", self.got, " bytes where the request declared ", self.declared)
        elif self.kind == LaneErrorKind.FAILED:
            writer.write("the record has ended, or an earlier write of it failed")
        elif self.kind == LaneErrorKind.FLOOR:
            writer.write(self.floor)
        elif self.kind == LaneErrorKind.RECORD:
            writer.write("the record at ", self.offset, " of lane file ", self.file, " is not as it was written")
        elif self.kind == LaneErrorKind.BODY:
            writer.write("the body in lane file ", self.file, " at ", self.offset, ": ", self.fault)
        elif self.kind == LaneErrorKind.NO_LANES:
            writer.write("the outbox needs at least 1 lane, not ", self.cause)
        else:
            writer.write("the group commit round the record waits for is held open")
