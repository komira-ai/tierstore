# =============================================================================
# lane_core.mojo: the state the lanes of an outbox share (the Rust release's
# `Pool`, `Lane` and the fields of `Lanes` in
# crates/tierstore/src/server/outbox/lanes.rs): the lane files, the lanes that
# are free, the spare files made ahead of need, the next file number and the
# next sequence number, and the group commit.
#
# `Lanes` (outbox_lanes.mojo) is the handle a caller holds, a
# `RecordWriter` (record_writer.mojo) and a `BodyReader` (body_reader.mojo)
# hold the same state, which is why it is in a module of its own. Nothing here
# blocks: the Rust release's writer that waits for a free lane is, here, a
# `begin` that answers that no lane is free (outbox_lanes.mojo).
# =============================================================================

from std.memory import ArcPointer

from .group_commit import GroupCommit, CommitRound
from .lane_error import LaneError
from .lane_files import LaneFiles, LaneName


@fieldwise_init
struct LaneConfig(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The shape of the lanes (`[local_cache.outbox]` `lanes` and
    `lane_bytes`, docs/design/ack-levels.md section 14)."""

    var lanes: Int
    """How many records are written at once: 16 by default. `open_lanes` refuses
    fewer than 1 (`LaneError.no_lanes`)."""
    var lane_bytes: UInt64
    """The size past which a lane moves to a new file after a record: 64 MiB by
    default."""

    @staticmethod
    def default() -> LaneConfig:
        """16 lanes, each moving to a new file past 64 MiB."""
        return LaneConfig(16, UInt64(64) << 20)

    def __eq__(self, other: LaneConfig) -> Bool:
        return self.lanes == other.lanes and self.lane_bytes == other.lane_bytes

    def __ne__(self, other: LaneConfig) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`<lanes> lanes of <lane_bytes> bytes`."""
        writer.write(self.lanes, " lanes of ", self.lane_bytes, " bytes")


@fieldwise_init
struct LaneSlot(Copyable, ImplicitlyCopyable, Movable):
    """A lane: its current file and where the next record starts. A lane whose
    write failed is broken: its file's tail is unknown, so its next record
    starts a new file."""

    var file: LaneName
    var end: UInt64
    var broken: Bool


@fieldwise_init
struct LeftLane(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A file a lane moved off, with its length: nothing is written to it
    again."""

    var file: LaneName
    var length: UInt64

    def __eq__(self, other: LeftLane) -> Bool:
        return self.file == other.file and self.length == other.length

    def __ne__(self, other: LeftLane) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`<file>, <length> bytes`."""
        writer.write(self.file, ", ", self.length, " bytes")


struct LaneState[F: LaneFiles](Movable):
    """The state of one outbox's lanes."""

    var files: Self.F
    var lanes: Int
    var lane_bytes: UInt64
    # The free lanes: at most `lanes`.
    var free: List[LaneSlot]
    # Lane files made, and their names synced, that no lane has taken: at most
    # `lanes`, the oldest first.
    var spares: List[LaneName]
    # The number of the next file to make.
    var next_file: UInt64
    # The files lanes moved off since `Lanes.take_left` was last called: at
    # most one per record begun since then.
    var left: List[LeftLane]
    # The next sequence number.
    var next_seq: UInt64
    var commit: GroupCommit

    def __init__(out self, var files: Self.F, config: LaneConfig, next_file: UInt64, next_seq: UInt64):
        self.files = files^
        self.lanes = config.lanes
        self.lane_bytes = config.lane_bytes
        self.free = List[LaneSlot]()
        self.spares = List[LaneName]()
        self.next_file = next_file
        self.left = List[LeftLane]()
        self.next_seq = next_seq
        self.commit = GroupCommit()

    def make_files(mut self, n: Int) raises LaneError -> List[LaneName]:
        """Makes `n` new lane files and syncs the directory. Raises the error
        of the first file that could not be made (those before it stay made),
        or of the sync."""
        var names = List[LaneName]()
        var first = self.next_file
        self.next_file += UInt64(n)
        for i in range(n):
            names.append(LaneName(first + UInt64(i)))
        for i in range(n):
            try:
                self.files.create(names[i])
            except e:
                raise LaneError.on_file("create", names[i], e)
        try:
            self.files.sync_dir()
        except e:
            raise LaneError.on_dir(e)
        return names^

    def take_spare(mut self) raises LaneError -> LaneName:
        """A spare file, or, when none is left, a file made now and its name
        synced."""
        if len(self.spares) > 0:
            return self.spares.pop(0)
        return self.make_files(1)[0]

    def give_back(mut self, lane: LaneSlot):
        """Gives a lane back to the free ones."""
        self.free.append(lane)

    def wait_round(mut self, target: CommitRound) raises LaneError -> Bool:
        """Whether the round `target` of the group commit is done, run here
        when none is open (`GroupCommit.wait`)."""
        return self.commit.wait(self.files, target)

    def sync_written(mut self) raises LaneError -> Bool:
        """Whether every lane file written so far is durable, through the
        group commit (`GroupCommit.sync_written`)."""
        return self.commit.sync_written(self.files)

    def finish_round(mut self, batch: List[LaneName]):
        """Syncs the files of the open round and closes it
        (`GroupCommit.finish_round`)."""
        self.commit.finish_round(self.files, batch)


struct LanesCore[F: LaneFiles](Copyable, Movable):
    """A handle on the state of one outbox's lanes, shared by `Lanes`, the
    `RecordWriter`s it begins and the `BodyReader`s it gives: a copy is
    another handle on the same state (the Rust release's `Arc<Lanes>`)."""

    var _state: ArcPointer[LaneState[Self.F]]

    def __init__(out self, var files: Self.F, config: LaneConfig, next_file: UInt64, next_seq: UInt64):
        """The state of lanes over `files`, numbering new files from
        `next_file` and records from `next_seq`."""
        self._state = ArcPointer[LaneState[Self.F]](LaneState[Self.F](files^, config, next_file, next_seq))
