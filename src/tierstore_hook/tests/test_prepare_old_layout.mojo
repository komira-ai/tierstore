# =============================================================================
# test_prepare_old_layout.mojo: a node that still runs the two-process layout
# (a `tierstore-fs@` unit running, a `run-fs-` marker, or a record that names
# `fs_live`) is refused by `prepare` before anything is saved or asked of a
# release, and a record of an update in flight that names `fs_next` or says
# `fs_switch` is refused, not rolled back (the Rust release's
# crates/tierstore/src/server/update_hook/systemd_tests/old_layout_tests.rs).
#
# The Rust test that finishes the update with the hook's own `cutover`,
# `verify` and `cleanup` is cut short here: the fake's model of `cutover` and
# `verify` stands in, and there is no `cleanup` in this release.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.ports import Instance, UnitState
from tierstore_hook.record import Marker, Mode, Record
from tierstore_hook.report import Reason
from tierstore_hook.testing import (
    NEW,
    NEWER,
    OLD,
    FakeSystemd,
    assert_failed,
    assert_ok,
    detail,
    params,
)

comptime SWITCH_FIRST = "switch this node to the fs interface with release M first"
"""The closing words of every refusal."""


def _refusal(found: String) -> String:
    """The detail of the refusal of a node for which `found` was seen."""
    return String(
        "this node still runs the two-process layout (",
        found,
        "): ",
        SWITCH_FIRST,
    )


def _only(step: Step) -> List[Step]:
    var steps = List[Step]()
    steps.append(step)
    return steps^


def _nothing_done(mut fake: FakeSystemd, before: Record) raises:
    """Nothing was done: no store or fs call that changes a unit or a marker,
    and the record is `before`."""
    assert_true(fake.record() == before)
    assert_equal(len(fake.actions()), 0)
    assert_equal(len(fake.fs_actions()), 0)


def _since(lines: List[String], start: Int) -> List[String]:
    var out = List[String]()
    for i in range(start, len(lines)):
        out.append(lines[i])
    return out^


def _changed_a_unit_or_a_binary(lines: List[String]) -> Bool:
    for line in lines:
        if line.startswith("units.") or line.startswith("host.install"):
            return True
    return False


def test_prepare_refuses_a_node_that_still_runs_tierstore_fs() raises:
    """`prepare` of a node with `tierstore-fs@a` active, its marker
    `run-fs-a` and a record naming `fs_live` a is refused with
    `mode_unsupported` and a detail that names all three, by exact equality,
    and nothing was recorded, started or stopped.
    Catches: an update of a node whose fs process this release cannot hand
    over, which would leave it on its old release with the new store beside
    it."""
    var fake = FakeSystemd.fs_installed()
    var before = fake.record()
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_equal(
        detail(done),
        _refusal(
            "tierstore-fs@a.service is active; the marker run-fs-a is"
            " present; the record names fs_live a"
        ),
    )
    assert_true(done.report.reversible)
    _nothing_done(fake, before)


def _in_a_running_state(state: UnitState, word: String) raises:
    var fake = FakeSystemd.installed()
    fake.set_fs_unit(Instance.B, state)
    var before = fake.record()
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_equal(
        detail(done), _refusal("tierstore-fs@b.service is " + word)
    )
    _nothing_done(fake, before)


def test_prepare_refuses_an_fs_unit_in_any_state_that_may_run_a_process() raises:
    """A unit of the second template that is activating or deactivating counts
    as running, and is named with its state: the process may still hold the
    mount.
    Catches: a look that takes only `active` for running."""
    _in_a_running_state(UnitState.ACTIVATING, "activating")
    _in_a_running_state(UnitState.DEACTIVATING, "deactivating")


def test_prepare_refuses_a_record_that_names_fs_live() raises:
    """A record at rest that names `fs_live`, with no fs unit running and no
    marker, is refused on its own, naming the key, and nothing is recorded.
    Catches: a node that an earlier release left with an fs instance recorded
    being updated as if it had none."""
    var fake = FakeSystemd.installed()
    fake.set_fs_live(Optional[Instance](Instance.B))
    var before = fake.record()
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_equal(detail(done), _refusal("the record names fs_live b"))
    _nothing_done(fake, before)


def test_prepare_refuses_a_lone_run_fs_marker() raises:
    """A lone `run-fs-b` marker, with no unit running and no record key, is
    refused on its own, naming the marker.
    Catches: an update that starts the store while a marker would start the
    second unit at the next boot."""
    var fake = FakeSystemd.installed()
    fake.set_fs_marker(Instance.B)
    var before = fake.record()
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_equal(detail(done), _refusal("the marker run-fs-b is present"))
    _nothing_done(fake, before)


def test_the_refusal_comes_before_any_release_is_asked() raises:
    """The refusal comes before the asks of the releases and applies to a
    first install too: no capability of any release is read, and a first
    install on a host with a leftover marker is refused.
    Catches: a refusal that runs after the previous release was run."""
    var fake = FakeSystemd.fs_installed()
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    for line in fake.log():
        assert_false(line.startswith("host.check_config"), line)
        assert_false(line.startswith("host.capabilities"), line)

    var empty = FakeSystemd.empty()
    empty.set_fs_marker(Instance.A)
    assert_failed(
        empty.run(Step.PREPARE, params(NEW, None)), Reason.MODE_UNSUPPORTED
    )


def test_prepare_takes_a_node_whose_fs_units_are_inactive_and_markers_gone() raises:
    """Fs units that are inactive or failed, with no marker, are no refusal,
    and a committed record that says `fs_switch` with no `fs_live` is none
    either: `prepare` records the update and the update goes on, the hook
    never touching an fs unit.
    Catches: a refusal of a node that has left the two-process layout."""
    var fake = FakeSystemd.installed()
    fake.set_fs_unit(Instance.A, UnitState.INACTIVE)
    fake.set_fs_unit(Instance.B, UnitState.FAILED)
    var at_rest = Record.idle(Optional[Instance](Instance.A))
    at_rest.fs_switch = True
    at_rest.markers.append(Marker.SWAPPED)
    at_rest.markers.append(Marker.VERIFIED)
    at_rest.markers.append(Marker.STOPPING)
    at_rest.to = Optional[String](OLD)
    at_rest.version = Optional[String]("0.4.0")
    at_rest.check()
    fake.set_record(at_rest)
    var p = params(NEW, OLD)
    assert_ok(fake.run(Step.PREPARE, p))
    var prepared = fake.record()
    assert_true(prepared.updating)
    assert_true(Bool(prepared.mode) and prepared.mode.value() == Mode.HANDOVER)
    assert_false(Bool(prepared.fs_live))
    assert_false(Bool(prepared.fs_next))
    fake.fake_cutover(p)
    fake.fake_verify(p)
    assert_equal(len(fake.fs_actions()), 0)


def _left_with_fs_next() raises -> FakeSystemd:
    """The host after the update to `NEW` swapped and its updater went away,
    with the record the earlier release wrote: `fs_live` a and `fs_next` b."""
    var fake = FakeSystemd.installed()
    var p = params(NEW, OLD)
    fake.drive(p, _only(Step.PREPARE))
    fake.fake_cutover(p)
    fake.set_unit(Instance.B, UnitState.INACTIVE, None)
    fake.set_unit(Instance.A, UnitState.ACTIVE, Optional[String](OLD), True)
    fake.set_installed(Optional[String](OLD))
    var record = fake.record()
    record.fs_live = Optional[Instance](Instance.A)
    record.fs_next = Optional[Instance](Instance.B)
    fake.set_record(record)
    return fake^


def _refused_not_rolled_back(step: Step) raises:
    var fake = _left_with_fs_next()
    var before = fake.record()
    var acts = len(fake.log())
    var done = fake.run(step, params(NEWER, OLD))
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_equal(
        detail(done), _refusal("the update in flight names fs_next b")
    )
    assert_true(fake.record() == before)
    assert_false(_changed_a_unit_or_a_binary(_since(fake.log(), acts)))
    assert_equal(len(fake.fs_actions()), 0)


def test_a_stale_record_with_fs_next_is_refused_not_rolled_back() raises:
    """The `prepare` and the `rollback` of the next order, over a stale
    record of an update that names `fs_next`, are refused with
    `mode_unsupported` and the closing words, naming the key, and the update
    is not rolled back: no unit is started or stopped, no binary put back,
    and the record is as it was.
    Catches: a rollback that puts the store back and leaves the fs instance
    on the release the failed update started."""
    _refused_not_rolled_back(Step.PREPARE)
    _refused_not_rolled_back(Step.ROLLBACK)


def test_a_rollback_of_an_update_that_gave_the_fs_unit_up_is_refused() raises:
    """The `rollback` of an update in flight, with the params of that update,
    that says `fs_switch` (an earlier release gave the fs unit up for the one
    process) is refused the same way, naming the key, and nothing is done.
    Catches: a rollback that cannot put the fs instance back and goes on."""
    var fake = FakeSystemd.installed()
    var p = params(NEW, OLD)
    fake.drive(p, _only(Step.PREPARE))
    fake.fake_cutover(p)
    var record = fake.record()
    record.fs_live = Optional[Instance](Instance.A)
    record.fs_switch = True
    fake.set_record(record)
    var acts = len(fake.log())
    var done = fake.run(Step.ROLLBACK, p)
    assert_failed(done, Reason.MODE_UNSUPPORTED)
    assert_equal(
        detail(done), _refusal("the update in flight says fs_switch")
    )
    assert_true(fake.record() == record)
    assert_false(_changed_a_unit_or_a_binary(_since(fake.log(), acts)))


def main() raises:
    test_prepare_refuses_a_node_that_still_runs_tierstore_fs()
    test_prepare_refuses_an_fs_unit_in_any_state_that_may_run_a_process()
    test_prepare_refuses_a_record_that_names_fs_live()
    test_prepare_refuses_a_lone_run_fs_marker()
    test_the_refusal_comes_before_any_release_is_asked()
    test_prepare_takes_a_node_whose_fs_units_are_inactive_and_markers_gone()
    test_a_stale_record_with_fs_next_is_refused_not_rolled_back()
    test_a_rollback_of_an_update_that_gave_the_fs_unit_up_is_refused()
