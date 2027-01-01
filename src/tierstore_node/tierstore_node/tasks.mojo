# =============================================================================
# tasks.mojo: the task and the job types of a serving node's runtime.
#
# tierstore_service's `Service[T, J]` starts komira's work-stealing runtime
# for tasks of type `T` and the jobs of its I/O lane of type `J`. The node of
# this step runs no request on the runtime: the S3 front serves its sockets
# from threads of its own (tierstore_front), the mount from its readers
# (tierstore_fs), the provider from its thread (tierstore_trees), and the
# fills from the fill's threads (tierstore_fill). So the node's task and job
# are the least that the runtime takes: a task that ends at its first step and
# a job that answers at once. Nothing submits either; the runtime's workers
# park, and its lane's threads wait, as section 3.5 of
# docs/design/mojo-tierstore.md asks of an idle node.
# =============================================================================

from async_rt.work_stealing.blocking_pool import BlockingJob
from async_rt.work_stealing.step_io import StepIo
from async_rt.work_stealing.task_cell import StealableTask, TaskStep


struct NodeTask(StealableTask):
    """A task of the node's runtime: it ends at its first step, with 0."""

    comptime Output = Int

    def __init__(out self):
        pass

    def step(mut self, mut io: StepIo) -> TaskStep[Int]:
        return TaskStep[Int].done(0)


struct NodeJob(BlockingJob):
    """A job of the node's I/O lane: it answers 0 at once."""

    comptime Output = Int

    def __init__(out self):
        pass

    def run(mut self) -> Int:
        return 0
