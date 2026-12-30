# =============================================================================
# test_provider_attempts.mojo: the attempts of a run: each attempt of a
# source is its own source at its own path, a late release of an earlier
# attempt leaves the later one, a source placed without an attempt is found
# by the attempt that asks after a restart, and a sweep that keeps a run from
# an attempt on releases the earlier attempts alone. It ports the tests of
# the Rust release's crates/tierstore/src/server/provider/attempts_tests.rs.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_trees.provider_error import NOT_PREPARED_HERE
from tierstore_trees.provider_testing import AGENT, Rig, path_of, place_of, source
from tierstore_trees.provider_wire import KeptAttempt
from tstr_codec import TreeDigest


def _readable(mut rig: Rig, place: String) -> Bool:
    """Whether `bin/tool` is found under the placement at `place`."""
    var found = rig.provider.trees().locate_fs(String(place, "/bin/tool"), rig.provider.ticks().now)
    return Bool(found) and found.value().path == "bin/tool"


def _gone(mut rig: Rig, place: String) -> Bool:
    return not rig.provider.trees().locate_fs(place, rig.provider.ticks().now)


def _place(run: String, attempt: UInt64) -> String:
    return place_of(run, 0, attempt)


def test_a_late_release_of_an_earlier_attempt_leaves_the_later_attempts_tree() raises:
    """Attempts 1 and 2 of js.1/0 mounted at .../a1/0 and .../a2/0; a late
    Release of attempt 1 takes its placement and leaves attempt 2's, readable
    and mounted at its path; the same Release again changes nothing. Catches
    a release of a run's attempt that takes another attempt's tree."""
    var rig = Rig("attempt-late")
    assert_equal(rig.mounted("js.1", 0, 1), path_of("js.1", 0, 1))
    assert_equal(rig.mounted("js.1", 0, 2), path_of("js.1", 0, 2))
    assert_equal(path_of("js.1", 0, 2), "/run/tierstore/fs/mount-provider/6167656e742d31/6a732e31/a2/0")
    assert_equal(rig.release_said(source("js.1", 0, 1)), "ok")
    assert_true(_gone(rig, _place("js.1", 1)))
    assert_true(_readable(rig, _place("js.1", 2)))
    assert_equal(rig.provider.mount(source("js.1", 0, 2)), path_of("js.1", 0, 2))
    assert_equal(rig.release_said(source("js.1", 0, 1)), "ok")
    assert_true(_readable(rig, _place("js.1", 2)))
    assert_equal(len(rig.paths()), 1)


def test_a_release_of_another_attempt_does_not_stop_a_preparation() raises:
    """Attempt 2 prepared and not yet placed: Releases of attempts 1 and 3
    succeed and remove nothing, and attempt 2's Mount then answers its path.
    Catches a release that ends the preparation of another attempt."""
    var rig = Rig("attempt-other")
    rig.provider.prepare(source("js.1", 0, 2), rig.key, 1)
    assert_equal(rig.release_said(source("js.1", 0, 1)), "ok")
    assert_equal(rig.release_said(source("js.1", 0, 3)), "ok")
    assert_equal(len(rig.paths()), 0)
    assert_equal(rig.provider.waiting(), 1)
    assert_equal(rig.provider.mount(source("js.1", 0, 2)), path_of("js.1", 0, 2))
    assert_true(_readable(rig, _place("js.1", 2)))


def test_a_release_of_the_same_attempt_removes_its_tree() raises:
    """A Release of the attempt placed takes its tree; a Mount of it after is
    `not prepared here`; a Release again succeeds. Catches an attempt whose
    release leaves its tree."""
    var rig = Rig("attempt-same")
    _ = rig.mounted("js.1", 0, 2)
    assert_equal(rig.release_said(source("js.1", 0, 2)), "ok")
    assert_equal(len(rig.paths()), 0)
    assert_equal(rig.mount_said(source("js.1", 0, 2)), String("14 ", NOT_PREPARED_HERE))
    assert_equal(rig.release_said(source("js.1", 0, 2)), "ok")


def test_a_release_of_an_attempt_the_store_cannot_make_is_unavailable() raises:
    """With the tree store read again without its lock, a Release of attempt
    2 (its own placement) and one of attempt 7 of js.2, whose placement has
    no attempt, are both UNAVAILABLE with the lock's words. Catches a release
    answered as done when its tree, or its source's tree before attempts, is
    left."""
    var rig = Rig("attempt-read-only")
    _ = rig.mounted("js.1", 0, 2)
    _ = rig.mounted("js.2", 0)
    rig.restarted(owned=False)
    var why = "14 the placement was not released: this node does not hold the lock of its cache directory"
    assert_equal(rig.release_said(source("js.1", 0, 2)), why)
    assert_equal(rig.release_said(source("js.2", 0, 7)), why)


def test_a_source_that_names_no_attempt_is_released_as_before() raises:
    """A source with no attempt is at the path of before; a Release with no
    attempt takes it and leaves attempt 4 of the same source; a Mount of it
    after is `not prepared here`. Catches a release with no attempt that
    takes every attempt of its source."""
    var rig = Rig("attempt-none")
    assert_equal(rig.mounted("js.1", 0), path_of("js.1", 0))
    assert_true(_readable(rig, place_of("js.1", 0)))
    _ = rig.mounted("js.1", 0, 4)
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_true(_gone(rig, place_of("js.1", 0)))
    assert_true(_readable(rig, _place("js.1", 4)))
    assert_equal(rig.mount_said(source("js.1", 0)), String("14 ", NOT_PREPARED_HERE))


def test_an_attempt_finds_the_same_source_placed_without_one() raises:
    """After a restart, a Mount of attempt 3 of js.1/0 finds the source's
    placement with no attempt and answers that path; js.9's attempt 3 is
    `not prepared here`; a Release of attempt 3 takes the placement with no
    attempt; an attempt prepared here is placed at its own path, and the
    placement of before is left. Catches an agent of attempts that cannot
    reach the trees a provider before attempts placed."""
    var rig = Rig("attempt-inherited")
    _ = rig.mounted("js.1", 0)
    _ = rig.mounted("js.2", 0)
    rig.restarted()
    assert_equal(rig.provider.mount(source("js.1", 0, 3)), path_of("js.1", 0))
    assert_equal(rig.mount_said(source("js.9", 0, 3)), String("14 ", NOT_PREPARED_HERE))
    assert_equal(rig.release_said(source("js.1", 0, 3)), "ok")
    assert_true(_gone(rig, place_of("js.1", 0)))
    assert_equal(rig.prepare_said(source("js.2", 0, 1), rig.key.copy()), "ok")
    assert_equal(rig.provider.mount(source("js.2", 0, 1)), path_of("js.2", 0, 1))
    assert_true(_readable(rig, place_of("js.2", 0)))
    assert_true(_readable(rig, _place("js.2", 1)))


def test_each_attempt_is_prepared_with_its_own_ref() raises:
    """Attempt 1 prepared with the rig's ref: attempt 2 with another ref is a
    success, attempt 1 with another ref is refused naming the first. Catches
    attempts of one source taken for one source."""
    var rig = Rig("attempt-refs")
    var other = String("cas/l/", TreeDigest().hex())
    assert_equal(rig.prepare_said(source("js.1", 0, 1), rig.key.copy()), "ok")
    assert_equal(rig.prepare_said(source("js.1", 0, 2), other), "ok")
    assert_equal(
        rig.prepare_said(source("js.1", 0, 1), other), String("9 the source was prepared with another ref, ", rig.key)
    )


def _from(run: String, attempt: UInt64) -> KeptAttempt:
    return KeptAttempt(run, attempt)


def test_a_sweep_keeps_a_run_from_the_attempt_it_names() raises:
    """Attempts js.1 1, 2, 3 and none, js.2 1, js.3 1, js.4 1 and 3, js.5 2: a
    sweep keeping js.1, js.2 and js.5, and js.1 from 2, js.2 from 0, js.4
    from 5 and from 2 releases 3 (js.1/1, js.3/1, js.4/1) and leaves 6; after
    a restart, a sweep keeping js.1 and js.5, js.1 from 3, releases 3 more
    and leaves js.1/3, js.1 with no attempt and js.5/2. Catches a kept run
    whose earlier attempts are kept, a floor taken from the latest attempt
    named and not the earliest, a run kept whole whose floor is forgotten, or
    a source with no attempt released for a floor."""
    var rig = Rig("attempt-sweep")
    _ = rig.mounted("js.1", 0, 1)
    _ = rig.mounted("js.1", 0, 2)
    _ = rig.mounted("js.1", 0, 3)
    _ = rig.mounted("js.1", 0, 0)
    _ = rig.mounted("js.2", 0, 1)
    _ = rig.mounted("js.3", 0, 1)
    _ = rig.mounted("js.4", 0, 1)
    _ = rig.mounted("js.4", 0, 3)
    _ = rig.mounted("js.5", 0, 2)
    var keep = List[String]()
    keep.append("js.1")
    keep.append("js.2")
    keep.append("js.5")
    var kept_from = List[KeptAttempt]()
    kept_from.append(_from("js.1", 2))
    kept_from.append(_from("js.2", 0))
    kept_from.append(_from("js.4", 5))
    kept_from.append(_from("js.4", 2))
    assert_equal(rig.provider.sweep(AGENT, keep, kept_from), UInt32(3))
    assert_true(_gone(rig, _place("js.1", 1)))
    assert_true(_gone(rig, _place("js.3", 1)))
    assert_true(_gone(rig, _place("js.4", 1)))
    assert_true(_readable(rig, _place("js.1", 2)))
    assert_true(_readable(rig, _place("js.1", 3)))
    assert_true(_readable(rig, _place("js.1", 0)))
    assert_true(_readable(rig, _place("js.2", 1)))
    assert_true(_readable(rig, _place("js.4", 3)))
    assert_equal(len(rig.paths()), 6)
    rig.restarted()
    var keep_again = List[String]()
    keep_again.append("js.1")
    keep_again.append("js.5")
    var from_three = List[KeptAttempt]()
    from_three.append(_from("js.1", 3))
    assert_equal(rig.provider.sweep(AGENT, keep_again, from_three), UInt32(3))
    var left = rig.paths()
    var expected = List[String]()
    expected.append(_place("js.1", 0))
    expected.append(_place("js.1", 3))
    expected.append(_place("js.5", 2))
    assert_equal(len(left), 3)
    for i in range(3):
        assert_equal(left[i], expected[i])


def main() raises:
    test_a_late_release_of_an_earlier_attempt_leaves_the_later_attempts_tree()
    test_a_release_of_another_attempt_does_not_stop_a_preparation()
    test_a_release_of_the_same_attempt_removes_its_tree()
    test_a_release_of_an_attempt_the_store_cannot_make_is_unavailable()
    test_a_source_that_names_no_attempt_is_released_as_before()
    test_an_attempt_finds_the_same_source_placed_without_one()
    test_each_attempt_is_prepared_with_its_own_ref()
    test_a_sweep_keeps_a_run_from_the_attempt_it_names()
