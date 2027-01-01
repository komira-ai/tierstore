# =============================================================================
# test_provider_wire.mojo: the bytes of the mount provider's messages
# (mount.proto, `tierstore.mount.v1`), pinned to the golden bytes of the Rust
# release's crates/tierstore-trees-api/tests/provider_wire.rs, both ways, and
# what a reader makes of bytes a later or a broken writer sends.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_trees.provider_wire import (
    LEGACY_PACKAGE,
    MODE_COPY_ON_WRITE,
    MODE_READ_ONLY,
    MODE_READ_WRITE,
    MODE_UNSPECIFIED,
    PACKAGE,
    SERVICE,
    KeptAttempt,
    MountResponse,
    PrepareRequest,
    PrepareStep,
    Source,
    SourceRequest,
    SweepRequest,
    method_path,
    sweep_released,
    sweep_response,
)


def _b(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(Span(text.as_bytes()))
    return out^


def _cat(var first: List[UInt8], second: List[UInt8]) -> List[UInt8]:
    first.extend(Span(second))
    return first^


def _of(*bytes: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for b in bytes:
        out.append(UInt8(b))
    return out^


def _same(got: List[UInt8], wanted: List[UInt8]) raises:
    assert_equal(len(got), len(wanted))
    for i in range(len(got)):
        assert_equal(got[i], wanted[i])


def _prepare_golden() -> List[UInt8]:
    """PrepareRequest{source{a1, js.7, 2}, ref cas/l/ab, READ_ONLY, host h}."""
    var out = _of(0x0A, 0x0C, 0x0A, 0x02)
    out = _cat(out^, _b("a1"))
    out = _cat(out^, _of(0x12, 0x04))
    out = _cat(out^, _b("js.7"))
    out = _cat(out^, _of(0x18, 0x02, 0x12, 0x08))
    out = _cat(out^, _b("cas/l/ab"))
    out = _cat(out^, _of(0x18, 0x01, 0x22, 0x01))
    return _cat(out^, _b("h"))


def _release_attempt_golden() -> List[UInt8]:
    """ReleaseRequest{source{a1, js.7, 2, attempt 3}}."""
    var out = _of(0x0A, 0x0E, 0x0A, 0x02)
    out = _cat(out^, _b("a1"))
    out = _cat(out^, _of(0x12, 0x04))
    out = _cat(out^, _b("js.7"))
    return _cat(out^, _of(0x18, 0x02, 0x20, 0x03))


def test_the_names_are_the_ones_of_the_provider_proto() raises:
    """The package is `tierstore.mount.v1`, the package before it
    `jobscheduler.provider.v1`, the service `MountProvider`, and the path of
    Prepare `/tierstore.mount.v1.MountProvider/Prepare`. Catches a renamed
    package or service, which no agent of either name would reach."""
    assert_equal(PACKAGE, "tierstore.mount.v1")
    assert_equal(LEGACY_PACKAGE, "jobscheduler.provider.v1")
    assert_equal(SERVICE, "MountProvider")
    assert_equal(method_path("Prepare"), "/tierstore.mount.v1.MountProvider/Prepare")
    assert_equal(MODE_UNSPECIFIED, 0)
    assert_equal(MODE_READ_ONLY, 1)
    assert_equal(MODE_READ_WRITE, 2)
    assert_equal(MODE_COPY_ON_WRITE, 3)


def test_a_prepare_is_the_golden_bytes_both_ways() raises:
    """A Prepare encodes to the Rust golden bytes (source field 1 with agent
    1, run 2, index 3; ref 2; mode 3; host 4), and the golden bytes with an
    unknown field 9 after them decode to it. Catches a field number or wire
    type that differs from the contract, or a reader that refuses a later
    contract's field."""
    var request = PrepareRequest(Source("a1", "js.7", 2, 0), "cas/l/ab", MODE_READ_ONLY, "h")
    _same(request.encode(), _prepare_golden())
    var later = _cat(_prepare_golden(), _of(0x48, 0x05))
    var read = PrepareRequest.decode(Span(later))
    assert_true(Bool(read.source))
    assert_true(read.source.value() == Source("a1", "js.7", 2, 0))
    assert_equal(read.tree_ref, "cas/l/ab")
    assert_equal(read.mode, MODE_READ_ONLY)
    assert_equal(read.host, "h")


def test_a_sweep_is_the_golden_bytes() raises:
    """A Sweep of agent `a` keeping js.1 and js.2 is agent field 1 and keep
    field 2 repeated, both ways. Catches the kept runs written as one field
    or under another number."""
    var keep = List[String]()
    keep.append("js.1")
    keep.append("js.2")
    var golden = _cat(_of(0x0A, 0x01), _b("a"))
    golden = _cat(golden^, _of(0x12, 0x04))
    golden = _cat(golden^, _b("js.1"))
    golden = _cat(golden^, _of(0x12, 0x04))
    golden = _cat(golden^, _b("js.2"))
    _same(SweepRequest("a", keep^, List[KeptAttempt]()).encode(), golden)
    var read = SweepRequest.decode(Span(golden))
    assert_equal(read.agent, "a")
    assert_equal(len(read.keep), 2)
    assert_equal(read.keep[1], "js.2")
    assert_equal(len(read.keep_attempts), 0)


def test_a_sources_attempt_is_field_4_and_absent_when_0() raises:
    """A Release of attempt 3 ends `0x20 0x03`; with attempt 0 the attempt
    writes no byte, and the source's length is 12, the bytes of a contract
    before attempts; those bytes read as attempt 0. Catches an attempt
    written when it is 0, which an agent before attempts would not expect,
    or read from another field."""
    var attempt = SourceRequest(Source("a1", "js.7", 2, 3))
    _same(attempt.encode(), _release_attempt_golden())
    var read = SourceRequest.decode(Span(_release_attempt_golden()))
    assert_equal(read.source.value().attempt, UInt64(3))
    var old = _of(0x0A, 0x0C)
    var golden = _release_attempt_golden()
    for i in range(2, 14):
        old.append(golden[i])
    _same(SourceRequest(Source("a1", "js.7", 2, 0)).encode(), old)
    assert_equal(SourceRequest.decode(Span(old)).source.value().attempt, UInt64(0))


def test_a_sweep_with_kept_attempts_is_the_golden_bytes() raises:
    """keep_attempts is field 3, a KeptAttempt of run 1 and attempt 2; with
    none, the bytes are those of a contract before it. Catches kept attempts
    written flat, or bytes that change for an agent that names none."""
    var keep = List[String]()
    keep.append("js.1")
    var kept = List[KeptAttempt]()
    kept.append(KeptAttempt("js.1", 2))
    var golden = _cat(_of(0x0A, 0x01), _b("a"))
    golden = _cat(golden^, _of(0x12, 0x04))
    golden = _cat(golden^, _b("js.1"))
    var without = golden.copy()
    golden = _cat(golden^, _of(0x1A, 0x08, 0x0A, 0x04))
    golden = _cat(golden^, _b("js.1"))
    golden = _cat(golden^, _of(0x10, 0x02))
    _same(SweepRequest("a", keep.copy(), kept^).encode(), golden)
    _same(SweepRequest("a", keep^, List[KeptAttempt]()).encode(), without)
    var read = SweepRequest.decode(Span(golden))
    assert_equal(len(read.keep_attempts), 1)
    assert_equal(read.keep_attempts[0].run, "js.1")
    assert_equal(read.keep_attempts[0].attempt, UInt64(2))


def test_a_mounts_times_are_fields_2_and_3_and_absent_when_not_timed() raises:
    """A Mount answer of /p, 18 ms and the steps turn 7 and sidecar 11 is the
    golden bytes both ways; an answer with no timings is the path alone.
    Catches timings under other numbers, or written when there are none."""
    var steps = List[PrepareStep]()
    steps.append(PrepareStep("turn", 7))
    steps.append(PrepareStep("sidecar", 11))
    var golden = _cat(_of(0x0A, 0x02), _b("/p"))
    golden = _cat(golden^, _of(0x10, 0x12, 0x1A, 0x08, 0x0A, 0x04))
    golden = _cat(golden^, _b("turn"))
    golden = _cat(golden^, _of(0x10, 0x07, 0x1A, 0x0B, 0x0A, 0x07))
    golden = _cat(golden^, _b("sidecar"))
    golden = _cat(golden^, _of(0x10, 0x0B))
    _same(MountResponse("/p", 18, steps^).encode(), golden)
    var read = MountResponse.decode(Span(golden))
    assert_equal(read.path, "/p")
    assert_equal(read.prepare_ms, UInt64(18))
    assert_equal(len(read.prepare_steps), 2)
    assert_equal(read.prepare_steps[1].name, "sidecar")
    assert_equal(read.prepare_steps[1].ms, UInt64(11))
    _same(MountResponse("/p", 0, List[PrepareStep]()).encode(), _cat(_of(0x0A, 0x02), _b("/p")))


def test_a_sweeps_answer_is_its_count_and_nothing_for_none() raises:
    """SweepResponse{released 2} is `0x08 0x02` and reads back as 2; none
    released writes no byte and reads as 0. Catches a count under another
    number."""
    _same(sweep_response(2), _of(0x08, 0x02))
    assert_equal(sweep_released(Span(_of(0x08, 0x02))), UInt32(2))
    assert_equal(len(sweep_response(0)), 0)
    assert_equal(sweep_released(Span(List[UInt8]())), UInt32(0))


def test_a_message_of_no_bytes_is_every_field_at_its_default() raises:
    """Empty bytes read as a Prepare with no source, no ref, mode 0 and no
    host, and a Sweep of no agent. Catches a reader that refuses an empty
    message, which is how an agent sends a request of defaults."""
    var empty = List[UInt8]()
    var prepare = PrepareRequest.decode(Span(empty))
    assert_false(Bool(prepare.source))
    assert_equal(prepare.tree_ref, "")
    assert_equal(prepare.mode, 0)
    assert_false(Bool(SourceRequest.decode(Span(empty)).source))
    assert_equal(SweepRequest.decode(Span(empty)).agent, "")


def test_a_field_written_twice_is_the_last_and_a_source_twice_is_merged() raises:
    """A mode written 2 then 1 reads 1; a source written as {agent a} then
    {run r} reads as {a, r}, as prost merges a message field. Catches a
    reader that keeps the first value, or replaces a source it should merge."""
    var bytes = _of(0x18, 0x02, 0x18, 0x01, 0x0A, 0x03, 0x0A, 0x01)
    bytes = _cat(bytes^, _b("a"))
    bytes = _cat(bytes^, _of(0x0A, 0x03, 0x12, 0x01))
    bytes = _cat(bytes^, _b("r"))
    var read = PrepareRequest.decode(Span(bytes))
    assert_equal(read.mode, MODE_READ_ONLY)
    assert_equal(read.source.value().agent, "a")
    assert_equal(read.source.value().run, "r")


def test_a_mode_and_an_index_are_cut_to_32_bits() raises:
    """A mode of 2^32 + 1 reads as 1, a mode of -1 (ten bytes) as -1, and an
    index of 2^32 + 5 as 5, as prost reads an int32 and a uint32; a mode of
    -1 encodes in ten bytes. Catches a mode of a wider number taken for an
    unknown one, or a negative mode written in five bytes."""
    var big = _of(0x18, 0x81, 0x80, 0x80, 0x80, 0x10)
    assert_equal(PrepareRequest.decode(Span(big)).mode, 1)
    var negative = _of(0x18, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01)
    assert_equal(PrepareRequest.decode(Span(negative)).mode, -1)
    _same(PrepareRequest(None, "", -1, "").encode(), negative)
    var index = _of(0x0A, 0x06, 0x18, 0x85, 0x80, 0x80, 0x80, 0x10)
    assert_equal(SourceRequest.decode(Span(index)).source.value().index, UInt32(5))


def _refused(bytes: List[UInt8]) -> String:
    try:
        _ = PrepareRequest.decode(Span(bytes))
    except e:
        return String(e)
    return String("read")


def test_bytes_that_are_not_a_message_are_refused() raises:
    """A ref of wire type varint, a source of wire type varint, a string that
    is not UTF-8, and bytes that end inside a field are each refused, the
    first three with the field they name. Catches a reader that takes the
    wrong wire type as a value, or a ref of bytes no text can hold."""
    assert_equal(_refused(_of(0x10, 0x01)), "the field PrepareRequest.ref has wire type 0, not 2")
    assert_equal(_refused(_of(0x08, 0x01)), "the field source has wire type 0, not 2")
    assert_equal(_refused(_of(0x12, 0x02, 0xC3, 0x28)), "the field PrepareRequest.ref is not UTF-8")
    assert_equal(_refused(_of(0x0A, 0x04, 0x0A, 0x02, 0xFF, 0xFE)), "the field Source.agent is not UTF-8")
    assert_true(_refused(_of(0x12, 0x05, 0x61)) != "read")
    assert_true(_refused(_of(0x18)) != "read")


def test_utf8_of_every_length_is_read_and_its_forbidden_forms_refused() raises:
    """Strings of two-, three- and four-byte characters read back; an overlong
    form, a surrogate, a character past U+10FFFF, a lone continuation byte
    and a character cut short are refused. Catches a check that lets through
    what Rust's String refuses."""
    var good = _of(0x12, 0x09, 0xC3, 0xA9, 0xE2, 0x82, 0xAC, 0xF0, 0x9F, 0x98, 0x80)
    assert_equal(PrepareRequest.decode(Span(good)).tree_ref, "é€😀")
    var e0_ok = _of(0x12, 0x03, 0xE0, 0xA0, 0x80)
    assert_equal(_refused(e0_ok), "read")
    var f4_ok = _of(0x12, 0x04, 0xF4, 0x8F, 0xBF, 0xBF)
    assert_equal(_refused(f4_ok), "read")
    var bad = List[List[UInt8]]()
    bad.append(_of(0x12, 0x02, 0xC0, 0x80))
    bad.append(_of(0x12, 0x03, 0xE0, 0x80, 0x80))
    bad.append(_of(0x12, 0x03, 0xED, 0xA0, 0x80))
    bad.append(_of(0x12, 0x04, 0xF0, 0x80, 0x80, 0x80))
    bad.append(_of(0x12, 0x04, 0xF4, 0x90, 0x80, 0x80))
    bad.append(_of(0x12, 0x01, 0x80))
    bad.append(_of(0x12, 0x01, 0xF5))
    bad.append(_of(0x12, 0x02, 0xE2, 0x82))
    bad.append(_of(0x12, 0x03, 0xE2, 0x82, 0x41))
    for i in range(len(bad)):
        assert_equal(_refused(bad[i]), "the field PrepareRequest.ref is not UTF-8")


def test_the_nested_messages_skip_their_unknown_fields_and_refuse_a_wrong_type() raises:
    """A KeptAttempt and a PrepareStep with an unknown field read their known
    fields; a Source with an unknown field too; a keep_attempts and a
    prepare_steps of wire type varint are refused. Catches nested readers
    that refuse a later contract or take a varint for a message."""
    var sweep = _of(0x1A, 0x09, 0x0A, 0x01)
    sweep = _cat(sweep^, _b("r"))
    sweep = _cat(sweep^, _of(0x10, 0x04, 0x28, 0x01, 0x30, 0x00))
    var read = SweepRequest.decode(Span(sweep))
    assert_equal(read.keep_attempts[0].run, "r")
    assert_equal(read.keep_attempts[0].attempt, UInt64(4))
    var mount = _of(0x1A, 0x07, 0x0A, 0x01)
    mount = _cat(mount^, _b("s"))
    mount = _cat(mount^, _of(0x10, 0x03, 0x28, 0x01))
    assert_equal(MountResponse.decode(Span(mount)).prepare_steps[0].ms, UInt64(3))
    var src = _of(0x0A, 0x04, 0x28, 0x01, 0x20, 0x09)
    assert_equal(SourceRequest.decode(Span(src)).source.value().attempt, UInt64(9))
    var skipped = _of(0x10, 0x01, 0x22, 0x00)
    assert_false(Bool(SourceRequest.decode(Span(skipped)).source))
    assert_equal(len(MountResponse.decode(Span(_of(0x28, 0x01))).prepare_steps), 0)
    assert_equal(sweep_released(Span(_of(0x10, 0x01, 0x08, 0x03))), UInt32(3))
    var wrong_kept = String("read")
    try:
        _ = SweepRequest.decode(Span(_of(0x18, 0x01)))
    except e:
        wrong_kept = String(e)
    assert_equal(wrong_kept, "the field SweepRequest.keep_attempts has wire type 0, not 2")
    var wrong_steps = String("read")
    try:
        _ = MountResponse.decode(Span(_of(0x18, 0x01)))
    except e:
        wrong_steps = String(e)
    assert_equal(wrong_steps, "the field MountResponse.prepare_steps has wire type 0, not 2")


def test_a_source_writes_its_names() raises:
    """A source writes `agent/run/index/a<attempt>`, and two sources that
    differ in one field are not equal. Catches an equality that leaves a
    field out."""
    var one = Source("a", "r", 1, 2)
    assert_equal(String(one), "a/r/1/a2")
    assert_true(one == Source("a", "r", 1, 2))
    assert_true(one != Source("b", "r", 1, 2))
    assert_true(one != Source("a", "s", 1, 2))
    assert_true(one != Source("a", "r", 3, 2))
    assert_true(one != Source("a", "r", 1, 0))


def test_a_sweep_request_with_a_field_of_a_later_contract_reads_its_known_fields() raises:
    """A SweepRequest with a field of a number it does not know (9, a varint)
    after its agent reads the agent and no more. Catches: a reader that
    refuses a request of a later contract."""
    var bytes = _cat(_of(0x0A, 0x01), _b("a"))
    bytes = _cat(bytes^, _of(0x48, 0x01))
    var read = SweepRequest.decode(Span(bytes))
    assert_equal(read.agent, "a")
    assert_equal(len(read.keep), 0)


def main() raises:
    test_the_names_are_the_ones_of_the_provider_proto()
    test_a_prepare_is_the_golden_bytes_both_ways()
    test_a_sweep_is_the_golden_bytes()
    test_a_sources_attempt_is_field_4_and_absent_when_0()
    test_a_sweep_with_kept_attempts_is_the_golden_bytes()
    test_a_mounts_times_are_fields_2_and_3_and_absent_when_not_timed()
    test_a_sweeps_answer_is_its_count_and_nothing_for_none()
    test_a_message_of_no_bytes_is_every_field_at_its_default()
    test_a_field_written_twice_is_the_last_and_a_source_twice_is_merged()
    test_a_mode_and_an_index_are_cut_to_32_bits()
    test_bytes_that_are_not_a_message_are_refused()
    test_utf8_of_every_length_is_read_and_its_forbidden_forms_refused()
    test_the_nested_messages_skip_their_unknown_fields_and_refuse_a_wrong_type()
    test_a_source_writes_its_names()
    test_a_sweep_request_with_a_field_of_a_later_contract_reads_its_known_fields()
