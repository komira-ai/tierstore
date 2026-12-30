# =============================================================================
# test_plan.mojo: where each arm runs (tierstore_measure/plan.mojo): the
# weight arm on every CPU, the reserved arm with the last CPUs tierstore's
# alone, and the CPU sets an arm cannot run on refused by name.
# =============================================================================

from std.testing import assert_equal

from tierstore_measure import ArmPlan, reserved_plan, weight_plan


def _cpus(*ids: Int) -> List[Int]:
    var out = List[Int]()
    for id in ids:
        out.append(id)
    return out^


def _text(cpus: List[Int]) -> String:
    """`cpus` in their order, comma-separated."""
    var out = String()
    for i in range(len(cpus)):
        if i > 0:
            out += ","
        out += String(cpus[i])
    return out^


def _refusal_of_reserved(cpus: List[Int], reserve: Int) -> String:
    try:
        _ = reserved_plan(cpus, reserve, 1, 10)
        return String("taken")
    except e:
        return String(e)


def _refusal_of_weight(cpus: List[Int]) -> String:
    try:
        _ = weight_plan(cpus, 1, 10)
        return String("taken")
    except e:
        return String(e)


def test_the_weight_arm_runs_tierstore_and_the_jobs_on_every_cpu() raises:
    """The weight arm gives tierstore and the jobs every CPU, ascending, with
    the spinners per CPU times the CPUs at the nice value asked for.
    Catches: a weight arm that reserves a core after all, or fewer spinners
    than cores, which leaves a core idle for tierstore."""
    var plan = weight_plan(_cpus(3, 1, 0, 2), 2, 10)
    assert_equal(plan.arm, "weight")
    assert_equal(_text(plan.tierstore_cpus), "0,1,2,3")
    assert_equal(_text(plan.job_cpus), "0,1,2,3")
    assert_equal(plan.spinners, 8)
    assert_equal(plan.spinner_nice, 10)


def test_the_reserved_arm_keeps_the_last_cpus_for_tierstore() raises:
    """The reserved arm gives tierstore the last CPUs and the jobs the rest,
    with one spinner per CPU of the jobs, also when the CPUs are not
    contiguous.
    Catches: a reserved core the jobs still spin on, or a spinner too many
    that lands on tierstore's cores."""
    var plan = reserved_plan(_cpus(0, 1, 2, 3, 4, 5, 6, 7), 2, 1, 10)
    assert_equal(plan.arm, "reserved")
    assert_equal(_text(plan.tierstore_cpus), "6,7")
    assert_equal(_text(plan.job_cpus), "0,1,2,3,4,5")
    assert_equal(plan.spinners, 6)
    assert_equal(plan.spinner_nice, 10)
    var gaps = reserved_plan(_cpus(9, 0, 4, 2), 1, 3, 19)
    assert_equal(_text(gaps.tierstore_cpus), "9")
    assert_equal(_text(gaps.job_cpus), "0,2,4")
    assert_equal(gaps.spinners, 9)
    assert_equal(gaps.spinner_nice, 19)


def test_cpus_an_arm_cannot_run_on_are_refused_by_name() raises:
    """No CPU, a CPU listed twice, a reservation of all the CPUs or of none
    is refused, saying which.
    Catches: a reserved arm that leaves the jobs nothing, measured as if the
    host were shared, or a spinner count doubled by a repeated CPU."""
    assert_equal(
        _refusal_of_reserved(_cpus(0, 1), 2),
        "shared-host plan: the reserved arm reserves 2 of 2 CPUs and leaves the jobs none",
    )
    assert_equal(
        _refusal_of_reserved(_cpus(0, 1), 5),
        "shared-host plan: the reserved arm reserves 5 of 2 CPUs and leaves the jobs none",
    )
    assert_equal(
        _refusal_of_reserved(_cpus(0, 1), 0), "shared-host plan: the reserved arm reserves 0 CPUs; it needs at least 1"
    )
    assert_equal(_refusal_of_reserved(List[Int](), 2), "shared-host plan: the process may use no CPU")
    assert_equal(_refusal_of_weight(List[Int]()), "shared-host plan: the process may use no CPU")
    assert_equal(_refusal_of_weight(_cpus(0, 3, 1, 3)), "shared-host plan: the CPU 3 is listed twice")


def main() raises:
    test_the_weight_arm_runs_tierstore_and_the_jobs_on_every_cpu()
    test_the_reserved_arm_keeps_the_last_cpus_for_tierstore()
    test_cpus_an_arm_cannot_run_on_are_refused_by_name()
