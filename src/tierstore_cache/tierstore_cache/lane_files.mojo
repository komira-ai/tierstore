# =============================================================================
# lane_files.mojo: the lane files of an outbox directory, and the calls on
# them whose order the lanes decide (the Rust release's
# crates/tierstore/src/server/outbox/files.rs, without the calls for the
# node's id file): written in place, synced with `fdatasync`, made and named
# ahead of need, and removed once every record in them has passed. Beside them
# is the outbox's floor (outbox_floor.mojo), replaced whole.
#
#   LaneName       `<20 digits>.lane`: numbers only grow, so no file is ever
#                  written after a restart.
#   LaneFiles      the calls: list, create, len, read_at, write_at,
#                  sync_data, sync_dir, make_dir, remove, read_floor,
#                  write_floor. Each raises a `LaneIoError`, whose `kind`
#                  says the three things a caller tells apart (not found,
#                  already exists, anything else) and whose text is the
#                  system's.
#   DirLaneFiles   the directory on the local disk. Its calls are komira's
#                  `libc` (`openat`, `fdatasync`, `renameat`, `unlinkat`,
#                  `fsync_dir`, `list_dir`, `lstat`, `RawWriteFd`) except the
#                  two ranged calls: `read_at` and `write_at` open the file
#                  with the standard library's `open` and seek, because
#                  komira's `libc` has no positional read, and its positional
#                  write (`RawWriteFd.pwrite_at`) is only on a descriptor
#                  opened to append or to truncate.
#
# Where this differs from the Rust release's `DirLaneFiles`:
#   - `sync_data` and `sync_dir` are komira's `fdatasync` and `fsync_dir`,
#     which are `fsync(2)` on macOS; the Rust release asks the disk to flush
#     (`F_FULLFSYNC`) there. komira's `libc` has no such call, so on macOS a
#     synced lane file has the weaker guarantee of `fsync(2)`.
#   - `list` fails for a directory that holds an entry whose name is not
#     UTF-8 (komira's `list_dir` refuses it), where the Rust release skips
#     such an entry.
#
# The in-memory implementation that can crash is lane_fake_fs.mojo
# (`MemLaneFs`). Every call does blocking I/O on a real file system.
# =============================================================================

from libc.at_calls import OpenFlags, at_cwd, openat, renameat, unlinkat
from libc.dir_walk import list_dir
from libc.fd_calls import fdatasync
from libc.path_calls import FileKind, FileStat, lstat
from libc.posix_io import RawWriteFd, fsync_dir
from libc.sys_error import Errno, SysError
from std.io import RawFileDescriptor
from std.os import makedirs

comptime LANE_NAME_DIGITS: Int = 20
"""The digits of a lane file's number in its name."""

comptime LANE_NAME_SUFFIX = ".lane"
"""What follows the digits in a lane file's name."""

# The name of the floor file, and of the file a new floor is written to
# before it is renamed over it.
comptime _FLOOR = "floor"
comptime _FLOOR_NEW = "floor.new"


struct LaneName(Comparable, Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A lane file, `<20 digits>.lane` in the outbox directory. Numbers only
    grow: a start numbers its new files after the highest it finds, so no file
    is ever written after a restart."""

    var value: UInt64

    def __init__(out self, value: UInt64):
        self.value = value

    @staticmethod
    def parse(name: String) -> Optional[LaneName]:
        """The lane file a directory entry names, or none for any other name:
        twenty ASCII digits that fit a u64 and `.lane`."""
        var b = name.as_bytes()
        var suffix = String(LANE_NAME_SUFFIX).as_bytes()
        if len(b) != LANE_NAME_DIGITS + len(suffix):
            return None
        for i in range(len(suffix)):
            if b[LANE_NAME_DIGITS + i] != suffix[i]:
                return None
        var most = UInt64(0xFFFFFFFFFFFFFFFF)
        var v = UInt64(0)
        for i in range(LANE_NAME_DIGITS):
            if b[i] < 48 or b[i] > 57:
                return None
            var digit = UInt64(b[i] - 48)
            if v > (most - digit) // 10:
                return None
            v = v * 10 + digit
        return LaneName(v)

    def __eq__(self, other: LaneName) -> Bool:
        return self.value == other.value

    def __ne__(self, other: LaneName) -> Bool:
        return self.value != other.value

    def __lt__(self, other: LaneName) -> Bool:
        return self.value < other.value

    def __le__(self, other: LaneName) -> Bool:
        return self.value <= other.value

    def __gt__(self, other: LaneName) -> Bool:
        return self.value > other.value

    def __ge__(self, other: LaneName) -> Bool:
        return self.value >= other.value

    def write_to[W: Writer](self, mut writer: W):
        """The file's name: the number in 20 digits, then `.lane`."""
        var digits = List[UInt8](length=LANE_NAME_DIGITS, fill=UInt8(48))
        var v = self.value
        var at = LANE_NAME_DIGITS - 1
        while v > 0:
            digits[at] = UInt8(48) + UInt8(v % 10)
            v = v // 10
            at -= 1
        writer.write(String(unsafe_from_utf8=Span(digits)), LANE_NAME_SUFFIX)


struct LaneIoKind(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a failed call on a lane file says beyond its text: that the file
    or directory is not there, that the file is, or neither."""

    var _id: UInt8

    comptime NOT_FOUND = LaneIoKind(id=UInt8(0))
    comptime ALREADY_EXISTS = LaneIoKind(id=UInt8(1))
    comptime OTHER = LaneIoKind(id=UInt8(2))

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: LaneIoKind) -> Bool:
        return self._id == other._id

    def __ne__(self, other: LaneIoKind) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """`not found`, `already exists` or `other`."""
        if self._id == 0:
            writer.write("not found")
        elif self._id == 1:
            writer.write("already exists")
        else:
            writer.write("other")


struct LaneIoError(Copyable, Movable, Writable):
    """A call on a lane file that failed (the Rust release's `io::Error`):
    `kind` and the system's `text`, which is all it writes."""

    var kind: LaneIoKind
    var text: String

    def __init__(out self, kind: LaneIoKind, text: String):
        self.kind = kind
        self.text = text.copy()

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.text)


trait LaneFiles(Movable, Deinitable):
    """The calls on the lane files of one outbox directory. Implementations:
    `DirLaneFiles` (the directory on the local disk) and, in the tests,
    `MemLaneFs`, which keeps the durable and the volatile bytes apart and can
    crash. Every call does blocking I/O on a real file system."""

    def list(mut self) raises LaneIoError -> List[LaneName]:
        """The lane files of the directory, in order of name. Any other entry
        is left out; `DirLaneFiles` fails instead for an entry whose name is
        not UTF-8."""
        ...

    def create(mut self, name: LaneName) raises LaneIoError:
        """Makes `name` an empty file; raises `ALREADY_EXISTS` when it exists.
        The name is durable only after `sync_dir`."""
        ...

    def len(mut self, name: LaneName) raises LaneIoError -> UInt64:
        """The length of `name`."""
        ...

    def read_at(mut self, name: LaneName, offset: UInt64, length: Int) raises LaneIoError -> List[UInt8]:
        """Up to `length` bytes of `name` from `offset`: fewer only where the
        file ends."""
        ...

    def write_at(mut self, name: LaneName, offset: UInt64, bytes: List[UInt8]) raises LaneIoError:
        """Writes `bytes` at `offset` of `name` (`pwrite`)."""
        ...

    def sync_data(mut self, name: LaneName) raises LaneIoError:
        """Makes the bytes of `name` durable (`fdatasync`; `DirLaneFiles` is
        `fsync(2)` on macOS, not `F_FULLFSYNC`)."""
        ...

    def sync_dir(mut self) raises LaneIoError:
        """Makes the directory's entries durable (`fsync` of the directory;
        `DirLaneFiles` does no `F_FULLFSYNC` on macOS)."""
        ...

    def make_dir(mut self) raises LaneIoError:
        """Makes the outbox directory and its parents when they are not there,
        and makes each one made durable in its parent."""
        ...

    def remove(mut self, name: LaneName) raises LaneIoError:
        """Removes `name`, whose records have all passed. The removal is
        durable only after `sync_dir`; a removal a crash undoes leaves a file
        whose records the floor drops at the next replay."""
        ...

    def read_floor(mut self) raises LaneIoError -> Optional[List[UInt8]]:
        """The bytes of the floor file, or none when there is none."""
        ...

    def write_floor(mut self, bytes: List[UInt8]) raises LaneIoError:
        """Replaces the floor file with `bytes`, durably and whole: a crash
        leaves the old floor or the new one, never a part of either."""
        ...


def _text(e: Error) -> String:
    return String(e)


def _from_sys(e: SysError) -> LaneIoError:
    """The error of a failed system call, with the kind its errno gives."""
    var kind = LaneIoKind.OTHER
    if e.errno == Errno.ENOENT:
        kind = LaneIoKind.NOT_FOUND
    elif e.errno == Errno.EEXIST:
        kind = LaneIoKind.ALREADY_EXISTS
    return LaneIoError(kind, String(e))


def _not_found(path: String) -> LaneIoError:
    return LaneIoError(LaneIoKind.NOT_FOUND, String(path, ": No such file or directory"))


def _stat(path: String) raises LaneIoError -> FileStat:
    """What `lstat(2)` says of `path`; `NOT_FOUND` when nothing is there."""
    var found = Optional[FileStat]()
    try:
        found = lstat(path)
    except e:
        raise LaneIoError(LaneIoKind.OTHER, String(path, ": ", _text(e)))
    if not found:
        raise _not_found(path)
    return found.value()


def _exists(path: String) -> Bool:
    try:
        return Bool(lstat(path))
    except:
        return False


def _read_range(path: String, offset: Int, length: Int) raises -> List[UInt8]:
    """`length` bytes of the file `path` from `offset`; fewer where it ends."""
    var out = List[UInt8](length=length, fill=UInt8(0))
    var got = 0
    with open(path, "r") as file:
        _ = file.seek(offset, 0)
        var reader = RawFileDescriptor(file)
        var n = 1
        while got < length and n > 0:
            n = Int(reader.read_bytes(Span(out)[got:length]))
            got += n
    out.resize(got, UInt8(0))
    return out^


def _write_range(path: String, offset: Int, bytes: List[UInt8]) raises:
    """Writes `bytes` at `offset` of the file `path`, which is there, without
    changing the rest of it."""
    with open(path, "rw") as file:
        _ = file.seek(offset, 0)
        file.write_bytes(Span(bytes))


def _sync_file(path: String) raises:
    """`fdatasync` of the file `path`, opened for the call."""
    var fd = openat(at_cwd(), path, OpenFlags.WRITE_ONLY)
    fdatasync(fd.raw())
    _ = fd^


def _parent(path: String) -> String:
    """The directory `path` is in: `/` for a name in the root, nothing for a
    name with no `/`."""
    var b = path.as_bytes()
    var slash = -1
    for i in range(len(b)):
        if b[i] == 47:
            slash = i
    var inside = String(unsafe_from_utf8=b[: max(slash, 0)])
    return String() if slash < 0 else (String("/") if slash == 0 else inside^)


def _read_whole(path: String) raises -> List[UInt8]:
    var bytes = List[UInt8]()
    with open(path, "r") as file:
        bytes = file.read_bytes()
    return bytes^


def _replace_whole(new_path: String, path: String, bytes: List[UInt8]) raises:
    """Writes `bytes` to `new_path`, syncs them, and renames it over `path`."""
    var fd = RawWriteFd.open_truncate(new_path)
    fd.write_bytes(Span(bytes))
    fdatasync(fd.raw())
    fd.close()
    renameat(at_cwd(), new_path, at_cwd(), path)


struct DirLaneFiles(Copyable, LaneFiles):
    """The lane files of a directory of the local file system, each opened for
    the one call. The directory is made by the outbox's owner (`make_dir`)."""

    var _dir: String

    def __init__(out self, dir: String):
        """The lane files of `dir`, an absolute path."""
        self._dir = dir.copy()

    def path(self, name: LaneName) -> String:
        """The path of the lane file `name`."""
        return String(self._dir, "/", name)

    def list(mut self) raises LaneIoError -> List[LaneName]:
        var names = List[LaneName]()
        var stat = _stat(self._dir)
        if stat.kind != FileKind.DIRECTORY:
            raise LaneIoError(LaneIoKind.OTHER, String(self._dir, ": Not a directory"))
        try:
            # `list_dir` answers in order of name, and a lane file's number has
            # as many digits as any other, so this is the order of the numbers.
            var entries = list_dir(self._dir)
            for i in range(len(entries)):
                var named = LaneName.parse(entries[i].path)
                if named:
                    names.append(named.value())
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(self._dir, ": ", _text(e)))
        return names^

    def create(mut self, name: LaneName) raises LaneIoError:
        try:
            _ = openat(
                at_cwd(),
                self.path(name),
                OpenFlags.WRITE_ONLY | OpenFlags.CREATE | OpenFlags.EXCLUSIVE,
                0o644,
            )
        except e:
            raise _from_sys(e)

    def len(mut self, name: LaneName) raises LaneIoError -> UInt64:
        return UInt64(_stat(self.path(name)).size)

    def read_at(mut self, name: LaneName, offset: UInt64, length: Int) raises LaneIoError -> List[UInt8]:
        var path = self.path(name)
        var size = UInt64(_stat(path).size)
        var n = 0
        if offset < size:
            n = Int(min(UInt64(length), size - offset))
        if n == 0:
            return List[UInt8]()
        try:
            return _read_range(path, Int(offset), n)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(path, ": ", _text(e)))

    def write_at(mut self, name: LaneName, offset: UInt64, bytes: List[UInt8]) raises LaneIoError:
        var path = self.path(name)
        _ = _stat(path)
        try:
            _write_range(path, Int(offset), bytes)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(path, ": ", _text(e)))

    def sync_data(mut self, name: LaneName) raises LaneIoError:
        var path = self.path(name)
        _ = _stat(path)
        try:
            _sync_file(path)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(path, ": ", _text(e)))

    def sync_dir(mut self) raises LaneIoError:
        _ = _stat(self._dir)
        try:
            fsync_dir(self._dir)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(self._dir, ": ", _text(e)))

    def make_dir(mut self) raises LaneIoError:
        # The directories this call makes: the path and its ancestors that are
        # not there, the outermost last.
        var made = List[String]()
        var at = self._dir.copy()
        while at.byte_length() > 0 and not _exists(at):
            made.append(at.copy())
            at = _parent(at)
        try:
            makedirs(self._dir, exist_ok=True)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(self._dir, ": ", _text(e)))
        # Each one made is named in its parent: the parent is synced, the
        # outermost first. The directory is absolute (the configuration's
        # check), so each one made has a parent.
        for i in range(len(made) - 1, -1, -1):
            var parent = _parent(made[i])
            try:
                fsync_dir(parent)
            except e:
                raise LaneIoError(LaneIoKind.OTHER, String(parent, ": ", _text(e)))

    def remove(mut self, name: LaneName) raises LaneIoError:
        try:
            unlinkat(at_cwd(), self.path(name), False)
        except e:
            raise _from_sys(e)

    def read_floor(mut self) raises LaneIoError -> Optional[List[UInt8]]:
        var path = String(self._dir, "/", _FLOOR)
        var found = Optional[FileStat]()
        try:
            found = lstat(path)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(path, ": ", _text(e)))
        if not found:
            return None
        if found.value().kind != FileKind.REGULAR:
            raise LaneIoError(LaneIoKind.OTHER, String(path, ": Is not a regular file"))
        try:
            return _read_whole(path)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(path, ": ", _text(e)))

    def write_floor(mut self, bytes: List[UInt8]) raises LaneIoError:
        var new_path = String(self._dir, "/", _FLOOR_NEW)
        try:
            _replace_whole(new_path, String(self._dir, "/", _FLOOR), bytes)
        except e:
            raise LaneIoError(LaneIoKind.OTHER, String(new_path, ": ", _text(e)))
        self.sync_dir()
