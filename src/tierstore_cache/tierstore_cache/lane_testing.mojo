# =============================================================================
# lane_testing.mojo: what the tests of the outbox's lanes share (the Rust
# release's crates/tierstore/src/server/outbox/testing.rs, without the lane
# files whose syncs a test holds, which a test here holds by opening the round
# itself, and without the directory that is not there until it is made):
# configurations, records to write, the bytes of a body, a restart, the keys of
# a replay, and scratch directories and fixtures on the real file system.
#
# Nothing here reads a clock.
# =============================================================================

from std.os import makedirs
from std.testing import assert_true
from crypto import Sha256
from hashing import crc32c

from .group_commit import CommitRound
from .lane_core import LaneConfig
from .lane_error import LaneError
from .lane_fake_fs import MemLaneFs
from .lane_files import LaneFiles, LaneName
from .lane_bytes import push_le32
from .outbox_format import (
    BehindLevel,
    OutboxKind,
    OutboxWriteMode,
    RecordHeader,
    RecordOutcome,
    RecordTrailer,
    chunk_frame,
)
from .outbox_lanes import Lanes, OpenedLanes, open_lanes
from .outbox_record import StoredRecord
from .outbox_replay import LaneReplay, replay_lanes
from .record_writer import RecordWriter


def config(lanes: Int, lane_bytes: UInt64) -> LaneConfig:
    """`lanes` lanes of `lane_bytes`."""
    return LaneConfig(lanes, lane_bytes)


def put_header(key: String, level: BehindLevel) -> RecordHeader:
    """The header of a plain put of `key` at `level`, in the policy's own
    group, with no declared length."""
    return RecordHeader(OutboxKind.PUT, level, OutboxWriteMode.PLAIN, key.copy(), String(), None, 0)


def lane_bytes_of(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    return List[UInt8](text.as_bytes())


def body_of(seed: UInt8, length: Int) -> List[UInt8]:
    """`length` bytes of a body: distinct per seed and position."""
    var out = List[UInt8](capacity=length)
    for i in range(length):
        out.append(seed + UInt8(i % 251))
    return out^


def begin_writer[F: LaneFiles](mut lanes: Lanes[F], header: RecordHeader) raises -> RecordWriter[F]:
    """Begins a record of `header` in a free lane, which the test knows there
    is."""
    var began = lanes.begin(header)
    assert_true(Bool(began), "a lane is free")
    return began.take()


def write_record[F: LaneFiles](mut lanes: Lanes[F], header: RecordHeader, body: List[UInt8]) raises -> StoredRecord:
    """Writes a record of `header` with `body` and commits it."""
    var writer = begin_writer(lanes, header)
    writer.write(Span(body))
    return writer^.commit()


def write_text[F: LaneFiles](mut writer: RecordWriter[F], text: String) raises LaneError:
    """Appends the bytes of `text` to the body of `writer`."""
    var bytes = lane_bytes_of(text)
    writer.write(Span(bytes))


def write_body[F: LaneFiles](mut writer: RecordWriter[F], body: List[UInt8]) raises LaneError:
    """Appends `body` to the body of `writer`."""
    writer.write(Span(body))


def write_error[F: LaneFiles](mut writer: RecordWriter[F], body: List[UInt8]) -> Optional[String]:
    """The message of the error of appending `body` to `writer`; none when it
    succeeds."""
    try:
        writer.write(Span(body))
    except e:
        return Optional[String](String(e))
    return None


def commit_error[F: LaneFiles](var writer: RecordWriter[F]) -> Optional[String]:
    """The message of the error of committing `writer`; none when it commits."""
    try:
        _ = writer^.commit()
    except e:
        return Optional[String](String(e))
    return None


def begin_error[F: LaneFiles](mut lanes: Lanes[F], header: RecordHeader) -> Optional[String]:
    """The message of the error of beginning a record of `header`; none when
    it begins (the record is then dropped, and ends void)."""
    try:
        _ = lanes.begin(header)
    except e:
        return Optional[String](String(e))
    return None


def prepare_error[F: LaneFiles](mut lanes: Lanes[F]) -> Optional[String]:
    """The message of the error of `Lanes.prepare`; none when it succeeds."""
    try:
        _ = lanes.prepare()
    except e:
        return Optional[String](String(e))
    return None


def wait_error[F: LaneFiles](mut lanes: Lanes[F], target: CommitRound) -> Optional[String]:
    """The message of the error of `Lanes.wait_round`; none when it answers."""
    try:
        _ = lanes.wait_round(target)
    except e:
        return Optional[String](String(e))
    return None


def sync_written_error[F: LaneFiles](mut lanes: Lanes[F]) -> Optional[String]:
    """The message of the error of `Lanes.sync_written`; none when it answers."""
    try:
        _ = lanes.sync_written()
    except e:
        return Optional[String](String(e))
    return None


def open_error[F: LaneFiles](var files: F, lane_config: LaneConfig) -> Optional[String]:
    """The message of the error of opening the lanes of `files`; none when
    they open."""
    try:
        _ = open_lanes(files^, lane_config)
    except e:
        return Optional[String](String(e))
    return None


def same_names(got: List[LaneName], *want: Int) -> Bool:
    """Whether `got` is exactly the lane files numbered `want`, in order."""
    if len(got) != len(want):
        return False
    for i in range(len(want)):
        if got[i].value != UInt64(want[i]):
            return False
    return True


def reopen(fs: MemLaneFs) raises -> OpenedLanes[MemLaneFs]:
    """Opens the lanes of `fs` again, as a restart does, with one lane."""
    return open_lanes(fs.share(), config(1, UInt64(1) << 30))


def keys(replay: LaneReplay) -> List[String]:
    """The keys of the replayed records, in sequence order."""
    var out = List[String]()
    for i in range(len(replay.records)):
        out.append(replay.records[i].header.key.copy())
    return out^


def same_keys(got: List[String], want: List[String]) -> Bool:
    """Whether `got` is exactly the keys `want`, in order."""
    if len(got) != len(want):
        return False
    for i in range(len(want)):
        if got[i] != want[i]:
            return False
    return True


def same_bytes(a: List[UInt8], b: List[UInt8]) -> Bool:
    """Whether two byte lists hold the same bytes."""
    if len(a) != len(b):
        return False
    for i in range(len(a)):
        if a[i] != b[i]:
            return False
    return True


def lane_scratch(base: String, name: String) raises -> String:
    """The directory `name` under `base`, the test's scratch directory (which
    the test reads from its environment: this module reads none), made."""
    if base.byte_length() == 0:
        raise Error("the scratch directory is unset; run under the test runner")
    var dir = String(base, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def read_fixture(name: String) raises -> List[UInt8]:
    """The bytes of the stored-format fixture `name`, at its path in this
    repository (staged by `test_data`)."""
    var bytes = List[UInt8]()
    with open(String("crates/tierstore/tests/stored_formats/fixtures/", name), "r") as file:
        bytes = file.read_bytes()
    return bytes^


def sha256_of(bytes: List[UInt8]) -> Array[UInt8, 32]:
    """The SHA-256 of `bytes`."""
    var hasher = Sha256()
    hasher.update(Span(bytes))
    var out = Array[UInt8, 32](fill=0)
    hasher.finalize_into(out)
    return out^


def fs_with(bytes: List[UInt8]) raises -> MemLaneFs:
    """A file system whose lane file 1 holds `bytes`, synced."""
    var fs = MemLaneFs()
    fs.write_file(LaneName(1), 0, bytes)
    fs.sync_file(LaneName(1))
    fs.sync_names()
    return fs^


def raw_record(header_rest: List[UInt8], body: List[UInt8], seq: UInt64, outcome: RecordOutcome) -> List[UInt8]:
    """A record's bytes, framed as this release frames them, with the header
    fields after the magic and length given raw."""
    var header = lane_bytes_of("TSOR")
    push_le32(header, UInt32(len(header_rest)))
    header.extend(Span(header_rest))
    var b = header.copy()
    if len(body) > 0:
        b.extend(chunk_frame(Span(body)))
        b.extend(Span(body))
    for _ in range(8):
        b.append(0)
    b.extend(RecordTrailer(seq, UInt64(len(body)), sha256_of(body), outcome).encode(crc32c(Span(header))))
    return b^


def header_rest(key: String, level: BehindLevel) raises LaneError -> List[UInt8]:
    """The fields of the header of a plain put of `key`, after its magic and
    length."""
    var encoded = put_header(key, level).encode()
    return List[UInt8](Span(encoded)[8:])


def raw_fields(version: UInt8, kind: UInt8, flags: UInt8) raises LaneError -> List[UInt8]:
    """The header fields of a record of `kind` with `flags`, of version
    `version`, after which come the fields of a put (which a reader of another
    kind does not read)."""
    var rest = header_rest("k", BehindLevel.PAGE)
    rest[0] = version
    rest[1] = kind
    rest[2] = flags
    return rest^


def body_bytes[F: LaneFiles](lanes: Lanes[F], record: StoredRecord) raises LaneError -> List[UInt8]:
    """The whole body of `record`, read back and checked."""
    var reader = lanes.body(record)
    return reader.read_all()


def replay_of(bytes: List[UInt8]) raises -> LaneReplay:
    """The replay of a file system whose lane file 1 holds `bytes`."""
    var fs = fs_with(bytes)
    return replay_lanes(fs)
