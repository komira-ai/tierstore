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
# volume, and room on it (`make_room`: the cache on the stage's volume evicts
# to make it; the stage's bytes are no object of the cache).
#
# The room (the Rust release's `Room`, `LocalCache::room`): `make_room(bytes)`
# asks that `bytes` be free on the stage's volume, the store's kept free bytes
# and a write's length (put_store.mojo), and gives the bytes the cache freed
# for it. A volume that already has them free, or does not say its free bytes,
# asks for none. Else the cache's `CacheRoom` (tierstore_cache's
# cache_room.mojo) removes whole unheld entries, least recently used first,
# until those removed had at least the bytes the volume lacks, once, or as
# many as it can: a held entry (an open tree's, a fill's) is never removed,
# and nothing else is asked. The room is the stage's only when the stage and
# the cache directory are on one volume (`share_room`, which the start that
# serves the put directory calls, as the Rust service shares the room of the
# cache and the read path only on one file system); a stage on another volume
# asks for no eviction. No start of the Mojo service serves the put directory
# yet: the one that composes the serving node calls `share_room`.
#
# `StageDir` is the system's. Where it differs from the Rust store:
#
#   - A write opens the file by its path and checks first that it is a regular
#     file (no link is followed), where the Rust store keeps the descriptor
#     its create opened: komira's libc writes at an offset only through a
#     descriptor it opened itself, write-only (`RawWriteFd`).
#   - A failed write is `IO` with the errno the Rust store's `io::Error`
#     keeps for a full volume (`ENOSPC`, on which the store asks for room and
#     writes once more) or a full quota (`EDQUOT`), and `EIO` for any other
#     (`failed_write`). The bytes go through komira's `write_all_fd`, which
#     says the errno of a failure; the file's own write says none.
#   - The free bytes are those an unprivileged process may take (`statvfs`'s
#     available), and the bytes a room freed are those the removed entries
#     had, counted in whole cells, as the cache's evictor counts them.
# =============================================================================

from std.collections import Optional
from std.io import RawFileDescriptor

from crypto import Sha256
from libc.at_calls import OpenFlags, at_cwd, openat, unlinkat
from libc.fd_write_all import write_all_fd
from libc.path_calls import FileKind, FileStat, lstat, statvfs
from libc.sys_error import Errno, SysError
from tierstore_cache import CacheRoom
from tstr_codec import TreeDigest
import log as log
from log import ArgStr

from .put_error import EDQUOT, EIO, ENOENT, ENOSPC, PutError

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

    def make_room(mut self, bytes: UInt64) -> UInt64:
        """Asks the cache on the stage's volume for room until `bytes` are
        free there, once; gives the bytes the cache freed (0 when it was
        asked for none)."""
        ...


def _io(e: Error) -> PutError:
    return PutError.io(EIO, String(e))


def failed_write(e: SysError) -> PutError:
    """The refusal of a write that failed with `e`: `IO` with `ENOSPC` for a
    full volume and `EDQUOT` for a full quota, as the Rust store keeps them
    (the store makes room for the one), and `EIO` for any other failure."""
    if e.errno == Errno.ENOSPC:
        return PutError.io(ENOSPC, String(e))
    if e.errno == Errno.EDQUOT:
        return PutError.io(EDQUOT, String(e))
    return PutError.io(EIO, String(e))


def write_file_at(path: String, offset: UInt64, bytes: Span[UInt8, _]) raises PutError:
    """Writes all of `bytes` at `offset` of the file at `path`; a failed
    write is `failed_write`'s refusal, and a failed open or seek `EIO`."""
    var file: FileHandle
    try:
        file = open(path, "rw")
        _ = file.seek(Int(offset), 0)
    except e:
        raise _io(e)
    # The handle's descriptor, written through komira's `write_all_fd`, which
    # says the errno of a failed write; the handle's own write says none
    # (it stops the process). The handle holds the descriptor open until it
    # is closed below.
    try:
        _ = write_all_fd(RawFileDescriptor(file)._raw(), bytes, path)
    except e:
        raise failed_write(e)
    try:
        file^.close()
    except e:
        raise _io(e)


def _nearest_device(path: String) raises -> Int:
    """The volume of `path`, or of its nearest ancestor that is there (a
    link is not followed): a stage not made yet is on its parent's."""
    var at = path
    while True:
        var found = lstat(at)
        if found:
            return found.value().device
        var cut = at.rfind("/").or_else(-1)
        if cut < 0:
            raise Error(String(path, ": neither it nor a directory above it is there"))
        at = String("/") if cut == 0 else String(at[byte=0:cut])


def share_room(stage: String, var room: CacheRoom) -> Optional[CacheRoom]:
    """`room` for the stage directory `stage`, when the stage (or the
    nearest directory above it, before it is made) is on the volume of the
    room's cache directory; none, said, when it is on another volume or the
    volumes cannot be read: the cache's eviction frees no byte there."""
    try:
        if _nearest_device(stage) == _nearest_device(room.directory()):
            return Optional(room^)
        log.warn["tierstore fs: no room from the cache for the put stage: {}", "tierstore_fs"](
            ArgStr(String(stage, " is on another volume than the cache at ", room.directory()))
        )
    except e:
        log.warn["tierstore fs: no room from the cache for the put stage: {}", "tierstore_fs"](ArgStr(String(e)))
    return None


struct StageDir(StageFiles):
    """The staged files of a directory of the system."""

    var _path: String
    var _buffer: List[UInt8]
    var _room: Optional[CacheRoom]

    def __init__(out self, path: String, var room: Optional[CacheRoom] = None):
        """The stage directory `path`, with the one buffer its hashes read
        through, and the room of the cache on its volume (`share_room`), if
        there is one."""
        self._path = path
        self._buffer = List[UInt8](length=READ_CHUNK, fill=0)
        self._room = room^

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
            # The descriptor is not kept: `OwnedFd` closes it when dropped.
            _ = openat(at_cwd(), path, flags, 0o600)
        except e:
            raise PutError.io(e.code, String(e))

    def write_at(mut self, id: UInt64, offset: UInt64, bytes: Span[UInt8, _]) raises PutError:
        # Between the check of `_regular` and the open of the write, nothing
        # but this process can put something else at the path: the store
        # makes the stage directory for this process alone (mode 0700).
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

    def make_room(mut self, bytes: UInt64) -> UInt64:
        # A volume that does not say its free bytes asks for none, as the
        # Rust cache's room does not.
        var free: UInt64
        try:
            free = self.free_bytes()
        except e:
            log.warn["tierstore fs: no room asked for the put stage: {}", "tierstore_fs"](ArgStr(String(e)))
            return 0
        return self.make_room_at(bytes, free)

    def make_room_at(mut self, bytes: UInt64, free: UInt64) -> UInt64:
        """`make_room` on a volume with `free` bytes free: the cache is asked
        for the bytes short of `bytes`, if any are and the stage has a room;
        gives the bytes it freed."""
        if not self._room or free >= bytes:
            return 0
        return self._room.value().free(bytes - free)
