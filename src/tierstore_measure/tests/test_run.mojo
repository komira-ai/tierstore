# =============================================================================
# test_run.mojo: a run of the shared-host measurement (tierstore_measure/
# run.mojo), small and on the manual clock: both arms read through the mount
# and the S3 front of a real node and write their report; flags refused and
# a run the CPUs cannot hold end with their own status and measure nothing.
#
# On the manual clock every latency is 0, so the report of a run is known
# byte for byte: what these tests check is what was read and counted, where,
# by how many spinners, never how long anything took.
# =============================================================================

from std.os.path import exists
from std.testing import assert_equal, assert_false

from clock import ManualClock
from host_probe.cpu_topology import CpuTopology
from tierstore_service.testing import scratch

from tierstore_measure import ArmRun, JSON_FILE, MARKDOWN_FILE, SharedHostRun, main_with, report_of


def _zeros(count: Int) -> List[UInt64]:
    return List[UInt64](length=count, fill=UInt64(0))


def _read(path: String) raises -> String:
    with open(path, "r") as f:
        return f.read()


def _args(*words: String) -> List[String]:
    var out = List[String]()
    for word in words:
        out.append(String(word))
    return out^


def test_a_run_measures_both_arms_and_writes_their_report() raises:
    """A run of three counted reads after one not counted, two clients and
    two readers, on up to three CPUs with one reserved, ends with status 0
    and writes the report of both arms: each read of the mount and of the
    front counted once, the weight arm on every CPU with a spinner each, the
    reserved arm with the last CPU tierstore's and a spinner on each other.
    Catches: an arm that does not run, a path whose reads are not counted or
    counted twice, warm-up reads counted, or a report of other CPUs than
    the arm ran on."""
    var allowed = CpuTopology.detect().allowed_cpus()
    if len(allowed) < 2:
        print(String("test_a_run_measures_both_arms_and_writes_their_report: skipped: the reserved arm needs 2 CPUs and this process may use ", len(allowed)))
        return
    var cpus = List[Int]()
    for i in range(min(3, len(allowed))):
        cpus.append(allowed[i])
    var out = scratch("t26-run-out")
    var work = scratch("t26-run-scratch")
    var args = _args(
        "--out", out, "--scratch", work, "--reads", "3", "--warmup", "1", "--clients", "2", "--tree-readers", "2",
        "--reserve", "1", "--nice", "19",
    )
    assert_equal(main_with(args, cpus, ManualClock()), 0)

    var mine = List[Int]()
    mine.append(cpus[len(cpus) - 1])
    var jobs = cpus.copy()
    _ = jobs.pop()
    var arms = List[ArmRun]()
    arms.append(ArmRun(String("weight"), cpus.copy(), cpus.copy(), len(cpus), 19, _zeros(3), _zeros(6)))
    arms.append(ArmRun(String("reserved"), mine^, jobs^, len(cpus) - 1, 19, _zeros(3), _zeros(6)))
    var report = report_of(SharedHostRun(cpus.copy(), 3, 1, 2, 2, arms^))
    assert_equal(_read(String(out, "/", JSON_FILE)), report.json)
    assert_equal(_read(String(out, "/", MARKDOWN_FILE)), report.markdown)


def test_flags_refused_end_with_status_2() raises:
    """A command line with an unknown flag ends with status 2.
    Catches: a refused command line that reads as a failed measurement."""
    var cpus = CpuTopology.detect().allowed_cpus()
    assert_equal(main_with(_args("--bogus", "1"), cpus, ManualClock()), 2)


def test_a_run_the_cpus_cannot_hold_ends_with_status_1_and_measures_nothing() raises:
    """A run on one CPU, which the reserved arm cannot leave to the jobs,
    ends with status 1 before either arm runs: no report, no node.
    Catches: a weight arm measured and reported alone when the reserved arm
    was never possible."""
    var one = List[Int]()
    one.append(CpuTopology.detect().allowed_cpus()[0])
    var out = scratch("t26-one-out")
    var work = scratch("t26-one-scratch")
    assert_equal(main_with(_args("--out", out, "--scratch", work, "--reserve", "1"), one, ManualClock()), 1)
    assert_false(exists(String(out, "/", JSON_FILE)))
    assert_false(exists(String(work, "/weight")))


def main() raises:
    test_a_run_measures_both_arms_and_writes_their_report()
    test_flags_refused_end_with_status_2()
    test_a_run_the_cpus_cannot_hold_ends_with_status_1_and_measures_nothing()
