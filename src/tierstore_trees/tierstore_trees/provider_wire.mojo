# =============================================================================
# provider_wire.mojo: the messages of the mount provider contract,
# `tierstore.mount.v1` (crates/tierstore-trees-api/proto/tierstore/mount/v1/
# mount.proto of the Rust release), and their protobuf bytes, through komira's
# `protobuf`.
#
# The same messages are served under the old package name,
# `jobscheduler.provider.v1` (the front, provider_front.mojo): the package
# name is in the path of a call alone, never in its bytes.
#
# The bytes are proto3's, as prost writes and reads them: a field at its
# default (0, an empty string, no message) writes no byte; the fields are
# written in their numbers' order; a reader skips a field it does not know
# (so a later contract's request is read), takes the last of a scalar field
# written twice and merges a message field written twice. A string that is
# not UTF-8, a field of the wrong wire type, and bytes that end inside a field
# are malformed; a varint of an `int32` or a `uint32` field is cut to its low
# 32 bits.
# =============================================================================

from std.collections import Optional

from protobuf import (
    PB_WIRE_LEN,
    PB_WIRE_VARINT,
    PbFieldCursor,
    pb_write_message_field,
    pb_write_string_field,
    pb_write_varint_field,
)

comptime PACKAGE = "tierstore.mount.v1"
"""The protobuf package the provider serves."""

comptime LEGACY_PACKAGE = "jobscheduler.provider.v1"
"""The package the contract had before it moved to tierstore, served too."""

comptime SERVICE = "MountProvider"
"""The service of the contract."""

comptime MODE_UNSPECIFIED: Int32 = 0
"""No mode named: a read-only tree."""
comptime MODE_READ_ONLY: Int32 = 1
comptime MODE_READ_WRITE: Int32 = 2
comptime MODE_COPY_ON_WRITE: Int32 = 3


def method_path(method: String) -> String:
    """The gRPC path of `method` under the current package:
    `/tierstore.mount.v1.MountProvider/<method>`."""
    return String("/", PACKAGE, ".", SERVICE, "/", method)


@fieldwise_init
struct Source(Copyable, Equatable, Movable, Writable):
    """Who asks and for what: `Source` of the contract."""

    var agent: String
    var run: String
    var index: UInt32
    var attempt: UInt64
    """The attempt of the run on the agent; 0 if the agent names none."""

    def __eq__(self, other: Self) -> Bool:
        return (
            self.agent == other.agent
            and self.run == other.run
            and self.index == other.index
            and self.attempt == other.attempt
        )

    def __ne__(self, other: Self) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.agent, "/", self.run, "/", self.index, "/a", self.attempt)

    def encode(self) -> List[UInt8]:
        var out = List[UInt8]()
        if self.agent.byte_length() > 0:
            pb_write_string_field(out, 1, self.agent)
        if self.run.byte_length() > 0:
            pb_write_string_field(out, 2, self.run)
        if self.index != 0:
            pb_write_varint_field(out, 3, UInt64(self.index))
        if self.attempt != 0:
            pb_write_varint_field(out, 4, self.attempt)
        return out^


def _empty_source() -> Source:
    return Source(String(), String(), 0, 0)


@fieldwise_init
struct PrepareRequest(Copyable, Movable):
    """`PrepareRequest`: make the tree of `ref` ready for `source`."""

    var source: Optional[Source]
    var tree_ref: String
    """The key of the tree's list in the store: `<prefix>l/<64 hex>`."""
    var mode: Int32
    var host: String
    """The host the run is on; the provider takes no account of it."""

    def encode(self) -> List[UInt8]:
        var out = List[UInt8]()
        _write_source(out, self.source)
        if self.tree_ref.byte_length() > 0:
            pb_write_string_field(out, 2, self.tree_ref)
        if self.mode != 0:
            pb_write_varint_field(out, 3, _int32_wire(self.mode))
        if self.host.byte_length() > 0:
            pb_write_string_field(out, 4, self.host)
        return out^

    @staticmethod
    def decode(bytes: Span[UInt8, _]) raises -> PrepareRequest:
        var out = PrepareRequest(None, String(), 0, String())
        var cursor = PbFieldCursor.over(bytes)
        while cursor.has_next():
            var tag = cursor.next_tag()
            if tag.field_number == 1:
                _read_source(cursor, tag.wire_type, out.source)
            elif tag.field_number == 2:
                out.tree_ref = _read_text(cursor, tag.wire_type, "PrepareRequest.ref")
            elif tag.field_number == 3:
                out.mode = _int32_of(_read_number(cursor, tag.wire_type, "PrepareRequest.mode"))
            elif tag.field_number == 4:
                out.host = _read_text(cursor, tag.wire_type, "PrepareRequest.host")
            else:
                cursor.skip()
        return out^


@fieldwise_init
struct SourceRequest(Copyable, Movable):
    """`MountRequest` and `ReleaseRequest`: one source, field 1."""

    var source: Optional[Source]

    def encode(self) -> List[UInt8]:
        var out = List[UInt8]()
        _write_source(out, self.source)
        return out^

    @staticmethod
    def decode(bytes: Span[UInt8, _]) raises -> SourceRequest:
        var out = SourceRequest(None)
        var cursor = PbFieldCursor.over(bytes)
        while cursor.has_next():
            var tag = cursor.next_tag()
            if tag.field_number == 1:
                _read_source(cursor, tag.wire_type, out.source)
            else:
                cursor.skip()
        return out^


@fieldwise_init
struct KeptAttempt(Copyable, Movable):
    """`KeptAttempt`: an attempt of a run a sweep keeps, with every later
    one."""

    var run: String
    var attempt: UInt64


@fieldwise_init
struct SweepRequest(Copyable, Movable):
    """`SweepRequest`: release every source of `agent` but the runs it
    keeps."""

    var agent: String
    var keep: List[String]
    var keep_attempts: List[KeptAttempt]

    def encode(self) -> List[UInt8]:
        var out = List[UInt8]()
        if self.agent.byte_length() > 0:
            pb_write_string_field(out, 1, self.agent)
        for i in range(len(self.keep)):
            pb_write_string_field(out, 2, self.keep[i])
        for i in range(len(self.keep_attempts)):
            var kept = List[UInt8]()
            if self.keep_attempts[i].run.byte_length() > 0:
                pb_write_string_field(kept, 1, self.keep_attempts[i].run)
            if self.keep_attempts[i].attempt != 0:
                pb_write_varint_field(kept, 2, self.keep_attempts[i].attempt)
            pb_write_message_field(out, 3, kept)
        return out^

    @staticmethod
    def decode(bytes: Span[UInt8, _]) raises -> SweepRequest:
        var out = SweepRequest(String(), List[String](), List[KeptAttempt]())
        var cursor = PbFieldCursor.over(bytes)
        while cursor.has_next():
            var tag = cursor.next_tag()
            if tag.field_number == 1:
                out.agent = _read_text(cursor, tag.wire_type, "SweepRequest.agent")
            elif tag.field_number == 2:
                out.keep.append(_read_text(cursor, tag.wire_type, "SweepRequest.keep"))
            elif tag.field_number == 3:
                _expect(tag.wire_type, PB_WIRE_LEN, "SweepRequest.keep_attempts")
                var sub = cursor.read_message()
                var kept = KeptAttempt(String(), 0)
                while sub.has_next():
                    var inner = sub.next_tag()
                    if inner.field_number == 1:
                        kept.run = _read_text(sub, inner.wire_type, "KeptAttempt.run")
                    elif inner.field_number == 2:
                        kept.attempt = _read_number(sub, inner.wire_type, "KeptAttempt.attempt")
                    else:
                        sub.skip()
                out.keep_attempts.append(kept^)
            else:
                cursor.skip()
        return out^


@fieldwise_init
struct PrepareStep(Copyable, Movable):
    """`PrepareStep`: one step of a preparation and its milliseconds."""

    var name: String
    var ms: UInt64


@fieldwise_init
struct MountResponse(Copyable, Movable):
    """`MountResponse`: where the tree is, and how its preparation went (the
    contract lets a provider leave the timings out)."""

    var path: String
    var prepare_ms: UInt64
    var prepare_steps: List[PrepareStep]

    def encode(self) -> List[UInt8]:
        var out = List[UInt8]()
        if self.path.byte_length() > 0:
            pb_write_string_field(out, 1, self.path)
        if self.prepare_ms != 0:
            pb_write_varint_field(out, 2, self.prepare_ms)
        for i in range(len(self.prepare_steps)):
            var step = List[UInt8]()
            if self.prepare_steps[i].name.byte_length() > 0:
                pb_write_string_field(step, 1, self.prepare_steps[i].name)
            if self.prepare_steps[i].ms != 0:
                pb_write_varint_field(step, 2, self.prepare_steps[i].ms)
            pb_write_message_field(out, 3, step)
        return out^

    @staticmethod
    def decode(bytes: Span[UInt8, _]) raises -> MountResponse:
        var out = MountResponse(String(), 0, List[PrepareStep]())
        var cursor = PbFieldCursor.over(bytes)
        while cursor.has_next():
            var tag = cursor.next_tag()
            if tag.field_number == 1:
                out.path = _read_text(cursor, tag.wire_type, "MountResponse.path")
            elif tag.field_number == 2:
                out.prepare_ms = _read_number(cursor, tag.wire_type, "MountResponse.prepare_ms")
            elif tag.field_number == 3:
                _expect(tag.wire_type, PB_WIRE_LEN, "MountResponse.prepare_steps")
                var sub = cursor.read_message()
                var step = PrepareStep(String(), 0)
                while sub.has_next():
                    var inner = sub.next_tag()
                    if inner.field_number == 1:
                        step.name = _read_text(sub, inner.wire_type, "PrepareStep.name")
                    elif inner.field_number == 2:
                        step.ms = _read_number(sub, inner.wire_type, "PrepareStep.ms")
                    else:
                        sub.skip()
                out.prepare_steps.append(step^)
            else:
                cursor.skip()
        return out^


def sweep_response(released: UInt32) -> List[UInt8]:
    """The bytes of `SweepResponse{released}`."""
    var out = List[UInt8]()
    if released != 0:
        pb_write_varint_field(out, 1, UInt64(released))
    return out^


def sweep_released(bytes: Span[UInt8, _]) raises -> UInt32:
    """The `released` of the bytes of a `SweepResponse`."""
    var released = UInt32(0)
    var cursor = PbFieldCursor.over(bytes)
    while cursor.has_next():
        var tag = cursor.next_tag()
        if tag.field_number == 1:
            released = UInt32(_read_number(cursor, tag.wire_type, "SweepResponse.released") & 0xFFFFFFFF)
        else:
            cursor.skip()
    return released


# ---- helpers -------------------------------------------------------------------


def _write_source(mut out: List[UInt8], source: Optional[Source]):
    if source:
        pb_write_message_field(out, 1, source.value().encode())


def _read_source[o: Origin[mut=False]](mut cursor: PbFieldCursor[o], wire_type: Int, mut into: Optional[Source]) raises:
    """Reads the source of field 1 into `into`, merged with the one read
    before if there was one."""
    _expect(wire_type, PB_WIRE_LEN, "source")
    var sub = cursor.read_message()
    var source = into.value().copy() if into else _empty_source()
    while sub.has_next():
        var tag = sub.next_tag()
        if tag.field_number == 1:
            source.agent = _read_text(sub, tag.wire_type, "Source.agent")
        elif tag.field_number == 2:
            source.run = _read_text(sub, tag.wire_type, "Source.run")
        elif tag.field_number == 3:
            source.index = UInt32(_read_number(sub, tag.wire_type, "Source.index") & 0xFFFFFFFF)
        elif tag.field_number == 4:
            source.attempt = _read_number(sub, tag.wire_type, "Source.attempt")
        else:
            sub.skip()
    into = source^


def _expect(wire_type: Int, wanted: Int, field: String) raises:
    if wire_type != wanted:
        raise Error(String("the field ", field, " has wire type ", wire_type, ", not ", wanted))


def _read_text[o: Origin[mut=False]](mut cursor: PbFieldCursor[o], wire_type: Int, field: String) raises -> String:
    _expect(wire_type, PB_WIRE_LEN, field)
    var bytes = cursor.read_bytes()
    if not is_utf8(bytes):
        raise Error(String("the field ", field, " is not UTF-8"))
    return String(unsafe_from_utf8=Span(bytes))


def _read_number[o: Origin[mut=False]](mut cursor: PbFieldCursor[o], wire_type: Int, field: String) raises -> UInt64:
    _expect(wire_type, PB_WIRE_VARINT, field)
    return cursor.read_varint()


def _int32_of(value: UInt64) -> Int32:
    """The `int32` a varint carries: its low 32 bits, two's complement."""
    var low = value & 0xFFFFFFFF
    if low >= 0x80000000:
        return Int32(Int64(low) - 0x100000000)
    return Int32(low)


def _int32_wire(value: Int32) -> UInt64:
    """The varint of an `int32`: a negative one sign-extended to 64 bits."""
    return UInt64(Int64(value))


def is_utf8(bytes: List[UInt8]) -> Bool:
    """Whether `bytes` are well-formed UTF-8 (no overlong form, no surrogate,
    nothing past U+10FFFF)."""
    var i = 0
    var n = len(bytes)
    while i < n:
        var b = bytes[i]
        var more: Int
        var low = UInt8(0x80)
        var high = UInt8(0xBF)
        if b < 0x80:
            i += 1
            continue
        elif b >= 0xC2 and b <= 0xDF:
            more = 1
        elif b >= 0xE0 and b <= 0xEF:
            more = 2
            if b == 0xE0:
                low = 0xA0
            elif b == 0xED:
                high = 0x9F
        elif b >= 0xF0 and b <= 0xF4:
            more = 3
            if b == 0xF0:
                low = 0x90
            elif b == 0xF4:
                high = 0x8F
        else:
            return False
        if i + more >= n:
            return False
        var first = bytes[i + 1]
        if first < low or first > high:
            return False
        for k in range(2, more + 1):
            if (bytes[i + k] & 0xC0) != 0x80:
                return False
        i += more + 1
    return True
