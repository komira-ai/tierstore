# =============================================================================
# test_tasks.mojo: the task and the job of the node's runtime (tasks.mojo):
# the least the runtime takes, run by hand.
# =============================================================================

from std.testing import assert_equal

from async_rt.work_stealing.step_io import StepIo
from async_rt.work_stealing.task_cell import TASK_STEP_DONE

from tierstore_node import NodeJob, NodeTask


def test_the_nodes_task_ends_at_its_first_step() raises:
    """One step of the node's task is done at once, and leaves the whole
    budget of the step. Catches: a task that parks or yields, which would
    keep a worker of an idle node busy."""
    var task = NodeTask()
    var io = StepIo()
    var before = io.budget()
    var step = task.step(io)
    assert_equal(Int(step.kind()), Int(TASK_STEP_DONE))
    assert_equal(io.budget(), before)


def test_the_nodes_job_answers_zero_at_once() raises:
    """The node's I/O job runs to 0 with no work. Catches: a job that blocks
    the lane's thread, or answers something the runtime would read as a
    failure."""
    var job = NodeJob()
    assert_equal(job.run(), 0)


def main() raises:
    test_the_nodes_task_ends_at_its_first_step()
    test_the_nodes_job_answers_zero_at_once()
