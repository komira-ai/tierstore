# =============================================================================
# report.mojo: the report of the shared-host measurement (docs/design/
# mojo-tierstore.md, section 3.5 and step T26 of 6.2): tierstore's read
# latency with every core busy, with the weight only and with reserved cores.
#
# A run is two arms, `weight` and `reserved`, each with the latency of every
# read through the mount (`tree`) and through the S3 front (`object`), in
# nanoseconds. `report_of` checks that the run has each arm once and each arm
# a sample of each path, and refuses it by name otherwise. It writes two
# texts: `shared-host.json`, for a program, and `shared-host.md`, for the
# owner, who compares the p99s with the bound of open question 11. The
# report gives no verdict.
#
# Every figure is an integer (nanoseconds, written in microseconds with three
# decimals in the markdown), the arms are written in one order whatever the
# run's order, and nothing else enters the texts: the same run gives the same
# bytes. The quantiles are nearest-rank, as crates/tierstore-measure's: the
# q-quantile of n sorted samples is the one of rank ceil(q * n).
# =============================================================================

from std.collections import Optional

comptime WEIGHT = "weight"
"""The arm with today's CPU share: a weight on every core, no core reserved."""
comptime RESERVED = "reserved"
"""The arm with cores reserved for tierstore, which the jobs do not run on."""
comptime TREE = "tree"
"""Reads of a placed tree's file through the mount's adapter."""
comptime OBJECT = "object"
"""GETs of an object through the S3 front."""

comptime REPORT_VERSION = 1
"""The version of `shared-host.json`'s shape."""

comptime _WHO = "shared-host report: "


@fieldwise_init
struct Latency(Equatable, ImplicitlyCopyable, Movable, Writable):
    """The latency of the reads of one path of one arm: how many, and the
    nearest-rank median, 99th percentile and largest, in nanoseconds."""

    var n: Int
    var p50_ns: UInt64
    var p99_ns: UInt64
    var max_ns: UInt64

    def __eq__(self, other: Latency) -> Bool:
        return (
            self.n == other.n
            and self.p50_ns == other.p50_ns
            and self.p99_ns == other.p99_ns
            and self.max_ns == other.max_ns
        )

    def __ne__(self, other: Latency) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(
            '{"n":', self.n, ',"p50_ns":', self.p50_ns, ',"p99_ns":', self.p99_ns, ',"max_ns":', self.max_ns, "}"
        )


def nearest_rank(sorted: List[UInt64], percent: Int) -> UInt64:
    """The nearest-rank `percent` percentile (1 to 100) of `sorted`, which is
    sorted ascending and not empty: the sample of rank ceil(percent * n /
    100)."""
    var n = len(sorted)
    var rank = (n * percent + 99) // 100
    if rank < 1:
        rank = 1
    if rank > n:
        rank = n
    return sorted[rank - 1]


def latency_of(samples: List[UInt64]) raises -> Latency:
    """The latency of `samples`, in any order; raises when there is none."""
    if len(samples) == 0:
        raise Error(String(_WHO, "no sample to take a percentile of"))
    var sorted = samples.copy()
    sort(sorted)
    return Latency(len(sorted), nearest_rank(sorted, 50), nearest_rank(sorted, 99), sorted[len(sorted) - 1])


@fieldwise_init
struct ArmRun(Copyable, Movable):
    """One arm as it ran: where tierstore and the jobs ran, the spinners that
    kept the jobs' cores busy and their nice value, and the latency of every
    read counted, per path, in nanoseconds."""

    var arm: String
    var tierstore_cpus: List[Int]
    var job_cpus: List[Int]
    var spinners: Int
    var spinner_nice: Int
    var tree_ns: List[UInt64]
    var object_ns: List[UInt64]


@fieldwise_init
struct SharedHostRun(Copyable, Movable):
    """A run of the measurement: the CPUs the process could use, the reads
    each client counted after its warm-up, the clients of each path, the
    readers of the mount's connection, and its arms."""

    var cpus: List[Int]
    var reads: Int
    var warmup: Int
    var clients: Int
    var tree_readers: Int
    var arms: List[ArmRun]


@fieldwise_init
struct Report(Copyable, Movable):
    """The two texts of a report: `shared-host.json` and `shared-host.md`."""

    var json: String
    var markdown: String


@fieldwise_init
struct _Arm(Copyable, Movable):
    var run: ArmRun
    var tree: Latency
    var object: Latency


def _arm_index(run: SharedHostRun, name: String) raises -> Int:
    var found = -1
    for i in range(len(run.arms)):
        if run.arms[i].arm == name:
            if found >= 0:
                raise Error(String(_WHO, "the run has the arm `", name, "` twice"))
            found = i
    if found < 0:
        raise Error(String(_WHO, "the run has no arm `", name, "`"))
    return found


def _arm_of(run: SharedHostRun, name: String) raises -> _Arm:
    var arm = run.arms[_arm_index(run, name)].copy()
    if len(arm.tree_ns) == 0:
        raise Error(String(_WHO, "the arm `", name, "` has no sample of `", TREE, "`"))
    if len(arm.object_ns) == 0:
        raise Error(String(_WHO, "the arm `", name, "` has no sample of `", OBJECT, "`"))
    var tree = latency_of(arm.tree_ns)
    var object = latency_of(arm.object_ns)
    return _Arm(arm^, tree, object)


def _checked_names(run: SharedHostRun) raises:
    for i in range(len(run.arms)):
        var name = run.arms[i].arm
        if name != WEIGHT and name != RESERVED:
            raise Error(
                String(_WHO, "the run has an arm `", name, "`, which is neither `", WEIGHT, "` nor `", RESERVED, "`")
            )


def _sorted(cpus: List[Int]) -> List[Int]:
    var out = cpus.copy()
    sort(out)
    return out^


def json_cpus(cpus: List[Int]) -> String:
    """`cpus`, ascending, as a JSON array: `[0,1,5]`."""
    var sorted = _sorted(cpus)
    var out = String("[")
    for i in range(len(sorted)):
        if i > 0:
            out += ","
        out += String(sorted[i])
    return out + "]"


def cpu_ranges(cpus: List[Int]) -> String:
    """`cpus`, ascending, as the kernel lists a CPU set: `0-3,6,8-9`; `none`
    when there is none."""
    var sorted = _sorted(cpus)
    if len(sorted) == 0:
        return String("none")
    var out = String()
    var start = sorted[0]
    var last = sorted[0]
    for i in range(1, len(sorted) + 1):
        if i < len(sorted) and sorted[i] <= last + 1:
            last = sorted[i]
            continue
        if out.byte_length() > 0:
            out += ","
        out += String(start) if start == last else String(start, "-", last)
        if i < len(sorted):
            start = sorted[i]
            last = sorted[i]
    return out^


def micros(ns: UInt64) -> String:
    """`ns` nanoseconds in microseconds, with three decimals: `1234.005`."""
    var frac = String(ns % 1000)
    while frac.byte_length() < 3:
        frac = String("0", frac)
    return String(ns // 1000, ".", frac)


def micros_change(from_ns: UInt64, to_ns: UInt64) -> String:
    """The change from `from_ns` to `to_ns` in microseconds, signed:
    `+1.500`, `-0.250`, `+0.000`."""
    if to_ns >= from_ns:
        return String("+", micros(to_ns - from_ns))
    return String("-", micros(from_ns - to_ns))


def _json_arm(arm: _Arm) -> String:
    return String(
        '{"arm":"',
        arm.run.arm,
        '","tierstore_cpus":',
        json_cpus(arm.run.tierstore_cpus),
        ',"job_cpus":',
        json_cpus(arm.run.job_cpus),
        ',"spinners":',
        arm.run.spinners,
        ',"spinner_nice":',
        arm.run.spinner_nice,
        ',"tree":',
        arm.tree,
        ',"object":',
        arm.object,
        "}",
    )


def _row(arm: _Arm, path: String, latency: Latency) -> String:
    return String(
        "| ",
        arm.run.arm,
        " | ",
        cpu_ranges(arm.run.tierstore_cpus),
        " | ",
        cpu_ranges(arm.run.job_cpus),
        " | ",
        arm.run.spinners,
        " | ",
        arm.run.spinner_nice,
        " | ",
        path,
        " | ",
        latency.n,
        " | ",
        micros(latency.p50_ns),
        " | ",
        micros(latency.p99_ns),
        " | ",
        micros(latency.max_ns),
        " |\n",
    )


def _change_row(path: String, weight: Latency, reserved: Latency) -> String:
    return String(
        "| ",
        path,
        " | ",
        micros(weight.p99_ns),
        " | ",
        micros(reserved.p99_ns),
        " | ",
        micros_change(weight.p99_ns, reserved.p99_ns),
        " |\n",
    )


def report_of(run: SharedHostRun) raises -> Report:
    """The report of `run` (the module header). Raises, naming what is
    wrong, when `run` has an arm that is neither `weight` nor `reserved`,
    lacks either arm or has one twice, or has an arm with no sample of a
    path."""
    _checked_names(run)
    var weight = _arm_of(run, WEIGHT)
    var reserved = _arm_of(run, RESERVED)
    var json = String(
        '{"report":"shared-host","version":',
        REPORT_VERSION,
        ',"cpus":',
        json_cpus(run.cpus),
        ',"reads":',
        run.reads,
        ',"warmup":',
        run.warmup,
        ',"clients":',
        run.clients,
        ',"tree_readers":',
        run.tree_readers,
        ',"arms":[',
        _json_arm(weight),
        ",",
        _json_arm(reserved),
        "]}\n",
    )
    var md = String("# tierstore read latency with every core busy\n\n")
    md += String(
        "The farm measurement of docs/design/mojo-tierstore.md, section 3.5 (step T26). A read's latency runs from its",
        " request being sent to its whole answer being read; percentiles are nearest-rank, in microseconds.\n\n",
    )
    md += String(
        "CPUs: ",
        len(run.cpus),
        " (",
        cpu_ranges(run.cpus),
        "). Each client counts ",
        run.reads,
        " reads, after ",
        run.warmup,
        " it does not count. The mount: one client keeping ",
        run.clients,
        " reads in flight on one connection of ",
        run.tree_readers,
        " readers. The S3 front: ",
        run.clients,
        " clients, a connection for each GET.\n\n",
    )
    md += "| arm | tierstore CPUs | job CPUs | spinners | spinner nice | path | reads | p50 µs | p99 µs | max µs |\n"
    md += "|---|---|---|---|---|---|---|---|---|---|\n"
    md += _row(weight, TREE, weight.tree)
    md += _row(weight, OBJECT, weight.object)
    md += _row(reserved, TREE, reserved.tree)
    md += _row(reserved, OBJECT, reserved.object)
    md += "\n| path | p99 µs, weight only | p99 µs, reserved cores | reserved minus weight |\n"
    md += "|---|---|---|---|\n"
    md += _change_row(TREE, weight.tree, reserved.tree)
    md += _change_row(OBJECT, weight.object, reserved.object)
    md += String(
        "\nThe owner compares these p99s with the bound of open question 11 (docs/design/mojo-tierstore.md,",
        " section 8). This report gives no verdict.\n",
    )
    return Report(json^, md^)
