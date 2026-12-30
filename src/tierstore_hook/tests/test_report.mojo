# =============================================================================
# test_report.mojo: the last line and the exit status of a step, the spelling
# rule for paths, and the small types of the ports (the Rust release's
# crates/tierstore/src/server/update_hook/report_tests.rs, plain.rs and the
# types of ports.rs).
#
# Not ported: the Rust test of a failed write of the line to a closed output
# (`a_write_that_fails_is_an_error`), because this port returns the line as a
# text and the program writes it; and the two checks of `From<RecordError>` and
# `From<Invalid>`, which are the `done()` methods of those types and are tested
# with them.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.plain import is_plain, join_path
from tierstore_hook.ports import (
    Family,
    Instance,
    MARKER_DIR,
    PortError,
    PortKind,
    UnitState,
    marker_path,
)
from tierstore_hook.report import (
    Class,
    Done,
    MAX_REASON_LEN,
    Outcome,
    Reason,
    Report,
    debug_option,
    is_reason_token,
)


def _repeat(letter: String, count: Int) -> String:
    var out = String()
    for _ in range(count):
        out += letter
    return out^


def test_every_reason_is_a_token_and_they_differ() raises:
    """Every reason is a token hostkeeper accepts, no two are the same, and the
    edges of a token are where the contract puts them. Catches: a misspelt or
    too long reason, which hostkeeper replaces with an empty one."""
    var reasons = Reason.all()
    assert_equal(len(reasons), Reason.COUNT)
    for i in range(len(reasons)):
        assert_true(is_reason_token(reasons[i].as_str()), String(reasons[i]))
        for j in range(i + 1, len(reasons)):
            assert_true(reasons[i].as_str() != reasons[j].as_str(), String(reasons[i], " twice"))
    assert_false(is_reason_token(""))
    assert_true(is_reason_token("a1_9"))
    assert_true(is_reason_token("9"))
    assert_true(is_reason_token("_"))
    assert_false(is_reason_token("a-b"))
    assert_false(is_reason_token("Upper"))
    assert_false(is_reason_token("with space"))
    assert_false(is_reason_token(_repeat("a", MAX_REASON_LEN + 1)))
    assert_true(is_reason_token(_repeat("a", MAX_REASON_LEN)))
    assert_false(is_reason_token("a{"))
    assert_false(is_reason_token("a`"))
    assert_false(is_reason_token("a/"))
    assert_false(is_reason_token("a:"))


def test_the_tokens_are_the_ones_the_contract_documents() raises:
    """The token of each reason is the one the operator's page spells, in the
    order of the list. Catches: a token renamed, which hostkeeper would read
    as an unknown reason."""
    var tokens: List[String] = [
        "bad_args",
        "bad_params",
        "locked",
        "state_invalid",
        "out_of_order",
        "not_verified",
        "committed",
        "not_confirmed",
        "host_not_ready",
        "draining",
        "not_ready",
        "probe_failed",
        "wrong_build",
        "handoff_not_configured",
        "config_missing",
        "config_refused",
        "service_manager_unknown",
        "no_previous_release",
        "unit_failed",
        "state_io",
        "host_failed",
        "mode_unsupported",
        "provider_refused",
        "mounted_tree_wrong",
        "provider_busy",
    ]
    var reasons = Reason.all()
    assert_equal(len(tokens), len(reasons))
    for i in range(len(tokens)):
        assert_equal(reasons[i].as_str(), tokens[i])
        assert_equal(String(reasons[i]), tokens[i])


def test_the_class_follows_the_reason() raises:
    """Each reason blames the class the Rust release gives it: the host, the
    node's configuration and the hook's own inputs are the environment; what
    the new release does is the release. The two lists together are every
    reason. Catches: a reason blamed on the wrong side, which makes the fleet
    roll back for a host fault or carry on over a bad release."""
    var environment: List[Reason] = [
        Reason.BAD_ARGS,
        Reason.BAD_PARAMS,
        Reason.LOCKED,
        Reason.STATE_INVALID,
        Reason.HOST_NOT_READY,
        Reason.DRAINING,
        Reason.HANDOFF_NOT_CONFIGURED,
        Reason.CONFIG_MISSING,
        Reason.CONFIG_REFUSED,
        Reason.UNIT_FAILED,
        Reason.STATE_IO,
        Reason.HOST_FAILED,
        Reason.MODE_UNSUPPORTED,
        Reason.PROVIDER_BUSY,
    ]
    var release: List[Reason] = [
        Reason.OUT_OF_ORDER,
        Reason.NOT_VERIFIED,
        Reason.COMMITTED,
        Reason.NOT_CONFIRMED,
        Reason.NOT_READY,
        Reason.PROBE_FAILED,
        Reason.WRONG_BUILD,
        Reason.SERVICE_MANAGER_UNKNOWN,
        Reason.NO_PREVIOUS_RELEASE,
        Reason.PROVIDER_REFUSED,
        Reason.MOUNTED_TREE_WRONG,
    ]
    for reason in environment:
        assert_true(reason.class_() == Class.ENVIRONMENT, String(reason))
    for reason in release:
        assert_true(reason.class_() == Class.RELEASE, String(reason))
    assert_equal(len(environment) + len(release), Reason.COUNT)
    assert_true(Done.fail(Reason.NOT_READY, "x").report.class_ == Class.RELEASE)
    assert_true(Done.deferred(Reason.HOST_NOT_READY, "x", 5).report.class_ == Class.ENVIRONMENT)
    assert_true(Done.ok("x").report.class_ == Class.RELEASE)
    assert_equal(Class.RELEASE.as_str(), "release")
    assert_equal(Class.ENVIRONMENT.as_str(), "environment")
    assert_equal(String(Class.ENVIRONMENT), "environment")


def test_the_last_line_has_the_contract_fields() raises:
    """The last line of a success, a failure and a deferral has `class`,
    `reversible` and `promotion_pending` always, and `reason`,
    `retry_after_secs` and `detail` when set, in byte order of the keys, as one
    object with no newline. Catches: a line hostkeeper reads as `{}`, or a
    field written under another key."""
    var ok = Done.ok("fine")
    assert_equal(ok.report.to_line(), '{"class":"release","detail":"fine","promotion_pending":false,"reversible":true}')
    assert_false("\n" in ok.report.to_line())
    var failed = Done.fail(Reason.HANDOFF_NOT_CONFIGURED, "no socket")
    assert_equal(
        failed.report.to_line(),
        '{"class":"environment","detail":"no socket","promotion_pending":false,"reason":"handoff_not_configured","reversible":true}',
    )
    var deferred = Done.deferred(Reason.HOST_NOT_READY, "later", 30)
    assert_true(deferred.outcome == Outcome.DEFERRED)
    assert_equal(
        deferred.report.to_line(),
        '{"class":"environment","detail":"later","promotion_pending":false,"reason":"host_not_ready","retry_after_secs":30,"reversible":true}',
    )
    var report = Done.ok("x").report.copy()
    report.reversible = False
    report.promotion_pending = True
    report.detail = Optional[String]()
    assert_equal(report.to_line(), '{"class":"release","promotion_pending":true,"reversible":false}')
    assert_equal(String(report), report.to_line())


def test_a_detail_is_escaped_as_json() raises:
    """A detail with a quote, a backslash, a newline, a tab and another control
    byte is written escaped, so the line stays one line of valid JSON. Catches:
    a detail that breaks the line in two or the object open."""
    var done = Done.fail(Reason.STATE_IO, String('a "b" \\ c\nd\te', chr(1)))
    assert_equal(
        done.report.to_line(),
        '{"class":"environment","detail":"a \\"b\\" \\\\ c\\nd\\te\\u0001","promotion_pending":false,"reason":"state_io","reversible":true}',
    )
    assert_false("\n" in done.report.to_line())


def test_the_outcomes_have_the_contract_statuses() raises:
    """The status of each outcome is 0, 1 and 75, and `ok`, `fail` and
    `deferred` give the outcome they are named for, with the retry only on a
    deferral. Catches: an exit status hostkeeper reads as another outcome."""
    assert_equal(Outcome.SUCCESS.code(), 0)
    assert_equal(Outcome.FAILURE.code(), 1)
    assert_equal(Outcome.DEFERRED.code(), 75)
    assert_equal(String(Outcome.DEFERRED), "75")
    assert_true(Done.ok("x").outcome == Outcome.SUCCESS)
    assert_true(Done.fail(Reason.LOCKED, "x").outcome == Outcome.FAILURE)
    assert_true(Done.deferred(Reason.DRAINING, "x", 10).outcome == Outcome.DEFERRED)
    assert_false(Bool(Done.ok("x").report.retry_after_secs))
    assert_false(Bool(Done.fail(Reason.LOCKED, "x").report.retry_after_secs))
    assert_equal(Done.deferred(Reason.DRAINING, "x", 10).report.retry_after_secs.value(), UInt64(10))
    assert_true(Done.ok("x").report.reversible)
    assert_false(Done.ok("x").report.promotion_pending)


def test_a_done_is_written_with_its_status_reason_and_detail() raises:
    """A `Done` is written as the status, the reason or `-`, and the detail, and
    `detail_text` is the detail or nothing. Catches: a failure message in a test
    that hides which step ended how."""
    assert_equal(String(Done.ok("fine")), "0 - fine")
    assert_equal(String(Done.fail(Reason.LOCKED, "busy")), "1 locked busy")
    assert_equal(String(Done.deferred(Reason.DRAINING, "wait", 10)), "75 draining wait")
    assert_equal(Done.ok("fine").detail_text(), "fine")
    var bare = Done.ok("x")
    bare.report.detail = Optional[String]()
    assert_equal(bare.detail_text(), "")
    assert_equal(String(bare), "0 - ")


def test_led_by_puts_a_text_before_the_detail() raises:
    """`led_by` writes `<first>; <detail>`, keeps the outcome, the reason and
    the class, and does nothing for an empty first text; with no detail the
    text is `<first>; `. Catches: a note lost, or a detail doubled."""
    var done = Done.fail(Reason.UNIT_FAILED, "boom").led_by("first")
    assert_equal(done.detail_text(), "first; boom")
    assert_true(done.outcome == Outcome.FAILURE)
    assert_equal(done.report.reason.value().as_str(), "unit_failed")
    assert_true(done.report.class_ == Class.ENVIRONMENT)
    assert_equal(Done.ok("fine").led_by("").detail_text(), "fine")
    var bare = Done.ok("x")
    bare.report.detail = Optional[String]()
    assert_equal(bare.led_by("note").detail_text(), "note; ")


def test_an_option_is_written_as_rust_debug_writes_it() raises:
    """`debug_option` writes `Some("...")` with the text escaped, or `None`.
    Catches: a detail string that shows an unescaped quote."""
    assert_equal(debug_option(Optional("/etc/x")), 'Some("/etc/x")')
    assert_equal(debug_option(Optional('a"b')), 'Some("a\\"b")')
    assert_equal(debug_option(Optional[String]()), "None")


def test_a_port_error_becomes_the_reason_of_its_port() raises:
    """A failing port becomes the reason of its kind and carries the port's
    words, and a busy lock `locked`. Catches: a unit failure reported as a
    state failure, which sends an operator to the wrong tool."""
    var kinds: List[PortKind] = [
        PortKind.UNITS, PortKind.LAUNCHD, PortKind.MARKERS, PortKind.STATE, PortKind.HOST, PortKind.INSTANCES
    ]
    var reasons: List[Reason] = [
        Reason.UNIT_FAILED, Reason.UNIT_FAILED, Reason.STATE_IO, Reason.STATE_IO, Reason.HOST_FAILED, Reason.HOST_FAILED
    ]
    for i in range(len(kinds)):
        var done = PortError.failed(kinds[i], "boom").done()
        assert_true(done.outcome == Outcome.FAILURE)
        assert_true(done.report.reason.value() == reasons[i], String(kinds[i]))
        assert_equal(done.detail_text(), String(kinds[i], ": boom"))
    var busy = PortError.locked().done()
    assert_true(busy.outcome == Outcome.FAILURE)
    assert_true(busy.report.reason.value() == Reason.LOCKED)
    assert_true(busy.report.class_ == Class.ENVIRONMENT)
    assert_equal(busy.detail_text(), "another step holds the lock of the state directory")
    assert_equal(String(PortError.locked()), "another step holds the lock of the state directory")
    assert_equal(String(PortError.failed(PortKind.HOST, "x")), "host: x")


def test_every_kind_of_port_names_itself() raises:
    """Each kind of port is written as its own word. Catches: a kind that
    names another port in a failure's detail."""
    assert_equal(String(PortKind.UNITS), "units")
    assert_equal(String(PortKind.MARKERS), "markers")
    assert_equal(String(PortKind.LAUNCHD), "launchd")
    assert_equal(String(PortKind.INSTANCES), "instances")
    assert_equal(String(PortKind.HOST), "host")
    assert_equal(String(PortKind.STATE), "state")
    assert_true(PortKind.UNITS != PortKind.STATE)


def test_the_instances_and_their_names() raises:
    """The two instances are `a` and `b`, each the other of the other, read
    back from their letter, and nothing else is read. Catches: a swapped
    letter, which starts the wrong unit."""
    var both = Instance.all()
    assert_equal(len(both), 2)
    assert_true(both[0] == Instance.A)
    assert_true(both[1] == Instance.B)
    assert_equal(Instance.A.letter(), "a")
    assert_equal(Instance.B.letter(), "b")
    assert_equal(String(Instance.B), "b")
    assert_true(Instance.A.other() == Instance.B)
    assert_true(Instance.B.other() == Instance.A)
    assert_true(Instance.from_letter("a").value() == Instance.A)
    assert_true(Instance.from_letter("b").value() == Instance.B)
    assert_false(Bool(Instance.from_letter("c")))
    assert_false(Bool(Instance.from_letter("")))
    assert_false(Bool(Instance.from_letter("A")))


def test_the_families_name_their_units_and_markers() raises:
    """The service's template has the unit `tierstore@<i>.service` and the
    marker `run-<i>`; the earlier second template `tierstore-fs@<i>.service`
    and `run-fs-<i>`. Catches: a unit or marker of one template named as the
    other's, which a check would then judge by the wrong name."""
    assert_equal(Family.STORE.unit(Instance.A), "tierstore@a.service")
    assert_equal(Family.STORE.unit(Instance.B), "tierstore@b.service")
    assert_equal(Family.FS.unit(Instance.A), "tierstore-fs@a.service")
    assert_equal(Family.FS.unit(Instance.B), "tierstore-fs@b.service")
    assert_equal(Family.STORE.marker_file(Instance.A), "run-a")
    assert_equal(Family.FS.marker_file(Instance.B), "run-fs-b")
    assert_equal(String(Family.STORE), "store")
    assert_equal(String(Family.FS), "fs")
    assert_true(Family.STORE != Family.FS)
    assert_equal(marker_path(Instance.A), String(MARKER_DIR, "/run-a"))
    assert_equal(marker_path(Instance.B), "/var/lib/tierstore/run-b")


def test_a_unit_state_runs_when_a_process_may_run() raises:
    """A unit that is active, activating or deactivating may run a process; an
    inactive or failed one does not; each has its Rust debug name. Catches: a
    stopping unit taken as stopped, which lets a start race its drain."""
    assert_true(UnitState.ACTIVE.running())
    assert_true(UnitState.ACTIVATING.running())
    assert_true(UnitState.DEACTIVATING.running())
    assert_false(UnitState.INACTIVE.running())
    assert_false(UnitState.FAILED.running())
    assert_equal(UnitState.ACTIVE.debug_name(), "Active")
    assert_equal(UnitState.ACTIVATING.debug_name(), "Activating")
    assert_equal(UnitState.DEACTIVATING.debug_name(), "Deactivating")
    assert_equal(UnitState.INACTIVE.debug_name(), "Inactive")
    assert_equal(String(UnitState.FAILED), "Failed")
    assert_true(UnitState.ACTIVE != UnitState.FAILED)


def test_a_plain_path_is_absolute_and_clean() raises:
    """A path is plain when it is absolute with no `.` or `..` component and no
    doubled or trailing slash; `/` is plain. Catches: a path with a dot
    component trusted, which names a place the hook did not check."""
    assert_true(is_plain("/"))
    assert_true(is_plain("/a"))
    assert_true(is_plain("/a/b/c"))
    assert_true(is_plain("/a/.b/..c/d.e"))
    assert_true(is_plain("/a/..."))
    assert_false(is_plain(""))
    assert_false(is_plain("a"))
    assert_false(is_plain("a/b"))
    assert_false(is_plain("./a"))
    assert_false(is_plain("/a/"))
    assert_false(is_plain("//a"))
    assert_false(is_plain("/a//b"))
    assert_false(is_plain("/."))
    assert_false(is_plain("/.."))
    assert_false(is_plain("/a/./b"))
    assert_false(is_plain("/a/../b"))
    assert_false(is_plain("/a/.."))
    assert_false(is_plain("/a/."))


def test_join_follows_path_join() raises:
    """`join_path` puts a slash between the two unless the base ends with one
    or is empty, and an absolute part replaces the base. Catches: a doubled
    slash, or a base kept in front of an absolute path."""
    assert_equal(join_path("/a", "b"), "/a/b")
    assert_equal(join_path("/a/", "b"), "/a/b")
    assert_equal(join_path("/", "b"), "/b")
    assert_equal(join_path("/a", "/b"), "/b")
    assert_equal(join_path("", "b"), "b")
    assert_equal(join_path("/a", ""), "/a/")
    assert_equal(join_path("/a", "b/c"), "/a/b/c")


def main() raises:
    test_every_reason_is_a_token_and_they_differ()
    test_the_tokens_are_the_ones_the_contract_documents()
    test_the_class_follows_the_reason()
    test_the_last_line_has_the_contract_fields()
    test_a_detail_is_escaped_as_json()
    test_the_outcomes_have_the_contract_statuses()
    test_a_done_is_written_with_its_status_reason_and_detail()
    test_led_by_puts_a_text_before_the_detail()
    test_an_option_is_written_as_rust_debug_writes_it()
    test_a_port_error_becomes_the_reason_of_its_port()
    test_every_kind_of_port_names_itself()
    test_the_instances_and_their_names()
    test_the_families_name_their_units_and_markers()
    test_a_unit_state_runs_when_a_process_may_run()
    test_a_plain_path_is_absolute_and_clean()
    test_join_follows_path_join()
