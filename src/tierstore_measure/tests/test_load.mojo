# =============================================================================
# test_load.mojo: the spinners that keep the jobs' cores busy
# (tierstore_measure/load.mojo): every one ready before the start returns
# and joined by the stop, and one that cannot run where it is told failing
# the start by name.
# =============================================================================

from std.testing import assert_equal

from host_probe.cpu_topology import CpuTopology

from tierstore_measure import ArmPlan, Load


def test_the_load_starts_every_spinner_and_stops_them() raises:
    """A load of three spinners on the CPUs this process may use starts all
    three and its stop joins all three.
    Catches: a start that returns before the spinners are spinning, so the
    first reads run on idle cores, or a stop that leaves one spinning."""
    var cpus = CpuTopology.detect().allowed_cpus()
    var load = Load.start(ArmPlan(String("weight"), cpus.copy(), cpus.copy(), 3, 19))
    assert_equal(load.count(), 3)
    assert_equal(load^.stop(), 3)


def test_a_spinner_that_cannot_be_confined_fails_the_start_by_name() raises:
    """Spinners told to run on no CPU fail the start, saying why, once each
    has stopped.
    Catches: a reserved arm whose jobs spin on tierstore's cores because
    their confinement failed without a word."""
    var failure = String("taken")
    try:
        _ = Load.start(ArmPlan(String("reserved"), List[Int](), List[Int](), 2, 19))
    except e:
        failure = String(e)
    assert_equal(failure, "shared-host load: a spinner could not be confined to the CPUs of the jobs")


def main() raises:
    test_the_load_starts_every_spinner_and_stops_them()
    test_a_spinner_that_cannot_be_confined_fails_the_start_by_name()
