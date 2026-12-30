# =============================================================================
# run.mojo: a run of the shared-host measurement, both arms, and its report.
#
# `run_measurement` plans both arms first, so a run the CPUs cannot hold is
# refused before anything is measured, then runs `weight` and `reserved` one
# after the other, each in its own folder of `--scratch` with its own node,
# and writes `shared-host.json` and `shared-host.md` to `--out`.
# `main_with` is the program: its status is 0 for a report written, 2 for
# flags refused and 1 for a run that failed, with the reason on standard
# output. `shared_host_main` runs it on the CPUs this process may use and
# the monotonic clock; bin/shared_host.mojo only hands it the arguments.
# =============================================================================

from std.os import makedirs

from clock import Clock, MonotonicClock
from host_probe.cpu_topology import CpuTopology

from .flags import MeasureFlags, parse_flags
from .plan import reserved_plan, weight_plan
from .reads import measure_arm
from .report import ArmRun, Report, SharedHostRun, report_of

comptime JSON_FILE = "shared-host.json"
"""The report for a program, in `--out`."""
comptime MARKDOWN_FILE = "shared-host.md"
"""The report for the owner, in `--out`."""


def write_report(dir: String, report: Report) raises:
    """Writes `report`'s two files to `dir`, made if it is not there."""
    makedirs(dir, exist_ok=True)
    with open(String(dir, "/", JSON_FILE), "w") as f:
        f.write(report.json)
    with open(String(dir, "/", MARKDOWN_FILE), "w") as f:
        f.write(report.markdown)


def run_measurement[C: Clock & Copyable](flags: MeasureFlags, cpus: List[Int], clock: C) raises -> SharedHostRun:
    """Measures both arms on `cpus` with `clock` and writes the report to
    `flags.out` (the module header); answers the run."""
    var weight = weight_plan(cpus, flags.spinners_per_cpu, flags.nice)
    var reserved = reserved_plan(cpus, flags.reserve, flags.spinners_per_cpu, flags.nice)
    var arms = List[ArmRun]()
    arms.append(measure_arm(weight, flags, String(flags.scratch, "/weight"), clock))
    arms.append(measure_arm(reserved, flags, String(flags.scratch, "/reserved"), clock))
    var run = SharedHostRun(weight.job_cpus.copy(), flags.reads, flags.warmup, flags.clients, flags.tree_readers, arms^)
    write_report(flags.out, report_of(run))
    return run^


def main_with[C: Clock & Copyable](args: List[String], cpus: List[Int], clock: C) -> Int:
    """The program on `args` (without its name), `cpus` and `clock`; its exit
    status (the module header)."""
    var flags: MeasureFlags
    try:
        flags = parse_flags(args)
    except e:
        print(e)
        return 2
    try:
        _ = run_measurement(flags, cpus, clock)
    except e:
        print(e)
        return 1
    print(String("shared-host: wrote ", flags.out, "/", JSON_FILE, " and ", flags.out, "/", MARKDOWN_FILE))
    return 0


def shared_host_main(args: List[String]) -> Int:
    """The program on `args`, the CPUs this process may use and the monotonic
    clock."""
    return main_with(args, CpuTopology.detect().allowed_cpus(), MonotonicClock())
