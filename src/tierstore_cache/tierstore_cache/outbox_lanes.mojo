# =============================================================================
# outbox_lanes.mojo: the lanes of an outbox (the Rust release's
# crates/tierstore/src/server/outbox/lanes.rs; docs/design/ack-levels.md 6.1):
# a fixed number of append-only lane files, one body written into each at a
# time. A put takes a free lane and writes its record: the header, its body as
# chunks of up to 1 MiB, never held whole, and the trailer. The sequence
# number is assigned as the trailer is written, so sequence order is commit
# order; a body that fails ends with a void trailer, which takes none. A lane
# moves to a new file once its file passes `lane_bytes` after a record, and the
# new files are made, and their directory synced, ahead of need
# (`Lanes.prepare`), so that a put does not wait for a directory sync.
#
#   open_lanes     replays the files and makes the lanes.
#   Lanes          the handle: `begin` gives a `RecordWriter` (record_writer.mojo); `body`
#                  and `body_window` give a `BodyReader` (body_reader.mojo);
#                  `check` reads a record back; the group commit is driven
#                  through `wait_round`, `sync_written`, `begin_round` and
#                  `finish_round`.
#   OpenedLanes    what `open_lanes` gives: the lanes and what the replay found.
#
# One owner drives the lanes; nothing blocks. Where the Rust release's writer
# waits for a free lane, `begin` answers none, and the owner counts what waits
# and begins the record again once a lane is given back (a record that ended,
# or one dropped).
#
# The handle shares its state: a copy (`share`) is another handle on the same
# lanes, as the Rust release's `Arc<Lanes>`.
# =============================================================================

from .body_reader import BodyReader
from .group_commit import CommitRound
from .lane_core import LaneConfig, LaneSlot, LanesCore, LeftLane
from .lane_error import LaneError
from .lane_files import LaneFiles, LaneName
from .outbox_format import RecordHeader
from .outbox_record import StoredRecord
from .outbox_replay import LaneReplay, check_record, replay_lanes
from .record_writer import RecordWriter


struct Lanes[F: LaneFiles](Movable):
    """The lanes of one outbox directory, and its group commit."""

    var _core: LanesCore[Self.F]

    def __init__(out self, var core: LanesCore[Self.F]):
        """The handle on `core`, which `open_lanes` makes."""
        self._core = core^

    def share(self) -> Lanes[Self.F]:
        """Another handle on these lanes."""
        return Lanes[Self.F](self._core.copy())

    # -- the lanes ------------------------------------------------------------

    def free_lanes(self) -> Int:
        """The lanes no record is being written into."""
        return len(self._core._state[].free)

    def next_seq(self) -> UInt64:
        """The sequence number the next record takes."""
        return self._core._state[].next_seq

    def begin(mut self, header: RecordHeader) raises LaneError -> Optional[RecordWriter[Self.F]]:
        """Begins a record of `header` in a free lane; none when every lane
        has a record being written into it. Raises `LaneError` for a header
        the format cannot hold, after a sync that failed, and for a file that
        could not be made when the lane moves to a new one (the lane is then
        given back)."""
        var encoded = header.encode()
        self._core._state[].commit.check()
        if len(self._core._state[].free) == 0:
            return None
        var lane = self._core._state[].free.pop()
        if lane.broken or lane.end >= self._core._state[].lane_bytes:
            var file = LaneName(0)
            try:
                file = self._core._state[].take_spare()
            except e:
                self._core._state[].give_back(lane)
                raise e^
            self._core._state[].left.append(LeftLane(lane.file, lane.end))
            lane = LaneSlot(file, 0, False)
        return RecordWriter[Self.F](self._core.copy(), lane, header, encoded^)

    def take_left(mut self) -> List[LeftLane]:
        """The files lanes moved off since the last call, each with its length:
        no record is written to them again, so their owner may remove each
        once its records have passed."""
        var left = self._core._state[].left.copy()
        self._core._state[].left.clear()
        return left^

    def prepare(mut self) raises LaneError -> Int:
        """Makes spare lane files until there are as many as lanes, and syncs
        the directory once; the owner calls it off the path of a put, after a
        lane moved to a spare. Returns how many it made."""
        var want = self._core._state[].lanes - len(self._core._state[].spares)
        if want <= 0:
            return 0
        var made = self._core._state[].make_files(want)
        for i in range(len(made)):
            self._core._state[].spares.append(made[i])
        return len(made)

    # -- reading back ---------------------------------------------------------

    def body(self, record: StoredRecord) -> BodyReader[Self.F]:
        """A reader of the body of `record`, which checks each chunk's CRC32C,
        the length and the SHA-256 as it reads."""
        return BodyReader[Self.F](self._core.copy(), record)

    def body_window(self, record: StoredRecord, first: UInt64, length: UInt64) -> BodyReader[Self.F]:
        """A reader of `length` bytes of the body of `record` from its byte
        `first`: it steps over the chunks before them reading only their
        frames, checks the CRC32C of each chunk it reads, and gives only the
        bytes of the window. The SHA-256 of the whole body is not checked."""
        var reader = BodyReader[Self.F](self._core.copy(), record)
        reader.window(first, length)
        return reader^

    def check(mut self, record: StoredRecord) raises LaneError:
        """Reads the record `record` back and checks it: its header and
        trailer as a replay does (their framing and CRC, and the trailer's
        sequence number, length, SHA-256 and outcome those of `record`), and
        its body as a read does (each chunk's CRC32C, the length and the
        SHA-256). Raises the first check that failed, or the error of a read
        of the file that failed."""
        check_record(self._core._state[].files, record)
        var reader = self.body(record)
        while reader.next_chunk():
            pass

    # -- the group commit -----------------------------------------------------

    def failed_files(self) -> List[LaneName]:
        """The lane files whose sync failed, in the round of the group commit
        that failed: none while no sync failed. Once one failed, the lanes
        take no record until the process restarts."""
        return self._core._state[].commit.failed_files()

    def rounds_finished(self) -> UInt64:
        """The rounds of the group commit that have finished."""
        return self._core._state[].commit.finished()

    def files_dirty(self) -> Int:
        """The files written that no round has started to sync yet."""
        return self._core._state[].commit.dirty()

    def waiting_on_round(self) -> Int:
        """The callers told to wait for the round open to end."""
        return self._core._state[].commit.waiting()

    def round_open(self) -> Bool:
        """Whether a round is open (`begin_round` without its `finish_round`)."""
        return self._core._state[].commit.running()

    def wait_round(mut self, target: CommitRound) raises LaneError -> Bool:
        """Whether the round `target` has made its files durable: the answer
        of a `disk` record (`RecordEnded.round`). The round is run here, its
        files synced one after the other, when none is open; raises the
        failure when a sync failed, now or before. False, with the caller
        counted in `waiting_on_round`, when a round is open: it ends with
        `finish_round`, and the caller asks again."""
        return self._core._state[].wait_round(target)

    def sync_written(mut self) raises LaneError -> Bool:
        """Whether every lane file written so far is durable, through the group
        commit (a record of `page` included): what a hand-over of the cache
        lock does before it passes the lock. With nothing written since the
        last round started it starts none. Raises `LaneError.sync_failed` when
        a sync failed, now or before; False as `wait_round` says."""
        return self._core._state[].sync_written()

    def begin_round(mut self) -> Optional[List[LaneName]]:
        """Opens the next round of the group commit, for an owner that syncs
        the files itself: the files written since the round before, each once;
        none when a round is open. The owner syncs them and calls
        `finish_round` with them."""
        return self._core._state[].commit.begin_round()

    def finish_round(mut self, batch: List[LaneName]):
        """Syncs the files of the open round, one after the other, even after
        one fails, and closes it."""
        self._core._state[].finish_round(batch)


struct OpenedLanes[F: LaneFiles](Movable):
    """What `open_lanes` gives: the lanes and what the replay found."""

    var lanes: Lanes[Self.F]
    var replay: LaneReplay

    def __init__(out self, var lanes: Lanes[Self.F], var replay: LaneReplay):
        self.lanes = lanes^
        self.replay = replay^


def open_lanes[F: LaneFiles](var files: F, config: LaneConfig) raises LaneError -> OpenedLanes[F]:
    """Replays the lane files of `files`, then makes a new file for each lane
    and as many spares, and syncs the directory once: a record is never
    written after a restart into a file that one before it wrote, whose tail a
    replay may have cut. Raises what the replay raises, and the error of a file
    that could not be made or of the directory's sync, and `LaneError.no_lanes`
    for a configuration of fewer than 1 lane (before any file is read)."""
    if config.lanes < 1:
        raise LaneError.no_lanes(config.lanes)
    var replayed = replay_lanes(files)
    var next_file = UInt64(1)
    if len(replayed.files) > 0:
        next_file = replayed.files[len(replayed.files) - 1].value + 1
    var core = LanesCore[F](files^, config, next_file, replayed.next_seq)
    var first = core._state[].make_files(config.lanes * 2)
    for i in range(config.lanes):
        core._state[].free.append(LaneSlot(first[i], 0, False))
    for i in range(config.lanes, config.lanes * 2):
        core._state[].spares.append(first[i])
    return OpenedLanes[F](Lanes[F](core^), replayed^)
