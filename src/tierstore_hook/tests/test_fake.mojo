# =============================================================================
# test_fake.mojo: the fake machine of the other tests (`testing.mojo`,
# `testing_steps.mojo`): the assertions it offers say why they fail, the
# world it looks at has what a test sets up, and its models of `cutover` and
# `verify` and its `drive` fail loudly when a test sets up what they cannot
# step from.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.ports import Instance
from tierstore_hook.record import Mode, Record
from tierstore_hook.report import Done, Reason
from tierstore_hook.testing import (
    CONFIG,
    FakeSystemd,
    NEW,
    OLD,
    assert_deferred,
    assert_failed,
    assert_ok,
    params,
    params_with,
    version_of,
)


def _bytes_of(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _in_flight_without_next() -> Record:
    """A record of an update in flight that names no instance to start."""
    var record = Record.idle(Optional[Instance](Instance.A))
    record.updating = True
    record.from_release = Optional[String](String(OLD))
    record.to = Optional[String](String(NEW))
    record.version = Optional[String](version_of(String(NEW)))
    record.mode = Optional[Mode](Mode.HANDOVER)
    return record^


def test_the_assertions_say_what_they_expected_and_what_they_got() raises:
    """`assert_ok`, `assert_failed` and `assert_deferred` raise, with a message
    that names what was expected and what the step did, for a step that did
    something else: a failure for a success; a success, another reason or a
    deferral for a failure; a success, another reason, another delay or a
    failure for a deferral.

    Catches: an assertion helper that lets a wrong outcome of a step pass.
    """
    var failure = Done.fail(Reason.BAD_PARAMS, "x")
    var success = Done.ok("y")
    var deferral = Done.deferred(Reason.DRAINING, "z", 10)

    var raised = False
    try:
        assert_ok(failure)
    except e:
        raised = True
        assert_equal(String(e), String("expected success, got: ", failure))
    assert_true(raised)

    raised = False
    try:
        assert_failed(success, Reason.BAD_PARAMS)
    except e:
        raised = True
        assert_equal(String(e), String("expected a failure of ", Reason.BAD_PARAMS, ", got: ", success))
    assert_true(raised)

    raised = False
    try:
        assert_failed(failure, Reason.DRAINING)
    except e:
        raised = True
        assert_equal(String(e), String("expected a failure of ", Reason.DRAINING, ", got: ", failure))
    assert_true(raised)

    raised = False
    try:
        assert_deferred(success, Reason.DRAINING, 10)
    except e:
        raised = True
        assert_equal(String(e), String("expected a deferral of ", Reason.DRAINING, ", got: ", success))
    assert_true(raised)

    raised = False
    try:
        assert_deferred(deferral, Reason.HOST_NOT_READY, 10)
    except e:
        raised = True
        assert_equal(String(e), String("expected a deferral of ", Reason.HOST_NOT_READY, ", got: ", deferral))
    assert_true(raised)

    raised = False
    try:
        assert_deferred(deferral, Reason.DRAINING, 30)
    except e:
        raised = True
        assert_equal(String(e), String("expected a retry after ", 30, " seconds, got: ", deferral))
    assert_true(raised)

    assert_ok(success)
    assert_failed(failure, Reason.BAD_PARAMS)
    assert_deferred(deferral, Reason.DRAINING, 10)


def test_params_that_do_not_parse_are_reported_by_the_fake() raises:
    """`params_with` raises, naming the fake's params, when the lines it is
    given are no TOML.

    Catches: a fake that hands a test params it did not read.
    """
    var raised = False
    try:
        _ = params_with(String(NEW), Optional[String](), "= not toml\n")
    except e:
        raised = True
        assert_true(String(e).startswith("the fake's params do not parse: "), String(e))
    assert_true(raised)


def test_a_host_with_nothing_on_it_serves_nothing_and_has_no_record() raises:
    """A host with nothing installed has no serving instance and no version
    served, and `record` raises for it, with the fake's words, and for a record
    on disk that does not decode.

    Catches: a fake that invents a serving instance or a record.
    """
    var fake = FakeSystemd.empty()
    assert_false(Bool(fake.serving()))
    assert_false(Bool(fake.serving_version()))
    var raised = False
    try:
        _ = fake.record()
    except e:
        raised = True
        assert_equal(String(e), "the fake has no record")
    assert_true(raised)
    fake.set_record_bytes(Optional[List[UInt8]](_bytes_of("{ not json")))
    raised = False
    try:
        _ = fake.record()
    except e:
        raised = True
        assert_true(String(e).startswith("the record on disk does not decode: "), String(e))
    assert_true(raised)


def test_drive_names_a_step_the_fake_does_not_model() raises:
    """`drive` raises for a step that is neither run by the hook nor modelled,
    naming it.

    Catches: a `drive` that skips a step it cannot run and reports success.
    """
    var fake = FakeSystemd.installed()
    var raised = False
    try:
        fake.drive(params(String(NEW), Optional[String](String(OLD))), [Step.CLEANUP])
    except e:
        raised = True
        assert_equal(String(e), "drive: the step cleanup is not modelled by this fake")
    assert_true(raised)


def _model_failure(mut fake: FakeSystemd, step: Step) raises -> String:
    """The message of the `Error` the fake's model of `step` raises, or a text
    that says it raised none."""
    var p = params(String(NEW), Optional[String](String(OLD)))
    try:
        if step == Step.CUTOVER:
            fake.fake_cutover(p)
        else:
            fake.fake_verify(p)
    except e:
        return String(e)
    return String("no error")


def test_the_models_of_cutover_and_verify_fail_when_there_is_nothing_to_step_from() raises:
    """The fake's models of `cutover` and `verify` raise, naming the step and
    why, on a host with no record, a record that does not decode and a record
    of an update that names no instance to start, and `verify` also when the
    instance to look at is not active.

    Catches: a model that reports a step done that had nothing to do it from.
    """
    for step in [Step.CUTOVER, Step.VERIFY]:
        var head = String("the fake's model of ", step.name(), " failed: ")
        var none = FakeSystemd.installed()
        none.set_record_bytes(Optional[List[UInt8]]())
        var said = _model_failure(none, step)
        assert_true(said.startswith(head), said)
        assert_true("the fake has no record to step from" in said, said)

        var garbage = FakeSystemd.installed()
        garbage.set_record_bytes(Optional[List[UInt8]](_bytes_of("{ not json")))
        said = _model_failure(garbage, step)
        assert_true(said.startswith(head), said)
        assert_true("the record is not readable" in said, said)

        var nameless = FakeSystemd.installed()
        nameless.set_record(_in_flight_without_next())
        said = _model_failure(nameless, step)
        assert_true(said.startswith(head), said)
        assert_true("the record of the update in flight names no instance to start" in said, said)

    var prepared = FakeSystemd.installed()
    prepared.drive(params(String(NEW), Optional[String](String(OLD))), [Step.PREPARE])
    var said = _model_failure(prepared, Step.VERIFY)
    assert_true(said.startswith("the fake's model of verify failed: "), said)
    assert_true("tierstore@b is Inactive, not active" in said, said)


def test_the_paths_the_node_file_was_asked_for_are_listed() raises:
    """The paths a step asked the host for the node's file of are listed.

    Catches: a fake that hides which file a step asked for.
    """
    var fake = FakeSystemd.installed()
    assert_ok(fake.run(Step.PREPARE, params(String(NEW), Optional[String](String(OLD)))))
    var paths = fake.config_paths()
    assert_equal(len(paths), 1)
    assert_equal(paths[0], CONFIG)


def main() raises:
    test_the_assertions_say_what_they_expected_and_what_they_got()
    test_params_that_do_not_parse_are_reported_by_the_fake()
    test_a_host_with_nothing_on_it_serves_nothing_and_has_no_record()
    test_drive_names_a_step_the_fake_does_not_model()
    test_the_models_of_cutover_and_verify_fail_when_there_is_nothing_to_step_from()
    test_the_paths_the_node_file_was_asked_for_are_listed()
