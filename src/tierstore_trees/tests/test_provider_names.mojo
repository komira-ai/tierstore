# =============================================================================
# test_provider_names.mojo: the name of a source of the mount provider and
# its path under the mount: what a request may name, the path it is placed
# at, and the reading of a path back to its source. It ports the tests of the
# Rust release's crates/tierstore/src/server/provider/names_tests.rs, and
# those of service_tests.rs on the bound of a refusal's reason.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from connect import GRPC_STATUS_FAILED_PRECONDITION, GRPC_STATUS_INVALID_ARGUMENT, GRPC_STATUS_UNAVAILABLE
from tierstore_cache import Location
from tierstore_trees.provider_error import MAX_REASON_BYTES, ProviderError, bounded_reason
from tierstore_trees.provider_names import (
    LONGEST_PATH,
    MAX_NAME_BYTES,
    ROOT,
    SourceId,
    agent_dir,
    source_at,
    source_of,
)
from tierstore_trees.provider_wire import Source


def _repeat(text: String, times: Int) -> String:
    var out = String()
    for _ in range(times):
        out += text
    return out^


def _id(agent: String, run: String, index: UInt32, attempt: UInt64 = 0) -> SourceId:
    return SourceId(agent, run, index, attempt)


def _of(source: Optional[Source]) -> String:
    """The path of the source a request names, or its refusal."""
    try:
        return SourceId.of(source).path()
    except e:
        return String(e.code, " ", e.reason)


def _none(path: String, agent: String = "agent-1") raises:
    assert_false(Bool(source_of(path, agent)), path)


def test_a_source_is_placed_at_the_hex_of_its_names() raises:
    """agent-1, js.7, 3 is at mount-provider/6167656e742d31/6a732e37/3, under
    the agent's directory, and the path of the longest names (a run of `/`,
    `.` and NUL included) is a location the tree store takes. Catches a name
    put in the path as it is, which a `/` or a `..` in it would break."""
    assert_equal(ROOT, "mount-provider")
    assert_equal(MAX_NAME_BYTES, 120)
    var source = _id("agent-1", "js.7", 3)
    assert_equal(source.path(), "mount-provider/6167656e742d31/6a732e37/3")
    assert_equal(String(source), source.path())
    assert_equal(Location.fs(source.path()).path(), source.path())
    assert_equal(agent_dir("agent-1"), "mount-provider/6167656e742d31/")
    var longest = _id(_repeat("a", 120), _repeat(String("/.", chr(0)), 40), UInt32.MAX)
    assert_equal(Location.fs(longest.path()).path(), longest.path())


def test_a_source_is_refused_without_names_or_with_long_ones() raises:
    """A request's source is taken as it is; none is `no source`, an empty or
    a 121-byte agent `the agent is 1 to 120 bytes` (before the run), and so
    for the run, all INVALID_ARGUMENT; 120 bytes is taken. Catches a bound
    off by one, or a name checked after the other."""
    assert_equal(_of(Source("a", "js.1", 9, 0)), _id("a", "js.1", 9).path())
    var longest = _repeat("x", MAX_NAME_BYTES)
    assert_equal(_of(Source(longest, longest, 9, 0)), _id(longest, longest, 9).path())
    var too_long = _repeat("x", MAX_NAME_BYTES + 1)
    assert_equal(_of(None), "3 no source")
    assert_equal(_of(Source("", "js.1", 9, 0)), "3 the agent is 1 to 120 bytes")
    assert_equal(_of(Source(too_long, "js.1", 9, 0)), "3 the agent is 1 to 120 bytes")
    assert_equal(_of(Source("a", "", 9, 0)), "3 the run is 1 to 120 bytes")
    assert_equal(_of(Source("a", too_long, 9, 0)), "3 the run is 1 to 120 bytes")
    assert_equal(_of(Source("", "", 9, 0)), "3 the agent is 1 to 120 bytes")


def test_only_a_sources_own_path_is_read_back_to_it() raises:
    """A source's path reads back to it; another agent's path, a run with no
    index, a run not hex, of odd length, in uppercase or not UTF-8, an index
    not a number or written with a leading zero, a path below a source, and
    a path outside the root read back to nothing. Catches a reading that
    takes a path no source has for one, which a sweep would then release."""
    var source = _id("agent-1", "js.7", 3)
    var back = source_of(source.path(), "agent-1")
    assert_true(back.value() == source)
    var dir = agent_dir("agent-1")
    _none(source.path().replace("6167656e742d31", "6167656e742d32"))
    _none(String(dir, "6a732e37"))
    _none(String(dir, "zz/3"))
    _none(String(dir, "6a732/3"))
    _none(String(dir, "6A732E37/3"))
    _none(String(dir, "ff/3"))
    _none(String(dir, "6a732e37/x"))
    _none(String(dir, "6a732e37/03"))
    _none(String(dir, "6a732e37/3/4"))
    _none(String(dir, "6a732e37/4294967296"))
    _none(String(dir, "6a732e37/"))
    _none("trees/abc")


def test_an_attempt_has_a_directory_of_its_own_under_the_run() raises:
    """Attempt 12 of agent-1/js.7/3 is at .../6a732e37/a12/3, its run's
    directory .../a12, and the same source with no attempt at the path of
    before; the longest names with the largest numbers are a location the
    store takes; a request's attempt is taken as it is. Catches two attempts
    of one run placed at one path, where a late release of the first would
    take the second's tree."""
    var source = _id("agent-1", "js.7", 3, 12)
    assert_equal(source.path(), "mount-provider/6167656e742d31/6a732e37/a12/3")
    assert_equal(source.run_dir(), "mount-provider/6167656e742d31/6a732e37/a12")
    assert_true(source.unnumbered() == _id("agent-1", "js.7", 3))
    assert_equal(source.unnumbered().path(), "mount-provider/6167656e742d31/6a732e37/3")
    assert_equal(source.unnumbered().run_dir(), "mount-provider/6167656e742d31/6a732e37")
    var longest = _id(_repeat("a", 120), _repeat(String("/.", chr(0)), 40), UInt32.MAX, UInt64.MAX)
    assert_equal(Location.fs(longest.path()).path(), longest.path())
    assert_equal(_of(Source("agent-1", "js.7", 3, 12)), source.path())


def test_only_an_attempts_own_path_is_read_back_to_it() raises:
    """An attempt's path reads back to it, the largest attempt too; an
    attempt `a0`, `a012`, `a`, `ax`, `b12`, `12`, `a+12`, one past 2^64, an
    attempt with no index or an empty one, and a path below one read back to
    nothing. Catches an attempt read from a name its source never has."""
    var source = _id("agent-1", "js.7", 3, 12)
    assert_true(source_of(source.path(), "agent-1").value() == source)
    var largest = _id("agent-1", "js.7", 0, UInt64.MAX)
    assert_true(source_of(largest.path(), "agent-1").value() == largest)
    var run = String(agent_dir("agent-1"), "6a732e37")
    _none(String(run, "/a0/3"))
    _none(String(run, "/a012/3"))
    _none(String(run, "/a/3"))
    _none(String(run, "/ax/3"))
    _none(String(run, "/b12/3"))
    _none(String(run, "/12/3"))
    _none(String(run, "/a+12/3"))
    _none(String(run, "/a18446744073709551616/3"))
    _none(String(run, "/a12"))
    _none(String(run, "/a12/"))
    _none(String(run, "/a12/3/4"))


def test_a_path_alone_reads_back_its_source_and_any_other_path_nothing() raises:
    """`source_at` reads a source back from its path whatever its agent, with
    and without an attempt; a path not under the root, the root alone, a root
    with more letters, an agent or a run not hex or not text, no index, an
    index not a number, an attempt not so named, an attempt 0 and an index
    with a leading zero read nothing. Catches a restart that takes a path no
    source has for a source."""
    var first = _id("agent-1", "js.7", 3)
    assert_true(source_at(first.path()).value() == first)
    var attempt = _id("other", "js.8", 0, 4)
    assert_equal(attempt.path(), "mount-provider/6f74686572/6a732e38/a4/0")
    assert_true(source_at(attempt.path()).value() == attempt)
    var nothing = List[String]()
    nothing.append("job-a/0")
    nothing.append("mount-provider")
    nothing.append("mount-provider/61")
    nothing.append("mount-providerx/61/62/0")
    nothing.append("mount-provider/zz/62/0")
    nothing.append("mount-provider/ff/62/0")
    nothing.append("mount-provider/61/zz/0")
    nothing.append("mount-provider/61/62")
    nothing.append("mount-provider/61/62/x")
    nothing.append("mount-provider/61/62/b1/0")
    nothing.append("mount-provider/61/62/a0/0")
    nothing.append("mount-provider/61/62/00")
    for i in range(len(nothing)):
        assert_false(Bool(source_at(nothing[i])), nothing[i])


def test_the_longest_path_is_that_of_the_longest_names_and_the_largest_numbers() raises:
    """The path of the longest agent and run with the largest index and
    attempt is LONGEST_PATH, 529 bytes, and reads back to its source; any
    shorter name or smaller number gives a shorter path. Catches a bound that
    leaves a part of the path out."""
    var long = _repeat("a", MAX_NAME_BYTES)
    var shorter_name = _repeat("a", MAX_NAME_BYTES - 1)
    var longest = _id(long, long, UInt32.MAX, UInt64.MAX)
    assert_equal(longest.path().byte_length(), LONGEST_PATH)
    assert_equal(LONGEST_PATH, 529)
    assert_true(source_at(longest.path()).value() == longest)
    var shorter = List[SourceId]()
    shorter.append(_id(shorter_name, long, UInt32.MAX, UInt64.MAX))
    shorter.append(_id(long, shorter_name, UInt32.MAX, UInt64.MAX))
    shorter.append(_id(long, long, UInt32.MAX // 10, UInt64.MAX))
    shorter.append(_id(long, long, UInt32.MAX, UInt64.MAX // 10))
    shorter.append(_id(long, long, UInt32.MAX, 0))
    for i in range(len(shorter)):
        assert_true(shorter[i].path().byte_length() < LONGEST_PATH)


def test_two_sources_are_one_only_if_every_name_and_number_is() raises:
    """Sources that differ in the agent, the run, the index or the attempt
    are not equal. Catches a table that takes one source for another."""
    var one = _id("a", "r", 1, 2)
    assert_true(one == _id("a", "r", 1, 2))
    assert_false(one != _id("a", "r", 1, 2))
    assert_true(one != _id("b", "r", 1, 2))
    assert_true(one != _id("a", "s", 1, 2))
    assert_true(one != _id("a", "r", 0, 2))
    assert_true(one != _id("a", "r", 1, 3))


def test_a_refusal_is_its_code_and_a_bounded_reason() raises:
    """Invalid is INVALID_ARGUMENT, refused FAILED_PRECONDITION, unavailable
    UNAVAILABLE, each writing its reason; a reason of 256 bytes is kept, `a`
    and 200 two-byte characters are cut to their first 255 bytes (the 256th
    is inside a character), and 300 one-byte characters to 256. Catches a
    reason past the contract's bound, or one cut inside a character."""
    assert_equal(ProviderError.invalid("x").code, GRPC_STATUS_INVALID_ARGUMENT)
    assert_equal(ProviderError.refused("x").code, GRPC_STATUS_FAILED_PRECONDITION)
    assert_equal(ProviderError.unavailable("x").code, GRPC_STATUS_UNAVAILABLE)
    assert_equal(String(ProviderError.refused("the reason")), "the reason")
    assert_equal(MAX_REASON_BYTES, 256)
    var exact = _repeat("r", 256)
    assert_equal(bounded_reason(exact), exact)
    var wide = String("a", _repeat("é", 200))
    var cut = bounded_reason(wide)
    assert_equal(cut.byte_length(), 255)
    assert_equal(cut, String("a", _repeat("é", 127)))
    assert_equal(bounded_reason(_repeat("r", 300)).byte_length(), 256)


def main() raises:
    test_a_source_is_placed_at_the_hex_of_its_names()
    test_a_source_is_refused_without_names_or_with_long_ones()
    test_only_a_sources_own_path_is_read_back_to_it()
    test_an_attempt_has_a_directory_of_its_own_under_the_run()
    test_only_an_attempts_own_path_is_read_back_to_it()
    test_a_path_alone_reads_back_its_source_and_any_other_path_nothing()
    test_the_longest_path_is_that_of_the_longest_names_and_the_largest_numbers()
    test_two_sources_are_one_only_if_every_name_and_number_is()
    test_a_refusal_is_its_code_and_a_bounded_reason()
