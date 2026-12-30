# =============================================================================
# test_prepare_mount.mojo: `prepare` of the update of a node that holds a
# mount (its file has an `[[interface]] type = "fs"`): a hand-over when both
# releases list `handoff-service-v1`, a refusal with `mode_unsupported`
# otherwise, which `mode = "restart"` in the params overrides (the Rust
# release's crates/tierstore/src/server/update_hook/systemd_tests/
# service_tests.rs, its cases of `prepare`).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.ports import (
    CACHE_HANDOFF_CAPABILITY,
    HANDOFF_CAPABILITY,
    HANDOFF_SERVICE_CAPABILITY,
    HANDOFF_STATE_DIR_CAPABILITY,
    Instance,
)
from tierstore_hook.record import Mode, Record
from tierstore_hook.report import Reason
from tierstore_hook.testing import (
    CONFIG,
    DIR_HOT,
    NEW,
    OLD,
    WITH_SOCKET,
    FakeSystemd,
    assert_failed,
    assert_ok,
    detail,
    params,
    params_with,
)

comptime _SOCKET = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n\n"


def _fs_config() -> String:
    """A configuration that names the hand-over socket and has an `fs`
    interface."""
    return String(_SOCKET, "[[interface]]\ntype = \"fs\"\n")


def _with_service() -> List[String]:
    """The words of a release that can hand a mount over."""
    var words = List[String]()
    words.append(HANDOFF_CAPABILITY)
    words.append(CACHE_HANDOFF_CAPABILITY)
    words.append(HANDOFF_STATE_DIR_CAPABILITY)
    words.append(HANDOFF_SERVICE_CAPABILITY)
    return words^


def _without_service() -> List[String]:
    """The words of a release before the one service."""
    var words = List[String]()
    words.append(HANDOFF_CAPABILITY)
    words.append(CACHE_HANDOFF_CAPABILITY)
    words.append(HANDOFF_STATE_DIR_CAPABILITY)
    return words^


def _node(staged: List[String], previous: List[String]) raises -> FakeSystemd:
    """A host with a mount on its node file, where `staged` and `previous`
    list the given words."""
    var fake = FakeSystemd.installed()
    fake.set_config(_fs_config())
    fake.set_capabilities(NEW, staged)
    fake.set_capabilities(OLD, previous)
    return fake^


def _idle_on_a() -> Record:
    return Record.idle(Optional[Instance](Instance.A))


def _mode_is(record: Record, mode: Mode) -> Bool:
    return Bool(record.mode) and record.mode.value() == mode


def _saved(lines: List[String]) -> Bool:
    for line in lines:
        if line == "state.save":
            return True
    return False


def _refused_for(
    staged: List[String],
    previous: List[String],
    names_staged: Bool,
    names_previous: Bool,
) raises:
    var fake = _node(staged, previous)
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    var text = detail(done)
    var lacks = String(" lacks ", HANDOFF_SERVICE_CAPABILITY)
    assert_equal(("release " + NEW + lacks) in text, names_staged, text)
    assert_equal(("release " + OLD + lacks) in text, names_previous, text)
    assert_true("would drop the mount under running jobs" in text, text)
    assert_true("mode = \"restart\"" in text, text)
    assert_true(fake.record() == _idle_on_a(), text)
    assert_equal(len(fake.actions()), 0)
    assert_false(_saved(fake.log()), text)


def test_an_update_without_handoff_service_v1_in_both_is_refused_for_a_node_with_a_mount() raises:
    """`prepare` of an update of a node with a mount is refused with
    `mode_unsupported` when the staged release, the previous release or both
    lack `handoff-service-v1`: the record is as it was, no unit is started or
    stopped, and the detail names the release that lacks the word and says
    the mount would be dropped.
    Catches: an update that restarts a node under running jobs and drops its
    mount."""
    _refused_for(_without_service(), _with_service(), True, False)
    _refused_for(_with_service(), _without_service(), False, True)
    _refused_for(_without_service(), _without_service(), True, True)


def test_a_release_that_lists_no_hand_over_word_at_all_is_refused_for_a_node_with_a_mount() raises:
    """A node with a mount whose staged release lists no word at all, or
    whose previous release lists none, is refused with `mode_unsupported`,
    nothing is recorded, nothing is started or stopped, and the detail names
    the release that lacks the words and `handoff-service-v1` among them.
    Catches: a release with no capabilities taken for one that can hand a
    mount over, or a restart chosen for it."""
    var none = List[String]()
    var staged = _node(none, _with_service())
    var done = staged.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_true(("the staged release " + NEW + " lacks ") in detail(done))
    assert_true(HANDOFF_SERVICE_CAPABILITY in detail(done), detail(done))
    assert_false((OLD + " lacks") in detail(done), detail(done))
    assert_true(staged.record() == _idle_on_a())
    assert_equal(len(staged.actions()), 0)
    assert_false(_saved(staged.log()))

    var previous = _node(_with_service(), none)
    var again = previous.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(again, Reason.MODE_UNSUPPORTED)
    assert_true(("the previous release " + OLD + " lacks ") in detail(again))
    assert_true(HANDOFF_SERVICE_CAPABILITY in detail(again), detail(again))
    assert_false((NEW + " lacks") in detail(again), detail(again))
    assert_true(previous.record() == _idle_on_a())
    assert_equal(len(previous.actions()), 0)
    assert_false(_saved(previous.log()))


def test_mode_restart_lets_a_node_with_a_mount_go_on_as_a_restart() raises:
    """With `mode = "restart"` in the params the same updates (a release
    without `handoff-service-v1`, and a release with no word at all) are
    accepted: a restart is recorded, and `prepare` itself starts and stops
    nothing.
    Catches: an override that does not reach the operator who has drained the
    node."""
    var optional = "config_file = \"" + CONFIG + "\"\nmode = \"restart\"\n"
    var p = params_with(NEW, OLD, optional)

    var lacking = _node(_without_service(), _without_service())
    var done = lacking.run(Step.PREPARE, p)
    assert_ok(done)
    assert_true(_mode_is(lacking.record(), Mode.RESTART))
    assert_true(lacking.record().updating)
    assert_equal(len(lacking.actions()), 0)

    var none = _node(List[String](), List[String]())
    assert_ok(none.run(Step.PREPARE, p))
    assert_true(_mode_is(none.record(), Mode.RESTART))
    assert_equal(len(none.actions()), 0)


def test_both_releases_with_handoff_service_v1_hand_the_mount_over() raises:
    """When both releases list `handoff-service-v1` the update of a node with
    a mount is a hand-over: the mode is recorded and nothing is started or
    stopped by `prepare`.
    Catches: a mount that is refused although both releases can hand it
    over."""
    var fake = _node(_with_service(), _with_service())
    assert_ok(fake.run(Step.PREPARE, params(NEW, OLD)))
    assert_true(_mode_is(fake.record(), Mode.HANDOVER))
    assert_equal(len(fake.actions()), 0)


def test_a_node_without_an_fs_interface_is_decided_as_before() raises:
    """A node whose file has no `fs` interface is decided as before: a
    release that lacks `handoff-service-v1` does not stop a hand-over, and
    one that lacks `handoff-socket-v1` makes a restart that is recorded, not
    refused (an `s3` interface is no mount).
    Catches: a refusal that reaches nodes with no mount."""
    var plain = FakeSystemd.installed()
    plain.set_config(WITH_SOCKET)
    plain.set_capabilities(NEW, _without_service())
    plain.set_capabilities(OLD, _without_service())
    assert_ok(plain.run(Step.PREPARE, params(NEW, OLD)))
    assert_true(_mode_is(plain.record(), Mode.HANDOVER))

    var s3 = FakeSystemd.installed()
    s3.set_config(String(_SOCKET, "[[interface]]\ntype = \"s3\"\n"))
    s3.set_capabilities(OLD, List[String]())
    assert_ok(s3.run(Step.PREPARE, params(NEW, OLD)))
    assert_true(_mode_is(s3.record(), Mode.RESTART))


def test_a_first_install_of_a_node_with_a_mount_is_not_refused() raises:
    """A first install of a node with an `fs` interface proceeds with
    releases that lack `handoff-service-v1`, and records no mode.
    Catches: a refusal of an install that has nothing to hand over."""
    var fake = FakeSystemd.empty()
    fake.set_config(_fs_config())
    fake.set_capabilities(NEW, _without_service())
    assert_ok(fake.run(Step.PREPARE, params(NEW, None)))
    assert_false(Bool(fake.record().mode))


def test_a_dir_hot_tier_with_an_fs_interface_is_refused() raises:
    """A directory hot tier on a node with an `fs` interface is refused too,
    naming the hot tier, and nothing is recorded.
    Catches: a restart of a node with a mount that two instances cannot
    share."""
    var fake = FakeSystemd.installed()
    fake.set_config(String(DIR_HOT, "\n[[interface]]\ntype = \"fs\"\n"))
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_true("hot tier is a directory" in detail(done), String(done))
    assert_true(fake.record() == _idle_on_a())
    assert_equal(len(fake.actions()), 0)


def main() raises:
    test_an_update_without_handoff_service_v1_in_both_is_refused_for_a_node_with_a_mount()
    test_a_release_that_lists_no_hand_over_word_at_all_is_refused_for_a_node_with_a_mount()
    test_mode_restart_lets_a_node_with_a_mount_go_on_as_a_restart()
    test_both_releases_with_handoff_service_v1_hand_the_mount_over()
    test_a_node_without_an_fs_interface_is_decided_as_before()
    test_a_first_install_of_a_node_with_a_mount_is_not_refused()
    test_a_dir_hot_tier_with_an_fs_interface_is_refused()
