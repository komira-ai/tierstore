# =============================================================================
# test_prepare_checks.mojo: `prepare` has the staged release and the previous
# release check the node's configuration before anything is recorded (the Rust
# release's crates/tierstore/src/server/update_hook/systemd_tests/
# prepare_tests.rs, its cases of the releases' checks).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.ports import Instance
from tierstore_hook.record import Mode, Record
from tierstore_hook.report import Class, Reason
from tierstore_hook.testing import (
    CONFIG,
    NEW,
    OLD,
    WITH_CACHE_SOCKET,
    FakeSystemd,
    assert_failed,
    assert_ok,
    detail,
    params,
    params_with,
)

comptime _CHECK = "host.check_config "

comptime REFUSAL = "tierstore: config file /etc/tierstore/config.toml: server.handoff_socket: a cache node does not hand off its sockets; leave it out"
"""The line a release that predates the cache shapes prints when it refuses
the key."""


def _idle_on_a() -> Record:
    return Record.idle(Optional[Instance](Instance.A))


def _checks(mut fake: FakeSystemd) raises -> List[String]:
    """The `host.check_config <release> <config>` lines of the log, in order."""
    var out = List[String]()
    for line in fake.log():
        if line.startswith(_CHECK):
            out.append(line)
    return out^


def _touched_a_unit_or_saved(lines: List[String]) -> Bool:
    for line in lines:
        if line.startswith("units.") or line == "state.save":
            return True
    return False


def test_prepare_refuses_a_configuration_the_previous_release_refuses() raises:
    """When the previous release refuses the configuration, `prepare` fails
    with `config_refused` of class environment, the detail names the previous
    release, its path and the refusal line, the record is unchanged, and no
    unit was asked about or touched.
    Catches: an edit made while the live release still refuses the key,
    found only when the live unit restarts onto it."""
    var fake = FakeSystemd.installed()
    fake.set_config(WITH_CACHE_SOCKET)
    fake.set_refusal(OLD, REFUSAL)
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.CONFIG_REFUSED)
    assert_true(done.report.class_ == Class.ENVIRONMENT, String(done))
    var words = detail(done)
    assert_true("previous release" in words, String(done))
    assert_true(OLD in words, String(done))
    assert_true(REFUSAL in words, String(done))
    assert_true(fake.record() == _idle_on_a())
    assert_false(_touched_a_unit_or_saved(fake.log()), String(len(fake.log())))


def test_prepare_refuses_a_configuration_the_staged_release_refuses() raises:
    """When the staged release refuses the configuration, `prepare` fails
    with `config_refused` naming the staged release, and records nothing.
    Catches: a staged release that cannot read the file recorded as the
    target of an update."""
    var fake = FakeSystemd.installed()
    fake.set_refusal(NEW, "tierstore: wait out of range")
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.CONFIG_REFUSED)
    var words = detail(done)
    assert_true("staged release" in words, String(done))
    assert_true(NEW in words, String(done))
    assert_true("tierstore: wait out of range" in words, String(done))
    assert_true(fake.record() == _idle_on_a())


def test_prepare_asks_both_releases_to_check_the_configuration_and_goes_on() raises:
    """When both releases accept the configuration, each is asked once, with
    the configuration file the params name, the staged release first, and
    `prepare` goes on to record a hand-over.
    Catches: a release never asked, or asked about another file, or asked
    before the staged one."""
    var fake = FakeSystemd.installed()
    assert_ok(fake.run(Step.PREPARE, params(NEW, OLD)))
    var checks = _checks(fake)
    assert_equal(len(checks), 2)
    assert_equal(checks[0], _CHECK + NEW + " " + CONFIG)
    assert_equal(checks[1], _CHECK + OLD + " " + CONFIG)
    var record = fake.record()
    assert_true(Bool(record.mode) and record.mode.value() == Mode.HANDOVER)


def test_a_restart_mode_with_a_config_file_still_checks_both_releases() raises:
    """`mode = "restart"` with a `config_file` still has both releases check
    the configuration: a restart onto a refused key is the case that leaves a
    port dark. A refusal by the previous release fails `prepare` and records
    nothing.
    Catches: a declared restart that skips the check of the file."""
    var p = params_with(
        NEW, OLD, "mode = \"restart\"\nconfig_file = \"" + CONFIG + "\"\n"
    )
    var fake = FakeSystemd.installed()
    assert_ok(fake.run(Step.PREPARE, p))
    var record = fake.record()
    assert_true(Bool(record.mode) and record.mode.value() == Mode.RESTART)
    assert_equal(len(_checks(fake)), 2)
    assert_equal(len(fake.config_paths()), 0)

    var refused = FakeSystemd.installed()
    refused.set_refusal(OLD, REFUSAL)
    var done = refused.run(Step.PREPARE, p)
    assert_failed(done, Reason.CONFIG_REFUSED)
    assert_true(refused.record() == _idle_on_a())


def test_a_restart_mode_without_a_config_file_checks_nothing() raises:
    """`mode = "restart"` without a `config_file` reads and checks no
    configuration at all.
    Catches: a check of a file the params never named."""
    var fake = FakeSystemd.installed()
    fake.set_refusal(OLD, REFUSAL)
    var p = params_with(NEW, OLD, "mode = \"restart\"\n")
    assert_ok(fake.run(Step.PREPARE, p))
    assert_equal(len(_checks(fake)), 0)
    assert_equal(len(fake.config_paths()), 0)


def test_a_check_that_cannot_be_run_is_host_failed() raises:
    """A check that cannot be run (the host call fails) fails `prepare` with
    `host_failed`, not `config_refused`, and records nothing.
    Catches: a check that did not run read as an acceptance, or as a
    refusal of the file."""
    var fake = FakeSystemd.installed()
    fake.fail_on(Optional[String]("host.check_config"))
    assert_failed(fake.run(Step.PREPARE, params(NEW, OLD)), Reason.HOST_FAILED)
    assert_true(fake.record() == _idle_on_a())


def test_a_first_install_has_the_staged_release_check_the_configuration() raises:
    """A first install, which has no previous release, has the staged release
    check the configuration the params name, and a refusal fails `prepare`
    with `config_refused`; a first install without a `config_file` checks
    nothing.
    Catches: a first install that runs on a file its release refuses."""
    var fake = FakeSystemd.installed()
    assert_ok(fake.run(Step.PREPARE, params(NEW, None)))
    var checks = _checks(fake)
    assert_equal(len(checks), 1)
    assert_equal(checks[0], _CHECK + NEW + " " + CONFIG)

    var refused = FakeSystemd.installed()
    refused.set_refusal(NEW, REFUSAL)
    var done = refused.run(Step.PREPARE, params(NEW, None))
    assert_failed(done, Reason.CONFIG_REFUSED)
    assert_true("staged release" in detail(done), String(done))

    var bare = FakeSystemd.installed()
    assert_ok(bare.run(Step.PREPARE, params_with(NEW, None, "")))
    assert_equal(len(_checks(bare)), 0)


def test_the_check_comes_before_the_mode_is_chosen() raises:
    """A cache-shape update the previous release refuses is refused whatever
    the capabilities say, even when both lists would otherwise give a
    restart.
    Catches: a check that runs after the mode is chosen and is skipped for
    a restart."""
    var fake = FakeSystemd.installed()
    fake.set_config(WITH_CACHE_SOCKET)
    fake.set_capabilities(OLD, List[String]())
    fake.set_refusal(OLD, REFUSAL)
    var done = fake.run(Step.PREPARE, params(NEW, OLD))
    assert_failed(done, Reason.CONFIG_REFUSED)
    assert_true(fake.record() == _idle_on_a())


def main() raises:
    test_prepare_refuses_a_configuration_the_previous_release_refuses()
    test_prepare_refuses_a_configuration_the_staged_release_refuses()
    test_prepare_asks_both_releases_to_check_the_configuration_and_goes_on()
    test_a_restart_mode_with_a_config_file_still_checks_both_releases()
    test_a_restart_mode_without_a_config_file_checks_nothing()
    test_a_check_that_cannot_be_run_is_host_failed()
    test_a_first_install_has_the_staged_release_check_the_configuration()
    test_the_check_comes_before_the_mode_is_chosen()
