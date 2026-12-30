# =============================================================================
# test_lane_testing.mojo: the helpers the other tests share (lane_testing.mojo)
# on the paths those tests do not take: a call that succeeds where they expect
# a failure, and lists that differ.
#
# Catches: an error helper that reports an error for a call that succeeded or
# none for one that failed; a comparison of keys or lane files that calls two
# different lists the same.
# =============================================================================

from std.os import getenv
from std.testing import assert_equal, assert_true

from tierstore_cache.group_commit import CommitRound
from tierstore_cache.lane_fake_fs import MemLaneFs
from tierstore_cache.lane_testing import (
    begin_error,
    begin_writer,
    lane_bytes_of,
    commit_error,
    config,
    open_error,
    prepare_error,
    put_header,
    same_keys,
    same_names,
    lane_scratch,
    sync_written_error,
    wait_error,
    write_error,
)
from tierstore_cache.lane_files import LaneName
from tierstore_cache.outbox_format import BehindLevel
from tierstore_cache.outbox_lanes import open_lanes


def _list(*items: String) -> List[String]:
    var out = List[String]()
    for item in items:
        out.append(item)
    return out^


def test_the_error_helpers_answer_none_for_a_call_that_succeeds() raises:
    """Asserts that each helper that reports the error of a call reports none
    when the call succeeds. Catches a helper that invents an error."""
    var fs = MemLaneFs()
    assert_true(not open_error(fs.share(), config(1, UInt64(1) << 30)), "open")
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    assert_true(not prepare_error(lanes), "prepare")
    assert_true(not sync_written_error(lanes), "sync_written")
    assert_true(not wait_error(lanes, CommitRound(0)), "wait_round")
    assert_true(not begin_error(lanes, put_header("k", BehindLevel.PAGE)), "begin")
    var writer = begin_writer(lanes, put_header("k", BehindLevel.PAGE))
    assert_true(not write_error(writer, lane_bytes_of("body")), "write")
    assert_true(not commit_error(writer^), "commit")


def test_lists_that_differ_are_not_the_same() raises:
    """Asserts that lists of keys and of lane files are the same only when they
    hold the same entries in the same order and of the same number. Catches a
    comparison that stops at the shorter list or at the first match."""
    var got = _list("a", "b")
    assert_true(same_keys(got, _list("a", "b")), "the same")
    assert_true(not same_keys(got, _list("a")), "a shorter list")
    assert_true(not same_keys(got, _list("a", "c")), "another key")
    var names = List[LaneName]()
    names.append(LaneName(1))
    names.append(LaneName(2))
    assert_true(same_names(names, 1, 2), "the same")
    assert_true(not same_names(names, 1), "a shorter list")
    assert_true(not same_names(names, 1, 3), "another file")


def test_a_scratch_directory_is_made_and_made_again() raises:
    """Asserts that a scratch directory is made, and that asking for it again
    is not an error. Catches a helper that fails on a directory that is
    already there."""
    var base = getenv("TEST_TMPDIR", "")
    var first = lane_scratch(base, "tsoutbox-scratch")
    var second = lane_scratch(base, "tsoutbox-scratch")
    assert_equal(first, second)
    assert_equal(first, String(base, "/tsoutbox-scratch"))


def test_a_scratch_directory_is_refused_without_a_base() raises:
    """Asserts that asking for a scratch directory under an empty base fails
    with exactly the message that says the runner did not set one. Catches a
    helper that makes a directory under the current directory when the base
    is unset."""
    var message = String()
    try:
        _ = lane_scratch("", "tsoutbox-none")
    except e:
        message = String(e)
    assert_equal(message, "the scratch directory is unset; run under the test runner")


def main() raises:
    test_the_error_helpers_answer_none_for_a_call_that_succeeds()
    test_lists_that_differ_are_not_the_same()
    test_a_scratch_directory_is_made_and_made_again()
    test_a_scratch_directory_is_refused_without_a_base()
    print("test_lane_testing: PASS")
