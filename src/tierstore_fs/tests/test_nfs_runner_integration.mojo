# =============================================================================
# test_nfs_runner_integration.mojo: the system's runner of the mount's
# commands, komira's `supervisor` (the Rust release's crates/tierstore/src/
# server/treefs/nfs/mount_tests.rs, `the_system_runner_runs_a_program_and_
# reports_what_it_said` and `the_system_runner_kills_a_command_that_outlives_
# its_limit`). It starts `/bin/sh` and `/bin/sleep` of the machine the tests
# run on, as the system's runner does.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fs.nfs_mount import SystemRunner


def test_the_system_runner_runs_a_program_and_reports_what_it_said() raises:
    """`sh -c 'echo out; echo err >&2'` succeeds with `out` on stdout and
    `err` on stderr; `exit 3` fails and was not killed; a program that is not
    there, and no program at all, cannot be run. Catches: a mount refused
    that the front takes for a mount made, or the words of a refusal
    lost."""
    var runner = SystemRunner()
    var ran = runner.run([String("/bin/sh"), String("-c"), String("echo out; echo err >&2")], 10_000)
    assert_true(ran.success)
    assert_true(not ran.timed_out)
    assert_equal(ran.stdout, "out\n")
    assert_equal(ran.stderr, "err\n")
    var failed = runner.run([String("/bin/sh"), String("-c"), String("exit 3")], 10_000)
    assert_true(not failed.success)
    assert_true(not failed.timed_out)
    var missing = False
    try:
        _ = runner.run([String("/nonexistent/program")], 10_000)
    except:
        missing = True
    assert_true(missing, "a program that is not there cannot be run")
    var nothing = False
    try:
        _ = runner.run(List[String](), 10_000)
    except e:
        nothing = True
        assert_equal(String(e), "no program to run")
    assert_true(nothing)


def test_the_system_runner_kills_a_command_that_outlives_its_limit() raises:
    """`sleep 3600` run with a limit of 50 ms comes back killed, not a
    success. Catches: a hung `umount` that holds a stop for ever."""
    var runner = SystemRunner()
    var ran = runner.run([String("/bin/sleep"), String("3600")], 50)
    assert_true(ran.timed_out)
    assert_true(not ran.success)


def main() raises:
    test_the_system_runner_runs_a_program_and_reports_what_it_said()
    test_the_system_runner_kills_a_command_that_outlives_its_limit()
