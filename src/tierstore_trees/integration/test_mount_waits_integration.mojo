# =============================================================================
# test_mount_waits_integration.mojo: the stop of `tierstore mount`, SIGTERM and
# SIGINT as the kernel delivers them to a real process.
#
# The tests of tests/ drive the verb with fake waits; here the system's waits
# (mount_waits.SystemWaits) run in their own process, integration/
# mount_waits_probe.mojo, which says `ready` once its handler is installed. The
# test reads that line (the explicit event, with a cap that fails the test),
# sends the signal, and reads the probe to its end and its exit: the probe must
# have said `stopped` and exited 0. Nothing is timed, and nothing touches the
# host: no file, no socket, no mount.
#
# Not in `test_srcs` (the probe depends on this library): run it with
# `buck2 test //src/tierstore_trees:mount_waits_integration`, as the farm lane
# (.github/workflows/farm.yml) does after its build.
# =============================================================================

from std.testing import TestSuite, assert_equal, assert_true

from runtime_paths import data_path
from supervisor import ChildSpec, SIGINT, SIGTERM, Supervisor

comptime READY_CAP_MS = 120_000
"""How long the test waits for the probe's `ready` line before it fails."""


def _stop_with(sig: Int32) raises:
    """Start the probe, wait for its `ready`, send `sig`, and check it stopped."""
    var sup = Supervisor()
    var pid = sup.spawn(ChildSpec(data_path("probe/bin/mount_waits_probe")))
    assert_true(pid > 0, "the probe did not start: errno " + String(-pid))
    var fd = sup.stdout_fd()
    var said = String("")
    while not said.endswith("ready\n"):
        assert_equal(
            sup.wait_readable(fd, READY_CAP_MS),
            1,
            "the probe never said ready; it said: " + said,
        )
        var chunk = sup.read_blocking(fd)
        assert_true(not chunk.eof, "the probe ended before ready: " + said)
        said += chunk.text
    assert_equal(sup.signal(sig), 0)
    var rest = sup.drain_pipe(fd)
    var exit = sup.wait_exit()
    sup.close()
    assert_equal(rest, "stopped\n")
    assert_equal(Int(exit.exit_code), 0)


def test_a_sigterm_is_seen_as_a_stop_and_the_process_exits_0() raises:
    """SystemWaits sees a SIGTERM sent after its handler is installed as a
    stop, and the process ends by itself with status 0. Catches a stop signal
    that kills the process (status 143) or is never seen (`no stop`)."""
    _stop_with(SIGTERM)


def test_a_sigint_is_seen_as_a_stop_and_the_process_exits_0() raises:
    """The same for SIGINT, the other signal `tierstore mount` stops on.
    Catches a handler installed for SIGTERM alone."""
    _stop_with(SIGINT)


def main() raises:
    TestSuite.discover_tests[__functions_in_module()]().run()
