# =============================================================================
# put_testing.mojo: what the tests of the put directory and the put ingest run
# on (the Rust release's crates/tierstore/src/server/treefs/put/testing.rs).
#
# `FlakyStage` is the system's stage (`StageDir`) with the faults a test asks
# for: writes that fail with the errnos queued, writes made to the full device
# (`/dev/full`, Linux's, whose every write the system refuses with `ENOSPC`)
# through the stage's own write, a create that fails, the free bytes it says,
# and the room the store asked the cache for, recorded. An ask is the stage's
# own room (`make_room_at`, with the cache's `CacheRoom` when the test gives
# one) on a volume with the free bytes it says; with `free` set, what the
# cache freed is free after it, and so are `freed_per_ask` more bytes (room
# made by no cache). `PutRig` is a stage directory and a cache
# directory under the test's scratch folder, and opens stores over them at
# `START_MS`, the clock of the Rust tests.
# =============================================================================

from std.collections import Optional
from std.os import makedirs

from tierstore_cache import CacheRoom
from tierstore_trees.testing import scratch

from libc.dir_walk import list_dir
from tstr_codec import TreeDigest

from .put_error import PutError
from .put_names import PutDir
from .put_stage import Hashed, StageDir, StageFiles, write_file_at
from .put_store import Commit, PutSettings, PutStore
from .put_upload import PutOutcome

comptime START_MS: UInt64 = 1_800_000_000_000
"""The clock of the tests at the start."""
comptime PutTestStore = PutStore[FlakyStage]
"""The store of the tests."""
comptime FULL_DEVICE = "/dev/full"
"""The device whose every write the system refuses with `ENOSPC` (Linux's)."""


def bytes_of(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def text_of(bytes: List[UInt8]) -> String:
    """The UTF-8 text of `bytes`."""
    return String(unsafe_from_utf8=Span(bytes))


def sha_hex(text: String) -> String:
    """The SHA-256 of the bytes of `text`, in lower-case hex."""
    return TreeDigest.of(Span(bytes_of(text))).hex()


def put_dir(path: String) raises -> PutDir:
    """The directory `path`, parsed."""
    return PutDir.parse(path)


def read_text(path: String) raises -> String:
    """The text of the file at `path`."""
    with open(path, "r") as file:
        return file.read()


def write_text(path: String, text: String) raises:
    """Writes `text` as the file at `path`."""
    with open(path, "w") as file:
        file.write(text)


struct FlakyStage(StageFiles):
    """The system's stage, with the faults a test asks for."""

    var stage: StageDir
    var failing_writes: List[Int32]
    var full_writes: Int
    var fail_make: Bool
    var free: Optional[UInt64]
    var freed_per_ask: UInt64
    var asked: List[UInt64]

    def __init__(out self, path: String, var room: Optional[CacheRoom] = None):
        """The stage directory `path`, with the cache's `room` if given."""
        self.stage = StageDir(path, room^)
        self.failing_writes = List[Int32]()
        self.full_writes = 0
        self.fail_make = False
        self.free = None
        self.freed_per_ask = 0
        self.asked = List[UInt64]()

    def directory(self) -> String:
        return self.stage.directory()

    def make(mut self, id: UInt64) raises PutError:
        if self.fail_make:
            raise PutError.io(5, "the test refused the create")
        self.stage.make(id)

    def write_at(mut self, id: UInt64, offset: UInt64, bytes: Span[UInt8, _]) raises PutError:
        if len(self.failing_writes) > 0:
            raise PutError.io(self.failing_writes.pop(0), "the test refused the write")
        if self.full_writes > 0:
            self.full_writes -= 1
            write_file_at(FULL_DEVICE, offset, bytes)
            return
        self.stage.write_at(id, offset, bytes)

    def hash(mut self, id: UInt64) raises PutError -> Hashed:
        return self.stage.hash(id)

    def remove(mut self, id: UInt64) -> Bool:
        return self.stage.remove(id)

    def free_bytes(mut self) raises PutError -> UInt64:
        if self.free:
            return self.free.value()
        return self.stage.free_bytes()

    def make_room(mut self, bytes: UInt64) -> UInt64:
        self.asked.append(bytes)
        if not self.free:
            return self.stage.make_room(bytes)
        var freed = self.stage.make_room_at(bytes, self.free.value())
        self.free = Optional(self.free.value() + freed + self.freed_per_ask)
        return freed + self.freed_per_ask


struct PutRig(Movable):
    """A stage directory and a cache directory of one test."""

    var root: String
    var stage: String
    var cache: String
    var settings: PutSettings

    def __init__(out self, name: String) raises:
        """The rig of the test `name`: prefixes `cas/b/` and `out/`."""
        self.root = scratch(name)
        self.stage = String(self.root, "/stage")
        self.cache = String(self.root, "/cache")
        makedirs(self.cache, exist_ok=True)
        var prefixes = List[String]()
        prefixes.append("cas/b/")
        prefixes.append("out/")
        self.settings = PutSettings(prefixes^)

    def open(self) raises -> PutTestStore:
        """A store over the rig's stage, opened at `START_MS`."""
        return self.open_with(FlakyStage(self.stage), START_MS)

    def open_with(self, var files: FlakyStage, now_ms: UInt64) raises -> PutTestStore:
        """A store over `files`, opened at `now_ms`."""
        try:
            return PutTestStore.open(self.settings.copy(), files^, self.cache, now_ms)
        except e:
            raise Error(String(e))

    def journal(self) raises -> String:
        """The text of the stage's journal."""
        return read_text(String(self.stage, "/journal"))

    def stage_files(self) raises -> List[String]:
        """The names in the stage directory, in byte order."""
        var names = List[String]()
        for entry in list_dir(self.stage):
            names.append(entry.path)
        return names^


def written(mut store: PutTestStore, dir: String, name: String, text: String) raises -> UInt64:
    """Creates `name` in `dir`, writes `text` to it and gives the handle, still
    open."""
    var handle = store.create(put_dir(dir), name, START_MS)
    var bytes = bytes_of(text)
    _ = store.write(handle, 0, Span(bytes))
    return handle


def staged(mut store: PutTestStore, dir: String, name: String, text: String) raises -> UInt64:
    """Creates `name` in `dir`, writes `text` to it, closes it and gives its
    number."""
    var handle = written(store, dir, name, text)
    return store.release(handle).value()


def open_refusal(var settings: PutSettings, var files: FlakyStage, cache: String) -> String:
    """Why a store over `files` with `settings` did not open at `START_MS`;
    empty if it opened."""
    try:
        _ = PutTestStore.open(settings^, files^, cache, START_MS)
        return String()
    except e:
        return String(e)


def create_refusal(mut store: PutTestStore, dir: String, name: String) raises -> Optional[PutError]:
    """Why the create of `name` in `dir` was refused; none if it was made."""
    var at = put_dir(dir)
    try:
        _ = store.create(at, name, START_MS)
        return None
    except e:
        return Optional(e^)


def write_refusal(mut store: PutTestStore, handle: UInt64, offset: UInt64, text: String) -> Optional[PutError]:
    """Why the write of `text` at `offset` of `handle` was refused; none if
    it was written."""
    var bytes = bytes_of(text)
    try:
        _ = store.write(handle, offset, Span(bytes))
        return None
    except e:
        return Optional(e^)


def rename_refusal(mut store: PutTestStore, dir: String, src: String, dst: String) raises -> Optional[PutError]:
    """Why the rename of `src` to `dst` in `dir` was refused; none if it was
    made (a commit it began is ended unrecorded)."""
    var at = put_dir(dir)
    try:
        var commit = store.rename(at, src, dst)
        if commit:
            store.end(commit.value())
        return None
    except e:
        return Optional(e^)


def unlink_refusal(mut store: PutTestStore, dir: String, name: String) raises -> Optional[PutError]:
    """Why the unlink of `name` in `dir` was refused; none if it was made."""
    var at = put_dir(dir)
    try:
        store.unlink(at, name)
        return None
    except e:
        return Optional(e^)


def finish_refusal(mut store: PutTestStore, commit: Commit, outcome: PutOutcome) -> Optional[PutError]:
    """Why `commit` was not recorded with `outcome`; none if it was."""
    try:
        store.finish(commit, outcome, START_MS)
        return None
    except e:
        return Optional(e^)
