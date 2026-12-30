# =============================================================================
# group_commit.mojo: the group commit of the lanes (the Rust release's
# crates/tierstore/src/server/outbox/commit.rs; docs/design/ack-levels.md
# 6.2): no timer; one round at a time, which syncs every lane file written
# since the round before (one `fdatasync` per file); a record written while a
# round runs is in the next one. The writer of a `disk` record waits for the
# round that covers it.
#
# A sync that fails fails every writer of its round, and every later wait and
# record: after a failed `fdatasync` the kernel may have dropped the file's
# dirty pages, so the device is not trusted again until the process restarts.
# Every file of the round is synced even after one fails, and the files whose
# sync failed are kept (`failed_files`): the outbox reads their records back.
#
# What differs from the Rust release is who runs a round. Rust blocks threads:
# the first writer to find no round running runs the next one on its own
# thread (syncing the files on threads of their own), and the others wait on a
# condition variable. Here one owner drives the commit and nothing blocks:
#
#   - `wait` runs the rounds a round number needs itself, one after another,
#     each syncing its files one after the other, when no round is open; the
#     answer is then that the round is done, or raises the failure.
#   - A round the owner opened with `begin_round` (it syncs the files it was
#     handed on its own, then closes the round with `end_round`) is a round
#     running: `wait` and `sync_written` do not run another, they answer that
#     the round is not done (False) and count the caller in `waiting`; the
#     count is cleared when the round ends, and the owner asks again.
# =============================================================================

from .lane_error import LaneError
from .lane_files import LaneFiles, LaneName


struct CommitRound(Comparable, Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The round of the group commit that makes a record's lane file durable:
    the record's writer waits for it (`GroupCommit.wait`)."""

    var value: UInt64

    def __init__(out self, value: UInt64):
        self.value = value

    def __eq__(self, other: CommitRound) -> Bool:
        return self.value == other.value

    def __ne__(self, other: CommitRound) -> Bool:
        return self.value != other.value

    def __lt__(self, other: CommitRound) -> Bool:
        return self.value < other.value

    def __le__(self, other: CommitRound) -> Bool:
        return self.value <= other.value

    def __gt__(self, other: CommitRound) -> Bool:
        return self.value > other.value

    def __ge__(self, other: CommitRound) -> Bool:
        return self.value >= other.value

    def write_to[W: Writer](self, mut writer: W):
        """`CommitRound(<n>)`."""
        writer.write("CommitRound(", self.value, ")")


@fieldwise_init
struct CommitRoundFailure(Copyable, Movable):
    """A file of a round whose sync failed, and why."""

    var file: LaneName
    var cause: String


@fieldwise_init
struct _Failure(Copyable, Movable):
    """The first round whose sync failed."""

    # The round.
    var round: UInt64
    # The first file whose sync failed, and why.
    var file: LaneName
    var cause: String
    # Every file of the round whose sync failed.
    var files: List[LaneName]

    def error(self) -> LaneError:
        return LaneError.sync_failed(self.file, self.cause)


struct GroupCommit(Movable):
    """The group commit of one outbox's lanes."""

    # The files written since the last round started, in order of name: at
    # most every lane file there is.
    var _dirty: List[LaneName]
    var _running: Bool
    # The rounds started and finished; they finish in order.
    var _started: UInt64
    var _finished: UInt64
    var _failed: Optional[_Failure]
    # The callers told to wait for the round running to end.
    var _waiting: Int

    def __init__(out self):
        self._dirty = List[LaneName]()
        self._running = False
        self._started = 0
        self._finished = 0
        self._failed = None
        self._waiting = 0

    def written(mut self, file: LaneName) -> CommitRound:
        """Notes that `file` was written; returns the round that will make it
        durable: the next one to start."""
        var place = len(self._dirty)
        for i in range(len(self._dirty)):
            if self._dirty[i] == file:
                return CommitRound(self._started + 1)
            if self._dirty[i] > file:
                place = i
                break
        self._dirty.insert(place, file)
        return CommitRound(self._started + 1)

    def check(self) raises LaneError:
        """Raises the failure once a sync failed: no record is committed after
        that."""
        if self._failed:
            raise self._failed.value().error()

    def failed_files(self) -> List[LaneName]:
        """The files whose sync failed in the round that failed: none while no
        sync failed."""
        if self._failed:
            return self._failed.value().files.copy()
        return List[LaneName]()

    def finished(self) -> UInt64:
        """The rounds that have finished."""
        return self._finished

    def dirty(self) -> Int:
        """The files written that no round has started to sync yet."""
        return len(self._dirty)

    def waiting(self) -> Int:
        """The callers told to wait for the round running to end."""
        return self._waiting

    def running(self) -> Bool:
        """Whether a round is open (`begin_round` without its `end_round`)."""
        return self._running

    def begin_round(mut self) -> Optional[List[LaneName]]:
        """Opens the next round, which syncs the files written so far: the
        files to sync, each once, in order of name. None, with nothing
        changed, when a round is open already. The owner syncs the files, then
        calls `end_round`."""
        if self._running:
            return None
        self._running = True
        self._started += 1
        var batch = self._dirty.copy()
        self._dirty.clear()
        return batch^

    def end_round(mut self, failures: List[CommitRoundFailure]):
        """Closes the open round, whose files' syncs failed as `failures` say
        (in the order of the files handed out): the round has finished, and
        the callers told to wait for it are released. The first round that
        failed is the failure every later wait and record gets."""
        self._running = False
        self._finished = self._started
        if len(failures) > 0 and not self._failed:
            var files = List[LaneName]()
            for i in range(len(failures)):
                files.append(failures[i].file)
            self._failed = _Failure(self._started, failures[0].file, failures[0].cause.copy(), files^)
        self._waiting = 0

    def finish_round[F: LaneFiles](mut self, mut files: F, batch: List[LaneName]):
        """Syncs every file of `batch`, the files `begin_round` handed out, one
        after the other and every one even after one fails, and closes the
        open round (`end_round`)."""
        var failures = List[CommitRoundFailure]()
        for i in range(len(batch)):
            try:
                files.sync_data(batch[i])
            except e:
                failures.append(CommitRoundFailure(batch[i], String(e)))
        self.end_round(failures)

    def _run_round[F: LaneFiles](mut self, mut files: F):
        """Runs the next round in full."""
        var begun = self.begin_round()
        var batch = begun.take()
        self.finish_round(files, batch)

    def round_to_sync(self) raises LaneError -> Optional[CommitRound]:
        """The round that makes every file written so far durable: the next
        one when files are dirty, else the one running; none when no round is
        owed (nothing written since the last round, and none running), where a
        sync that failed before raises its failure."""
        if len(self._dirty) > 0:
            return CommitRound(self._started + 1)
        if self._running:
            return CommitRound(self._started)
        self.check()
        return None

    def wait[F: LaneFiles](mut self, mut files: F, target: CommitRound) raises LaneError -> Bool:
        """Whether the round `target` has made its files durable, running
        rounds while none is open. Raises the failure when `target`, or one
        before it, failed. False, with the caller counted in `waiting`, when a
        round is open: it has to end first, and the caller asks again."""
        while True:
            if self._failed and target.value >= self._failed.value().round:
                raise self._failed.value().error()
            if self._finished >= target.value:
                return True
            if self._running:
                self._waiting += 1
                return False
            self._run_round(files)

    def sync_written[F: LaneFiles](mut self, mut files: F) raises LaneError -> Bool:
        """Whether every file written before the call is durable: the round
        that covers the last of them has finished, run here if none is open.
        With nothing written since the last round started, that is the round
        running, if one is, and no round at all otherwise. Raises the failure
        when a sync failed, now or before; False as `wait` says."""
        var owed = self.round_to_sync()
        if not owed:
            return True
        return self.wait(files, owed.value())
