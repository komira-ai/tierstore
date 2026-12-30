# =============================================================================
# test_report.mojo: the report of the shared-host measurement on a fake run
# (tierstore_measure/report.mojo): both arms' latencies of both paths, byte
# for byte; the same run giving the same bytes; a run that lacks an arm, has
# one twice or of another name, or an arm with no sample of a path, refused
# by name; and the nearest-rank percentiles and the figures' spelling.
# =============================================================================

from std.testing import assert_equal, assert_raises

from tierstore_measure import (
    ArmRun,
    Latency,
    SharedHostRun,
    cpu_ranges,
    latency_of,
    micros,
    micros_change,
    nearest_rank,
    report_of,
)
from tierstore_measure.report import json_cpus


def _cpus(*ids: Int) -> List[Int]:
    var out = List[Int]()
    for id in ids:
        out.append(id)
    return out^


def _ns(*values: Int) -> List[UInt64]:
    var out = List[UInt64]()
    for v in values:
        out.append(UInt64(v))
    return out^


def _tens_down(count: Int) -> List[UInt64]:
    """10 * count, 10 * (count - 1), ..., 10: sorted only once reversed."""
    var out = List[UInt64]()
    for i in range(count, 0, -1):
        out.append(UInt64(10 * i))
    return out^


def _weight() -> ArmRun:
    return ArmRun(String("weight"), _cpus(0, 1, 2, 3), _cpus(0, 1, 2, 3), 4, 10, _ns(3000, 1000, 2000), _ns(10500))


def _reserved() -> ArmRun:
    return ArmRun(String("reserved"), _cpus(3, 2), _cpus(0, 1), 2, 10, _tens_down(100), _ns(7250, 7001))


def _run(var arms: List[ArmRun]) -> SharedHostRun:
    return SharedHostRun(_cpus(3, 1, 0, 2), 100, 10, 4, 2, arms^)


def _both() -> SharedHostRun:
    var arms = List[ArmRun]()
    arms.append(_weight())
    arms.append(_reserved())
    return _run(arms^)


def _refusal(run: SharedHostRun) -> String:
    try:
        _ = report_of(run)
        return String("taken")
    except e:
        return String(e)


def _json() -> String:
    """The JSON of `_both`."""
    var out = String('{"report":"shared-host","version":1,"cpus":[0,1,2,3],"reads":100,"warmup":10,"clients":4,"tree_readers":2,')
    out += '"arms":[{"arm":"weight","tierstore_cpus":[0,1,2,3],"job_cpus":[0,1,2,3],"spinners":4,"spinner_nice":10,'
    out += '"tree":{"n":3,"p50_ns":2000,"p99_ns":3000,"max_ns":3000},'
    out += '"object":{"n":1,"p50_ns":10500,"p99_ns":10500,"max_ns":10500}},'
    out += '{"arm":"reserved","tierstore_cpus":[2,3],"job_cpus":[0,1],"spinners":2,"spinner_nice":10,'
    out += '"tree":{"n":100,"p50_ns":500,"p99_ns":990,"max_ns":1000},'
    out += '"object":{"n":2,"p50_ns":7001,"p99_ns":7250,"max_ns":7250}}]}\n'
    return out^


def _markdown() -> String:
    """The markdown of `_both`."""
    var out = String("# tierstore read latency with every core busy\n\n")
    out += "The farm measurement of docs/design/mojo-tierstore.md, section 3.5 (step T26). A read's latency runs from its"
    out += " request being sent to its whole answer being read; percentiles are nearest-rank, in microseconds.\n\n"
    out += "CPUs: 4 (0-3). Each client counts 100 reads, after 10 it does not count. The mount: one client keeping 4"
    out += " reads in flight on one connection of 2 readers. The S3 front: 4 clients, a connection for each GET.\n\n"
    out += "| arm | tierstore CPUs | job CPUs | spinners | spinner nice | path | reads | p50 µs | p99 µs | max µs |\n"
    out += "|---|---|---|---|---|---|---|---|---|---|\n"
    out += "| weight | 0-3 | 0-3 | 4 | 10 | tree | 3 | 2.000 | 3.000 | 3.000 |\n"
    out += "| weight | 0-3 | 0-3 | 4 | 10 | object | 1 | 10.500 | 10.500 | 10.500 |\n"
    out += "| reserved | 2-3 | 0-1 | 2 | 10 | tree | 100 | 0.500 | 0.990 | 1.000 |\n"
    out += "| reserved | 2-3 | 0-1 | 2 | 10 | object | 2 | 7.001 | 7.250 | 7.250 |\n"
    out += "\n| path | p99 µs, weight only | p99 µs, reserved cores | reserved minus weight |\n"
    out += "|---|---|---|---|\n"
    out += "| tree | 3.000 | 0.990 | -2.010 |\n"
    out += "| object | 10.500 | 7.250 | -3.250 |\n"
    out += "\nThe owner compares these p99s with the bound of open question 11 (docs/design/mojo-tierstore.md,"
    out += " section 8). This report gives no verdict.\n"
    return out^


def test_a_report_gives_both_latencies_of_both_paths_byte_for_byte() raises:
    """A run of both arms is reported with the p50, p99 and largest latency
    of each path of each arm, and the change of each p99 from the weight
    only to reserved cores, in exactly these bytes.
    Catches: an arm or a path left out of the report, a percentile taken
    from unsorted samples or of another rank, nanoseconds spelled as
    microseconds the wrong way, or a change of the format that the reader of
    shared-host.json was not told of."""
    var report = report_of(_both())
    assert_equal(report.json, _json())
    assert_equal(report.markdown, _markdown())


def test_the_same_run_gives_the_same_bytes_in_any_order() raises:
    """Two reports of one run are the same bytes, and so is the report of the
    run with its arms and its samples in another order.
    Catches: a report that depends on the order its arms or samples came in,
    or on anything outside the run."""
    var first = report_of(_both())
    var second = report_of(_both())
    assert_equal(first.json, second.json)
    assert_equal(first.markdown, second.markdown)
    var arms = List[ArmRun]()
    var reserved = _reserved()
    reserved.object_ns = _ns(7001, 7250)
    arms.append(reserved^)
    var weight = _weight()
    weight.tree_ns = _ns(2000, 3000, 1000)
    arms.append(weight^)
    var turned = report_of(_run(arms^))
    assert_equal(turned.json, first.json)
    assert_equal(turned.markdown, first.markdown)


def test_a_run_without_an_arm_is_refused_by_name() raises:
    """A run without the reserved arm, or without the weight arm, or with no
    arm, is refused with the name of the arm it lacks.
    Catches: a report written with one latency only, which the owner would
    read as a comparison."""
    var only_weight = List[ArmRun]()
    only_weight.append(_weight())
    assert_equal(_refusal(_run(only_weight^)), "shared-host report: the run has no arm `reserved`")
    var only_reserved = List[ArmRun]()
    only_reserved.append(_reserved())
    assert_equal(_refusal(_run(only_reserved^)), "shared-host report: the run has no arm `weight`")
    assert_equal(_refusal(_run(List[ArmRun]())), "shared-host report: the run has no arm `weight`")


def test_an_arm_twice_is_refused_by_name() raises:
    """A run with the weight arm twice is refused, naming it.
    Catches: one of two runs of an arm reported and the other dropped."""
    var arms = List[ArmRun]()
    arms.append(_weight())
    arms.append(_reserved())
    arms.append(_weight())
    assert_equal(_refusal(_run(arms^)), "shared-host report: the run has the arm `weight` twice")


def test_an_arm_of_another_name_is_refused_by_name() raises:
    """A run with an arm that is neither `weight` nor `reserved` is refused,
    naming it.
    Catches: an arm measured under a name the reader does not know, left
    out of the report without a word."""
    var arms = List[ArmRun]()
    arms.append(_weight())
    arms.append(_reserved())
    var other = _weight()
    other.arm = String("pinned")
    arms.append(other^)
    assert_equal(
        _refusal(_run(arms^)),
        "shared-host report: the run has an arm `pinned`, which is neither `weight` nor `reserved`",
    )


def test_an_arm_with_no_sample_of_a_path_is_refused_by_name() raises:
    """An arm with no read of the mount, or none of the S3 front, is refused,
    naming the arm and the path.
    Catches: a path that measured nothing reported as a latency of 0."""
    var arms = List[ArmRun]()
    var weight = _weight()
    weight.tree_ns = List[UInt64]()
    arms.append(weight^)
    arms.append(_reserved())
    assert_equal(_refusal(_run(arms^)), "shared-host report: the arm `weight` has no sample of `tree`")
    var others = List[ArmRun]()
    others.append(_weight())
    var reserved = _reserved()
    reserved.object_ns = List[UInt64]()
    others.append(reserved^)
    assert_equal(_refusal(_run(others^)), "shared-host report: the arm `reserved` has no sample of `object`")


def test_percentiles_are_nearest_rank() raises:
    """The q-percentile of n sorted samples is the one of rank ceil(q * n /
    100): of 1 to 100, p50 is 50 and p99 is 99; of 1 to 101, p99 is 100; of
    1000 samples, p99 is the 990th; of one sample, every percentile is it.
    No sample at all is refused.
    Catches: an interpolated or off-by-one percentile, or a p99 of a few
    reads that is not their largest."""
    var hundred = List[UInt64]()
    for i in range(1, 101):
        hundred.append(UInt64(i))
    assert_equal(nearest_rank(hundred, 50), 50)
    assert_equal(nearest_rank(hundred, 99), 99)
    assert_equal(nearest_rank(hundred, 100), 100)
    hundred.append(101)
    assert_equal(nearest_rank(hundred, 99), 100)
    var thousand = List[UInt64]()
    for i in range(1, 1001):
        thousand.append(UInt64(i))
    assert_equal(nearest_rank(thousand, 99), 990)
    assert_equal(nearest_rank(_ns(7), 1), 7)
    assert_equal(nearest_rank(_ns(7), 99), 7)
    assert_equal(latency_of(_ns(30, 10, 20)), Latency(3, 20, 30, 30))
    with assert_raises(contains="shared-host report: no sample to take a percentile of"):
        _ = latency_of(List[UInt64]())


def test_figures_are_spelled_one_way() raises:
    """Nanoseconds are written as microseconds with three decimals, a change
    with its sign, and a CPU set as the kernel lists one, ascending.
    Catches: a figure that loses its leading zeros (0.05 for 0.050), a change
    with no sign, or CPUs written in the order they came in."""
    assert_equal(micros(0), "0.000")
    assert_equal(micros(1), "0.001")
    assert_equal(micros(999), "0.999")
    assert_equal(micros(1000), "1.000")
    assert_equal(micros(1234567), "1234.567")
    assert_equal(micros_change(5, 5), "+0.000")
    assert_equal(micros_change(1000, 2500), "+1.500")
    assert_equal(micros_change(2500, 1000), "-1.500")
    assert_equal(cpu_ranges(List[Int]()), "none")
    assert_equal(cpu_ranges(_cpus(5)), "5")
    assert_equal(cpu_ranges(_cpus(9, 3, 0, 1, 2, 6, 8)), "0-3,6,8-9")
    assert_equal(cpu_ranges(_cpus(4, 2)), "2,4")
    assert_equal(json_cpus(_cpus(9, 0, 4)), "[0,4,9]")
    assert_equal(json_cpus(List[Int]()), "[]")


def main() raises:
    test_a_report_gives_both_latencies_of_both_paths_byte_for_byte()
    test_the_same_run_gives_the_same_bytes_in_any_order()
    test_a_run_without_an_arm_is_refused_by_name()
    test_an_arm_twice_is_refused_by_name()
    test_an_arm_of_another_name_is_refused_by_name()
    test_an_arm_with_no_sample_of_a_path_is_refused_by_name()
    test_percentiles_are_nearest_rank()
    test_figures_are_spelled_one_way()
