# =============================================================================
# put_stage.mojo: the staged files of the put directory on their volume (the
# file work of the Rust release's crates/tierstore/src/server/treefs/put/
# store.rs and hasher.rs, and its `Disk` and `Room`).
#
# A staged file is `<id>.stage` in the stage directory, `<id>` its number in
# 20 digits, so that a file system that folds case never merges two keys.
# `StageFiles` is what the store asks of them and of their volume: make one
# (create-only, mode 0600, no link followed), write at an offset, hash one
# whole (read once, in 1 MiB pieces through one buffer made at start), remove
# one (a failure is said and left to the next start), the free bytes of the
# volume, and room on it (`make_room`: the cache on the stage's volume may
# evict to make it; the stage's bytes are no object of the cache).
#
# `StageDir` is the system's. Where it differs from the Rust store:
#
#   - A write opens the file by its path and checks first that it is a regular
#     file (no link is followed), where the Rust store keeps the descriptor
#     its create opened: komira's libc writes at an offset only through a
#     descriptor it opened itself, write-only (`RawWriteFd`).
#   - komira's libc gives no errno for a failed write, so a failed write is
#     `EIO` here; the store asks for room and writes again only on `ENOSPC`,
#     which only a stage that knows it says (the tests').
#   - `make_room` makes none: the cache's eviction for the stage comes with
#     the step that serves the cache's puts. The free bytes are those an
#     unprivileged process may take (`statvfs`'s available).
# =============================================================================

from std.collections import Optional
from std.io import RawFileDescriptor

from crypto import Sha256
from libc.at_calls import OpenFlags, at_cwd, openat, unlinkat
from libc.path_calls import FileKind, FileStat, lstat, statvfs
from tstr_codec import TreeDigest
import log as log
from log import ArgStr

from .put_error import EIO, ENOENT, PutError

comptime STAGE_SUFFIX: StaticString = ".stage"
"""The ending of the name of a staged file."""
comptime READ_CHUNK = 1 << 20
"""The bytes of one read of a staged file being hashed."""


def stage_name(id: UInt64) -> String:
    """The name of the staged file numbered `id`: 20 digits and `.stage`."""
    var digits = String(id)
    var out = String()
    for _ in range(20 - digits.byte_length()):
        out += "0"
    return String(out, digits, STAGE_SUFFIX)


def stage_id(name: String) -> Optional[UInt64]:
    """The number of the staged file called `name`, if it is one: 20 ASCII
    digits and `.stage`."""
    if not name.endswith(STAGE_SUFFIX) or name.byte_length() != 26:
        return None
    var value = UInt64(0)
    var bytes = name.as_bytes()
    for i in range(20):
        var b = bytes[i]
        if b < 48 or b > 57:
            return None
        var digit = UInt64(b - 48)
        if value > (UInt64.MAX - digit) // 10:
            return None
        value = value * 10 + digit
    return Optional(value)


@fieldwise_init
struct Hashed(Copyable, ImplicitlyCopyable, Movable):
    """The digest of a staged file read whole, and its bytes."""

    var digest: TreeDigest
    var size: UInt64


trait StageFiles(Deinitable, Movable):
    """The staged files of one stage directory and their volume."""

    def directory(self) -> String:
        """The stage directory."""
        ...

    def make(mut self, id: UInt64) raises PutError:
        """Makes the staged file `id`, create-only, for this process alone."""
        ...

    def write_at(mut self, id: UInt64, offset: UInt64, bytes: Span[UInt8, _]) raises PutError:
        """Writes all of `bytes` at `offset` of the staged file `id`."""
        ...

    def hash(mut self, id: UInt64) raises PutError -> Hashed:
        """Reads the staged file `id` once, whole, and gives its digest and
        its bytes."""
        ...

    def remove(mut self, id: UInt64) -> Bool:
        """Removes the staged file `id`; a failure is said, and is false."""
        ...

    def free_bytes(mut self) raises PutError -> UInt64:
        """The bytes free on the stage's volume."""
        ...

    def make_room(mut self, bytes: UInt64):
        """Asks the cache on the stage's volume to free `bytes` there."""
        ...


def _io(e: Error) -> PutError:
    return PutError.io(EIO, String(e))


def failed_write(e: Error) -> PutError:
    """The refusal of a write that failed with `e`: `EIO`."""
    return _io(e)


def write_file_at(path: String, offset: UInt64, bytes: Span[UInt8, _]) raises PutError:
    """Writes all of `bytes` at `offset` of the file at `path`; a failure is
    `EIO`."""
    try:
        with open(path, "rw") as file:
            _ = file.seek(Int(offset), 0)
            file.write_bytes(bytes)
    except e:
        raise _io(e)


struct StageDir(StageFiles):
    """The staged files of a directory of the system."""

    var _path: String
    var _buffer: List[UInt8]

    def __init__(out self, path: String):
        """The stage directory `path`, with the one buffer its hashes read
        through."""
        self._path = path
        self._buffer = List[UInt8](length=READ_CHUNK, fill=0)

    def directory(self) -> String:
        return self._path

    def path_of(self, id: UInt64) -> String:
        """The path of the staged file `id`."""
        return String(self._path, "/", stage_name(id))

    def _regular(self, id: UInt64) raises PutError -> String:
        """The path of the staged file `id`, if it is a regular file there
        (a link is not followed)."""
        var path = self.path_of(id)
        var found: Optional[FileStat]
        try:
            found = lstat(path)
        except e:
            raise _io(e)
        if not found:
            raise PutError.io(ENOENT, String(path, ": the staged file is gone"))
        if found.value().kind != FileKind.REGULAR:
            raise PutError.io(EIO, String(path, ": not a regular file"))
        return path^

    def make(mut self, id: UInt64) raises PutError:
        var path = self.path_of(id)
        try:
            var flags = OpenFlags.WRITE_ONLY | OpenFlags.CREATE | OpenFlags.EXCLUSIVE | OpenFlags.NO_FOLLOW
            _ = openat(at_cwd(), path, flags, 0o600)
        except e:
            raise PutError.io(e.code, String(e))

    def write_at(mut self, id: UInt64, offset: UInt64, bytes: Span[UInt8, _]) raises PutError:
        write_file_at(self._regular(id), offset, bytes)

    def hash(mut self, id: UInt64) raises PutError -> Hashed:
        var path = self._regular(id)
        var hasher = Sha256()
        var size = UInt64(0)
        try:
            with open(path, "r") as file:
                var reader = RawFileDescriptor(file)
                while True:
                    var n = Int(reader.read_bytes(Span(self._buffer)))
                    if n == 0:
                        break
                    hasher.update(Span(self._buffer)[0:n])
                    size += UInt64(n)
        except e:
            raise _io(e)
        var out = List[UInt8](length=32, fill=0)
        hasher.finalize_into(Span(out))
        return Hashed(TreeDigest.from_bytes(Span(out)).value(), size)

    def remove(mut self, id: UInt64) -> Bool:
        try:
            unlinkat(at_cwd(), self.path_of(id), False)
            return True
        except e:
            log.warn["tierstore fs: cannot remove the staged file {}", "tierstore_fs"](
                ArgStr(String(stage_name(id), ": ", e))
            )
            return False

    def free_bytes(mut self) raises PutError -> UInt64:
        try:
            return UInt64(statvfs(self._path).available_bytes)
        except e:
            raise _io(e)

    def make_room(mut self, bytes: UInt64):
        pass
