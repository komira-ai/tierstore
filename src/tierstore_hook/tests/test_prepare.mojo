# =============================================================================
# test_prepare.mojo: `prepare` of the systemd arm: the hand-over socket, the
# mode, the instances it picks and what it refuses (the Rust release's
# crates/tierstore/src/server/update_hook/systemd_tests/prepare_tests.rs, its
# cases of the configuration's shape, of the instances and of the record).
#
# The checks of the configuration by the releases are in
# test_prepare_checks.mojo, the nodes with a mount in test_prepare_mount.mojo,
# the programs of a first install in test_prepare_programs.mojo and the node
# of the two-process layout in test_prepare_old_layout.mojo.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.ports import (
    CACHE_HANDOFF_CAPABILITY,
    HANDOFF_CAPABILITY,
    HANDOFF_STATE_DIR_CAPABILITY,
    Instance,
    UnitState,
)
from tierstore_hook.record import Marker, Mode, Record
from tierstore_hook.report import Class, Reason
from tierstore_hook.testing import (
    CONFIG,
    DIR_HOT,
    NEW,
    NEWER,
    OLD,
    WITH_CACHE_SOCKET,
    WITH_SOCKET,
    WITHOUT_SOCKET,
    FakeSystemd,
    assert_deferred,
    assert_failed,
    assert_ok,
    detail,
    params,
    params_with,
    version_of,
)


def _only(step: Step) -> List[Step]:
    var steps = List[Step]()
    steps.append(step)
    return steps^


def _is(found: Optional[Instance], want: Instance) -> Bool:
    return Bool(found) and found.value() == want


def _mode_is(record: Record, mode: Mode) -> Bool:
    return Bool(record.mode) and record.mode.value() == mode


def _idle_on_a() -> Record:
    return Record.idle(Optional[Instance](Instance.A))


def _has_line(lines: List[String], line: String) -> Bool:
    for seen in lines:
        if seen == line:
            return True
    return False


def _count_prefix(lines: List[String], prefix: String) -> Int:
    var count = 0
    for line in lines:
        if line.startswith(prefix):
            count += 1
    return count


def _words(*items: String) -> List[String]:
    var out = List[String]()
    for item in items:
        out.append(item)
    return out^


def _refused_socket(text: String, words: String) raises:
    var fake = FakeSystemd.installed()
    fake.set_config(text)
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.HANDOFF_NOT_CONFIGURED)
    assert_true(done.report.class_ == Class.ENVIRONMENT, String(done))
    assert_true(words in detail(done), text + ": " + String(done))
    assert_true(fake.record() == _idle_on_a(), text)


def test_prepare_refuses_a_hand_over_socket_that_names_no_socket() raises:
    """A configuration whose `[server] handoff_socket` is an empty string or
    not a string, or that is not TOML, fails `prepare` with
    `handoff_not_configured` of class environment, and nothing is recorded.
    Catches: an update that starts and cannot take the sockets of the old
    instance."""
    var empty_or_not_text = "empty or non-string [server] handoff_socket"
    _refused_socket("[server]\nhandoff_socket = \"\"\n", empty_or_not_text)
    _refused_socket("[server]\nhandoff_socket = 7\n", empty_or_not_text)
    _refused_socket("[server\n", "is not TOML")


def test_a_restart_mode_in_the_params_needs_no_hand_over_socket() raises:
    """With `mode = "restart"` in the params no configuration is read at all,
    the staged binary is asked once what it can do, and the update is
    recorded in restart mode.
    Catches: a declared restart that is still refused for the socket of a
    configuration it never uses."""
    var fake = FakeSystemd.installed()
    fake.set_config(None)
    var p = params_with(NEW, OLD, "mode = \"restart\"\n")
    assert_ok(fake.run(Step.PREPARE, p))
    assert_true(_mode_is(fake.record(), Mode.RESTART))
    assert_equal(len(fake.config_paths()), 0)
    assert_equal(_count_prefix(fake.log(), "host.capabilities"), 1)


def _mode_of(
    staged: List[String],
    previous: List[String],
    mode: Mode,
    config: Optional[String],
) raises:
    var fake = FakeSystemd.installed()
    if config:
        fake.set_config(config)
    fake.set_capabilities(NEW, staged)
    fake.set_capabilities(OLD, previous)
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_ok(done)
    var record = fake.record()
    assert_true(_mode_is(record, mode), String(record))
    assert_true(mode.as_str() in detail(done), String(done))


def test_the_mode_is_a_hand_over_only_when_both_releases_can_hand_over() raises:
    """The mode is a hand-over only when both the staged and the previous
    release list `handoff-socket-v1`, and a restart when either does not;
    the detail says the mode.
    Catches: a hand-over chosen between releases of which one cannot take or
    give the sockets."""
    var capable = _words(HANDOFF_CAPABILITY)
    var incapable = List[String]()
    var other = _words("other-v1")
    _mode_of(capable, capable, Mode.HANDOVER, None)
    _mode_of(incapable, capable, Mode.RESTART, None)
    _mode_of(capable, incapable, Mode.RESTART, None)
    _mode_of(other, other, Mode.RESTART, None)


def test_a_cache_shape_hands_over_only_between_releases_with_the_cache_word() raises:
    """For a configuration with `[server] handoff_socket` and `[local_cache]`
    the mode is a hand-over only when both releases list `handoff-socket-v1`
    and `handoff-cache-v1`, and a restart when either lacks the cache word.
    Catches: a cache shape handed over to or from a release that refuses the
    keys."""
    var both = _words(HANDOFF_CAPABILITY, CACHE_HANDOFF_CAPABILITY)
    var socket_only = _words(HANDOFF_CAPABILITY)
    var cache = Optional[String](WITH_CACHE_SOCKET)
    _mode_of(both, both, Mode.HANDOVER, cache)
    _mode_of(socket_only, both, Mode.RESTART, cache)
    _mode_of(both, socket_only, Mode.RESTART, cache)
    _mode_of(socket_only, socket_only, Mode.RESTART, cache)


def test_a_storage_node_hands_over_with_the_socket_word_alone() raises:
    """A storage node's configuration without `[local_cache]` still hands
    over between releases that list only `handoff-socket-v1`.
    Catches: a cache word demanded of a node that has no cache."""
    var fake = FakeSystemd.installed()
    fake.set_config(WITH_SOCKET)
    var socket_only = _words(HANDOFF_CAPABILITY)
    fake.set_capabilities(NEW, socket_only)
    fake.set_capabilities(OLD, socket_only)
    assert_ok(fake.run(Step.PREPARE, params(NEW, OLD)))
    assert_true(_mode_is(fake.record(), Mode.HANDOVER))


def _by_default(
    text: String,
    staged: List[String],
    previous: List[String],
    mode: Mode,
) raises:
    var fake = FakeSystemd.installed()
    fake.set_config(text)
    fake.set_capabilities(NEW, staged)
    fake.set_capabilities(OLD, previous)
    assert_ok(fake.run(Step.PREPARE, params(NEW, OLD)))
    assert_true(
        _mode_is(fake.record(), mode),
        text + " " + String(fake.record()),
    )


def _by_default_all(text: String) raises:
    var all = _words(
        HANDOFF_CAPABILITY,
        CACHE_HANDOFF_CAPABILITY,
        HANDOFF_STATE_DIR_CAPABILITY,
    )
    var without_state_dir = _words(
        HANDOFF_CAPABILITY, CACHE_HANDOFF_CAPABILITY
    )
    _by_default(text, all, all, Mode.HANDOVER)
    _by_default(text, without_state_dir, all, Mode.RESTART)
    _by_default(text, all, without_state_dir, Mode.RESTART)


def test_a_configuration_without_the_hand_over_socket_hands_over_by_the_default() raises:
    """A configuration that leaves `handoff_socket` out, of any shape
    (nothing in `[server]`, no `[server]`, a top-level key outside it, a
    `[server]` that is not a table, a cache node), is not refused: the update
    is a hand-over when both releases list `handoff-state-dir-v1`, and a
    restart when either lacks it, since the running release would have no
    control socket.
    Catches: a node that relies on the default socket handed over to a
    release that has no default."""
    _by_default_all("")
    _by_default_all(WITHOUT_SOCKET)
    _by_default_all("server = 3\n")
    _by_default_all("handoff_socket = \"/x.sock\"\n")
    _by_default_all("[local_cache]\npath = \"/c\"\n")


def _hot_tier(text: String, mode: Mode) raises:
    var fake = FakeSystemd.installed()
    fake.set_config(text)
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_ok(done)
    assert_true(_mode_is(fake.record(), mode), text)
    assert_true(mode.as_str() in detail(done), String(done))


def test_a_directory_as_the_hot_tier_is_a_restart() raises:
    """A configuration whose hot tier is `kind = "dir"` is a restart even
    when both releases list every hand-over word and the socket is named,
    left out, or empty (not refused, as no socket is used); the other kinds
    of hot tier still hand over; the restart is recorded and the detail says
    it.
    Catches: two instances sharing one directory's lease."""
    var dir_without_socket = "[hot_store]\nkind = \"dir\"\npath = \"/h\"\n"
    var dir_empty_socket = (
        "[server]\nhandoff_socket = \"\"\n[hot_store]\nkind = \"dir\"\n"
    )
    var memory = (
        "[server]\nhandoff_socket = \"/s.sock\"\n[hot_store]\nkind ="
        " \"memory\"\n"
    )
    var s3 = (
        "[server]\nhandoff_socket = \"/s.sock\"\n[hot_store]\nkind = \"s3\"\n"
    )
    var hot_not_table = "[server]\nhandoff_socket = \"/s.sock\"\n"
    _hot_tier(DIR_HOT, Mode.RESTART)
    _hot_tier(dir_without_socket, Mode.RESTART)
    _hot_tier(dir_empty_socket, Mode.RESTART)
    _hot_tier(memory, Mode.HANDOVER)
    _hot_tier(s3, Mode.HANDOVER)
    _hot_tier(hot_not_table, Mode.HANDOVER)


def test_a_first_install_with_a_directory_as_the_hot_tier_records_no_mode() raises:
    """A first install, which hands nothing over, is not judged by its hot
    tier: the configuration is not read for its shape, so a directory there
    changes nothing.
    Catches: a first install recorded as a restart for a shape it never
    hands over."""
    var fake = FakeSystemd.installed()
    fake.set_config(DIR_HOT)
    assert_ok(fake.run(Step.PREPARE, params(NEW, None)))
    assert_false(Bool(fake.record().mode))


def test_a_restart_mode_in_the_params_restarts_a_cache_shape() raises:
    """`mode = "restart"` in the params gives a restart for a cache shape
    that both releases could hand over.
    Catches: a declared restart ignored for a cache node."""
    var fake = FakeSystemd.installed()
    fake.set_config(WITH_CACHE_SOCKET)
    var p = params_with(NEW, OLD, "mode = \"restart\"\n")
    assert_ok(fake.run(Step.PREPARE, p))
    assert_true(_mode_is(fake.record(), Mode.RESTART))


def test_prepare_names_what_is_missing_of_the_configuration() raises:
    """`config_file` missing from the params is `bad_params`, and a
    configuration file that does not exist is `config_missing` naming the
    path, both before anything is recorded.
    Catches: an update that goes on with no configuration to read."""
    var fake = FakeSystemd.installed()
    var no_path = params_with(NEW, OLD, "")
    assert_failed(fake.run(Step.PREPARE, no_path), Reason.BAD_PARAMS)

    fake.set_config(None)
    var missing = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(missing, Reason.CONFIG_MISSING)
    assert_true(CONFIG in detail(missing), String(missing))
    assert_true(fake.record() == _idle_on_a())


def test_prepare_failing_on_a_committed_record_at_rest_is_reversible() raises:
    """A `prepare` that fails before it saves, run on the committed record of
    a finished update, reports `reversible` true: nothing was committed by
    it. The record at rest is laid down by hand (this release has no
    `cleanup` to finish an update with).
    Catches: a flag taken from the `stopping` marker of a record at rest."""
    var fake = FakeSystemd.installed()
    var at_rest = Record.idle(Optional[Instance](Instance.A))
    at_rest.markers.append(Marker.SWAPPED)
    at_rest.markers.append(Marker.VERIFIED)
    at_rest.markers.append(Marker.STOPPING)
    at_rest.to = Optional[String](NEW)
    at_rest.version = Optional[String](version_of(NEW))
    at_rest.check()
    fake.set_record(at_rest)
    assert_true(fake.record().committed())
    assert_false(fake.record().updating)
    fake.set_config(None)
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.CONFIG_MISSING)
    assert_true(done.report.reversible, String(done))


def test_prepare_fails_with_host_failed_when_the_host_cannot_be_asked() raises:
    """A host that cannot be asked fails `prepare` with `host_failed`: the
    configuration unreadable, a call for capabilities that fails, a staged
    binary or a previous one the host does not know.
    Catches: a host failure reported as a refusal of the update, or passed
    over."""
    for prefix in _words("host.config", "host.capabilities"):
        var fake = FakeSystemd.installed()
        fake.fail_on(Optional[String](prefix))
        assert_failed(
            fake.run(Step.PREPARE, params(NEW, OLD)), Reason.HOST_FAILED
        )
    var unknown = "/var/lib/hostkeeper/packages/tierstore/0.9.0"
    var fake = FakeSystemd.installed()
    assert_failed(
        fake.run(Step.PREPARE, params(unknown, OLD)), Reason.HOST_FAILED
    )
    assert_failed(
        fake.run(Step.PREPARE, params(NEW, unknown)), Reason.HOST_FAILED
    )


def test_prepare_defers_while_both_instances_run() raises:
    """`prepare` with both instances running defers with `host_not_ready`
    (exit 75, retry in 30 seconds) and writes nothing: the old instance of an
    earlier update still drains.
    Catches: an update started over an instance that still drains."""
    var fake = FakeSystemd.installed()
    fake.set_unit(Instance.B, UnitState.ACTIVE, Optional[String](OLD))
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_deferred(done, Reason.HOST_NOT_READY, 30)
    assert_true(done.report.reversible, String(done))
    assert_false(_has_line(fake.log(), "state.save"))


def test_prepare_run_again_with_nothing_started_chooses_the_same_instances() raises:
    """`prepare` run again, with nothing started since, chooses the same
    instances and writes the same record: it asks systemd again and finds
    what the first run found.
    Catches: a second `prepare` that flips the instances."""
    var fake = FakeSystemd.installed()
    var p = params(NEW, OLD)
    assert_ok(fake.run(Step.PREPARE, p))
    var first = fake.record()
    assert_true(_is(first.live, Instance.A))
    assert_true(_is(first.next, Instance.B))
    assert_ok(fake.run(Step.PREPARE, p))
    assert_true(fake.record() == first)


def test_prepare_over_a_halted_update_takes_the_instances_from_systemd() raises:
    """`prepare` of an update over the record of an earlier update that never
    reached `swapped` (its `cutover` started b, which went on to take the
    sockets) takes the instances from systemd: while both run it defers
    (`host_not_ready`) and records nothing; once only b runs, b is live and a
    is next, and the update cuts over to a. The halted state is laid down
    with the fake's units (this release has no `cutover` to give up half way).
    Catches: a `prepare` that kept the earlier record's `live` a and `next`
    b, after which `cutover` started the b that already ran the earlier
    release."""
    var fake = FakeSystemd.installed()
    var halted = params(NEW, OLD)
    fake.drive(halted, _only(Step.PREPARE))
    # b started and took the sockets while a still runs.
    fake.set_unit(Instance.B, UnitState.ACTIVE, Optional[String](NEW))
    var stale = fake.record()
    assert_true(stale.updating)
    assert_equal(len(stale.markers), 0)
    assert_true(_is(stale.live, Instance.A))
    assert_true(_is(stale.next, Instance.B))

    var p = params(NEWER, OLD)
    assert_deferred(fake.run(Step.PREPARE, p), Reason.HOST_NOT_READY, 30)
    assert_true(fake.record() == stale)

    # b took the sockets and a drained and exited, the earlier update still
    # on record.
    fake.set_takeover_looks(0)
    fake.set_unit(Instance.A, UnitState.INACTIVE, None)
    fake.set_unit(Instance.B, UnitState.ACTIVE, Optional[String](NEW), True)
    assert_ok(fake.run(Step.PREPARE, p))
    var record = fake.record()
    assert_true(_is(record.live, Instance.B))
    assert_true(_is(record.next, Instance.A))
    assert_true(Bool(record.to) and record.to.value() == NEWER)

    fake.fake_cutover(p)
    fake.fake_verify(p)
    assert_true(_is(fake.serving(), Instance.A))
    assert_true(
        Bool(fake.serving_version())
        and fake.serving_version().value() == version_of(NEWER)
    )


def _live_after(
    a: UnitState,
    b: Optional[UnitState],
    previous: Optional[String],
    live: Optional[Instance],
    next: Instance,
) raises:
    var fake = FakeSystemd.installed()
    if a == UnitState.INACTIVE:
        fake.set_unit(Instance.A, a, None)
    else:
        fake.set_unit(Instance.A, a, Optional[String](OLD))
    if b:
        fake.set_unit(Instance.B, b.value(), Optional[String](OLD))
    assert_ok(fake.run(Step.PREPARE, params(NEW, previous)))
    var record = fake.record()
    if live:
        assert_true(_is(record.live, live.value()), String(record))
    else:
        assert_false(Bool(record.live), String(record))
    assert_true(_is(record.next, next), String(record))


def test_prepare_finds_the_live_instance_from_the_record_or_from_systemd() raises:
    """When no instance runs, an update goes on from the instance the record
    says served last, and a first install has none; with no record at all the
    instance that runs is the live one; with only b running b is live.
    Catches: a live instance taken from the record when systemd says
    otherwise, or one invented for a first install."""
    _live_after(
        UnitState.INACTIVE,
        None,
        Optional[String](OLD),
        Optional[Instance](Instance.A),
        Instance.B,
    )
    _live_after(UnitState.INACTIVE, None, None, None, Instance.A)

    var no_record = FakeSystemd.installed()
    no_record.set_record_bytes(None)
    assert_ok(no_record.run(Step.PREPARE, params(NEW, OLD)))
    assert_true(_is(no_record.record().live, Instance.A))

    _live_after(
        UnitState.INACTIVE,
        Optional[UnitState](UnitState.ACTIVE),
        Optional[String](OLD),
        Optional[Instance](Instance.B),
        Instance.A,
    )


def test_prepare_refuses_an_update_that_is_past_its_cutover() raises:
    """`prepare` refuses to start over an update that is past its cutover: it
    fails with `out_of_order` and leaves the record as it is.
    Catches: a new update recorded over one that has swapped."""
    var fake = FakeSystemd.installed()
    var p = params(NEW, OLD)
    fake.drive(p, _only(Step.PREPARE))
    fake.fake_cutover(p)
    var before = fake.record()
    assert_failed(fake.run(Step.PREPARE, p), Reason.OUT_OF_ORDER)
    assert_true(fake.record() == before)


def test_prepare_reports_a_failed_unit_look_and_a_failed_write() raises:
    """A unit that cannot be asked fails `prepare` with `unit_failed`, and a
    record that cannot be written with `state_io`.
    Catches: a failed look or write passed over, or reported as another
    reason."""
    var asked = FakeSystemd.installed()
    asked.fail_on(Optional[String]("units.state"))
    assert_failed(
        asked.run(Step.PREPARE, params(NEW, OLD)), Reason.UNIT_FAILED
    )

    var written = FakeSystemd.installed()
    written.fail_on(Optional[String]("state.save"))
    assert_failed(
        written.run(Step.PREPARE, params(NEW, OLD)), Reason.STATE_IO
    )


def main() raises:
    test_prepare_refuses_a_hand_over_socket_that_names_no_socket()
    test_a_restart_mode_in_the_params_needs_no_hand_over_socket()
    test_the_mode_is_a_hand_over_only_when_both_releases_can_hand_over()
    test_a_cache_shape_hands_over_only_between_releases_with_the_cache_word()
    test_a_storage_node_hands_over_with_the_socket_word_alone()
    test_a_configuration_without_the_hand_over_socket_hands_over_by_the_default()
    test_a_directory_as_the_hot_tier_is_a_restart()
    test_a_first_install_with_a_directory_as_the_hot_tier_records_no_mode()
    test_a_restart_mode_in_the_params_restarts_a_cache_shape()
    test_prepare_names_what_is_missing_of_the_configuration()
    test_prepare_failing_on_a_committed_record_at_rest_is_reversible()
    test_prepare_fails_with_host_failed_when_the_host_cannot_be_asked()
    test_prepare_defers_while_both_instances_run()
    test_prepare_run_again_with_nothing_started_chooses_the_same_instances()
    test_prepare_over_a_halted_update_takes_the_instances_from_systemd()
    test_prepare_finds_the_live_instance_from_the_record_or_from_systemd()
    test_prepare_refuses_an_update_that_is_past_its_cutover()
    test_prepare_reports_a_failed_unit_look_and_a_failed_write()
