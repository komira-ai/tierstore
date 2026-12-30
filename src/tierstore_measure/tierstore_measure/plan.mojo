# =============================================================================
# plan.mojo: where each arm of the shared-host measurement runs (docs/design/
# mojo-tierstore.md, section 3.5).
#
# A cache node gives tierstore a weight, not cores: `CPUWeight=1000` on its
# unit beside `jobscheduler.slice` at the default 100. A build action cannot
# set a cgroup's weight; it can set a thread's nice value, which is a weight
# too (the scheduler's weight of nice 0 is 1024, of nice 10 is 110, about a
# tenth). So the jobs are spinner threads at a raised nice value (`--nice`,
# default 10), and tierstore's threads keep nice 0.
#
#   weight     tierstore runs on every CPU; the spinners, one per CPU (times
#              `--spinners-per-cpu`), run on every CPU too.
#   reserved   the last `--reserve` CPUs (default 2) are tierstore's alone;
#              the spinners run on the others, one per CPU, at the same nice
#              value: option 3 of 3.5, cores and the weight.
#
# The clients that read, standing in for a job's threads, run where the jobs
# run, at nice 0. A plan is only numbers; `run.mojo` applies it.
# =============================================================================

from .report import RESERVED, WEIGHT

comptime _WHO = "shared-host plan: "


@fieldwise_init
struct ArmPlan(Copyable, Movable):
    """Where one arm runs: tierstore's CPUs, the jobs' CPUs (the spinners'
    and the clients'), how many spinners, and their nice value."""

    var arm: String
    var tierstore_cpus: List[Int]
    var job_cpus: List[Int]
    var spinners: Int
    var spinner_nice: Int


def _ascending(cpus: List[Int]) raises -> List[Int]:
    if len(cpus) == 0:
        raise Error(String(_WHO, "the process may use no CPU"))
    var out = cpus.copy()
    sort(out)
    for i in range(1, len(out)):
        if out[i] == out[i - 1]:
            raise Error(String(_WHO, "the CPU ", out[i], " is listed twice"))
    return out^


def weight_plan(cpus: List[Int], spinners_per_cpu: Int, nice: Int) raises -> ArmPlan:
    """The `weight` arm on `cpus`: tierstore and the jobs on every CPU, with
    `spinners_per_cpu` spinners per CPU at `nice`."""
    var all = _ascending(cpus)
    var spinners = len(all) * spinners_per_cpu
    return ArmPlan(String(WEIGHT), all.copy(), all^, spinners, nice)


def reserved_plan(cpus: List[Int], reserve: Int, spinners_per_cpu: Int, nice: Int) raises -> ArmPlan:
    """The `reserved` arm on `cpus`: the last `reserve` CPUs tierstore's, the
    others the jobs', with `spinners_per_cpu` spinners per CPU of the jobs at
    `nice`. Raises when that leaves the jobs no CPU."""
    var all = _ascending(cpus)
    if reserve < 1:
        raise Error(String(_WHO, "the reserved arm reserves ", reserve, " CPUs; it needs at least 1"))
    if reserve >= len(all):
        raise Error(
            String(_WHO, "the reserved arm reserves ", reserve, " of ", len(all), " CPUs and leaves the jobs none")
        )
    var jobs = List[Int]()
    var mine = List[Int]()
    for i in range(len(all)):
        if i < len(all) - reserve:
            jobs.append(all[i])
        else:
            mine.append(all[i])
    var spinners = len(jobs) * spinners_per_cpu
    return ArmPlan(String(RESERVED), mine^, jobs^, spinners, nice)
