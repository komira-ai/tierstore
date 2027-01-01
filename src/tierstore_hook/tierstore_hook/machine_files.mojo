# =============================================================================
# machine_files.mojo: the files of the real machine's ports, under a root (`/`
# on a host) so that a test gives the host a root of its own: the start markers
# of the instances, the state directory with its lock and its record, the
# programs and files a first install looks for, and the node's file (the Rust
# release's crates/tierstore/src/server/update_hook/machine/markers.rs,
# state.rs, lookup.rs and the `config` of host.rs).
#
# A marker is a regular file whose name is looked at with `lstat` and never
# followed; it is laid down with no-follow, and the directory is synced after a
# marker is made or removed. The state directory is made when it is absent
# (mode 0700, its missing parents 0755), then opened once, with no-follow and as
# a directory, and checked on that descriptor: owned by the hook's own user,
# mode exactly 0700. Every later open, the lock file, the record and its
# temporary file, the rename and the sync, is made relative to that descriptor,
# so a swap of the path after the check changes nothing. The record must be a
# regular file of the hook's user that no group or others can write. The lock is
# `flock` on a file of the directory, taken without waiting, held until `unlock`
# (and dropped by the kernel when the process ends, so a crashed step leaves
# none behind). Nothing here repairs a mode: a directory or a file that is not
# as it must be is refused.
#
# A function that fails raises an `Error` whose text is the fault; the port that
# called it says which port failed (`machine.mojo`).
# =============================================================================

from std.collections import Optional
from std.os import makedirs
from std.os.path import isfile

from libc.at_calls import OpenFlags, at_cwd, mkdirat, openat, renameat, unlinkat
from libc.fd_calls import FlockAnswer, FlockMode, fdatasync, flock_try, flock_unlock
from libc.fd_write_all import write_all_fd
from libc.file_calls import fstat
from libc.owned_fd import OwnedFd
from libc.path_calls import FileKind, FileStat, _valid_utf8, lstat
from libc.posix_io import fsync_dir
from libc.sys_error import Errno, SysError
from supervisor.proc_ffi import proc_read_avail, proc_wait_readable

from .plain import join_path
from .ports import Family, Instance

comptime CONFIG_MAX = 1048576
"""The most of a configuration file that is read; a larger one is an error."""
comptime LOCK_FILE = "lock"
"""The lock file, in the state directory."""
comptime STATE_FILE = "state.json"
"""The record, in the state directory."""
comptime CONFIG_STATE_FILE = "config-state.json"
"""The record of the config hook, in the same directory, under the same lock."""
comptime _MARKER_DIR_MODE = 0o700
comptime _MARKER_MODE = 0o644
comptime _STATE_DIR_MODE = 0o700
comptime _PARENT_MODE = 0o755
comptime _READ_CHUNK = 65536


def under(root: String, path: String) -> String:
    """`path` below `root`: an absolute path is taken as if the root were
    `/`."""
    var bytes = path.as_bytes()
    if len(bytes) > 0 and bytes[0] == 47:
        return join_path(root, String(path[byte=1:]))
    return join_path(root, path)


def read_all(fd: Int32, limit: Int) raises -> List[UInt8]:
    """The bytes of the file open as `fd`, from where it stands to its end.
    Raises when it is longer than `limit` bytes, or a read fails."""
    var out = List[UInt8]()
    var buf = List[UInt8](length=_READ_CHUNK, fill=UInt8(0))
    while True:
        var r = proc_read_avail(fd, buf, _READ_CHUNK)
        if r.bytes > 0:
            out.extend(Span[UInt8](buf)[0 : r.bytes])
            if len(out) > limit:
                raise Error(String("is larger than ", limit, " bytes"))
        elif r.eof:
            return out^
        elif r.would_block:
            _ = proc_wait_readable(fd, 100)
        else:
            raise Error("a read failed")


def sync_dir(path: String) raises:
    """Syncs the directory at `path`."""
    fsync_dir(path)


# ---------------------------------------------------------------- the markers


def marker_file(dir: String, family: Family, instance: Instance) -> String:
    """The path of the instance's marker in `dir`: the name
    `Family.marker_file` gives."""
    return join_path(dir, family.marker_file(instance))


def marker_present(dir: String, family: Family, instance: Instance) raises -> Bool:
    """Whether the instance's marker is there: a regular file. Something else
    at its name is an error, and a link is never followed."""
    var path = marker_file(dir, family, instance)
    var found = lstat(path)
    if not found:
        return False
    if found.value().kind != FileKind.REGULAR:
        raise Error(String("look at ", path, ": is not a regular file"))
    return True


def marker_set(dir: String, family: Family, instance: Instance) raises:
    """Lays down the instance's marker, making the directory (mode 0700, one
    level) when it is absent; one already there is no change. The file and the
    directory are synced."""
    _ = mkdirat(at_cwd(), dir, _MARKER_DIR_MODE)
    var path = marker_file(dir, family, instance)
    var fd = openat(
        at_cwd(), path, OpenFlags.WRITE_ONLY | OpenFlags.CREATE | OpenFlags.NO_FOLLOW, _MARKER_MODE
    )
    fdatasync(fd.raw())
    _ = fd^
    sync_dir(dir)


def marker_clear(dir: String, family: Family, instance: Instance) raises:
    """Removes the instance's marker; an absent one is no change. The
    directory is synced after a removal."""
    var path = marker_file(dir, family, instance)
    try:
        unlinkat(at_cwd(), path, False)
    except e:
        if e.errno == Errno.ENOENT:
            return
        raise e^
    sync_dir(dir)


# ----------------------------------------------------------------- the lookups


def program_dirs() -> List[String]:
    """The directories a program is looked for in, in order: the `PATH` of
    every program the hook runs."""
    return ["/usr/sbin", "/usr/bin", "/sbin", "/bin"]


def program_path(root: String, name: String) raises -> Optional[String]:
    """The path of the program `name` in the first of `program_dirs` that has
    a regular file of that name under `root`, or none. A directory that cannot
    be looked at is an error."""
    for dir in program_dirs():
        var path = join_path(dir, name)
        var found = lstat(under(root, path))
        if not found:
            continue
        var kind = found.value().kind
        if kind == FileKind.REGULAR:
            return Optional(path^)
        if kind == FileKind.SYMLINK:
            # A link to a program is a program: `metadata` follows it.
            var followed = _follows_to_file(under(root, path))
            if followed:
                return Optional(path^)
    return None


def _follows_to_file(path: String) -> Bool:
    """Whether `path`, with every link followed, is a regular file."""
    return isfile(path)


def path_exists(root: String, path: String) raises -> Bool:
    """Whether something is at `path` under `root` (a link is not followed)."""
    return Bool(lstat(under(root, path)))


# --------------------------------------------------------------- the node file


def read_config(root: String, path: String) raises -> Optional[String]:
    """The text of the node's file at `path` under `root`: at most
    `CONFIG_MAX` bytes of UTF-8. A file that is not there is none."""
    var at = under(root, path)
    if not lstat(at):
        return None
    var fd = openat(at_cwd(), at, OpenFlags.READ_ONLY)
    var bytes = read_all(fd.raw(), CONFIG_MAX)
    _ = fd^
    if not _valid_utf8(Span(bytes)):
        raise Error("stream did not contain valid UTF-8")
    return Optional(String(unsafe_from_utf8=Span(bytes)))


# ------------------------------------------------------------ the state directory


struct StateFiles(Movable):
    """The state directory `dir`, owned by `owner` (the user the hook runs as),
    with mode 0700: its lock and a record (`state.json`, or the file the
    config hook names)."""

    var _dir: String
    var _owner: UInt32
    var _record: String
    var _temp: String
    var _fd: Optional[OwnedFd]
    var _lock: Optional[OwnedFd]

    def __init__(out self, var dir: String, owner: UInt32, record: String = STATE_FILE):
        self._dir = dir^
        self._owner = owner
        self._record = record
        self._temp = String(record, ".tmp")
        self._fd = None
        self._lock = None

    def dir(self) -> String:
        """The directory's path."""
        return self._dir

    def _make_missing(self) raises:
        """Makes the directory when it is absent: mode 0700, and the parents
        that are missing 0755. A directory that is there, or a path that cannot
        be looked at, is left for the checks."""
        var found = Optional[FileStat]()
        try:
            found = lstat(self._dir)
        except:
            return
        if found:
            return
        var bytes = self._dir.as_bytes()
        var slash = 0
        for i in range(len(bytes)):
            if bytes[i] == 47:
                slash = i
        var parent = String(self._dir[byte=0:slash]) if slash > 0 else String("/")
        makedirs(parent, _PARENT_MODE, exist_ok=True)
        _ = mkdirat(at_cwd(), self._dir, _STATE_DIR_MODE)

    def _open_checked(self) raises -> OwnedFd:
        """Opens the directory without following a link and checks what was
        opened."""
        self._make_missing()
        var fd: OwnedFd
        try:
            fd = openat(at_cwd(), self._dir, OpenFlags.READ_ONLY | OpenFlags.DIRECTORY | OpenFlags.NO_FOLLOW)
        except e:
            var link = lstat(self._dir)
            if link and link.value().kind == FileKind.SYMLINK:
                raise Error(String(self._dir, " is a symbolic link"))
            if e.errno == Errno.ENOTDIR:
                raise Error(String(self._dir, " is not a directory"))
            raise Error(String(e))
        var stat = fstat(fd.raw())
        if stat.uid != self._owner:
            raise Error(
                String(self._dir, " is owned by user ", Int(stat.uid), ", not ", Int(self._owner))
            )
        if stat.mode != _STATE_DIR_MODE:
            raise Error(
                String(self._dir, " has mode ", _octal4(stat.mode), ", not ", _octal4(_STATE_DIR_MODE))
            )
        return fd^

    def _dir_fd(mut self) raises -> Int32:
        """The descriptor of the directory, opened and checked on first use;
        every later call, and every file of the directory, goes through this
        one descriptor."""
        if not self._fd:
            try:
                var fd = self._open_checked()
                self._fd = Optional(fd^)
            except e:
                raise Error(String("state directory: ", e))
        return self._fd.value().raw()

    def lock(mut self) raises -> Bool:
        """Takes the exclusive lock without waiting: false when another open
        file holds it. A lock this value holds is kept."""
        var dir = self._dir_fd()
        var file: OwnedFd
        try:
            file = openat(dir, LOCK_FILE, OpenFlags.READ_WRITE | OpenFlags.CREATE | OpenFlags.NO_FOLLOW, 0o600)
        except e:
            raise Error(String("open ", join_path(self._dir, LOCK_FILE), ": ", e))
        var taken = FlockAnswer.TAKEN
        try:
            taken = flock_try(file.raw(), FlockMode.EXCLUSIVE)
        except e:
            raise Error(String("lock: ", e))
        if taken == FlockAnswer.HELD:
            return False
        self._lock = Optional(file^)
        return True

    def unlock(mut self):
        """Lets the lock go: it is unlocked before its descriptor is closed,
        for a program started meanwhile shares the open file until it execs."""
        if self._lock:
            try:
                flock_unlock(self._lock.value().raw())
            except:
                pass
            self._lock = None

    def _open_record(mut self, dir: Int32) raises -> Optional[OwnedFd]:
        """The record opened without following a link and checked: a regular
        file of the hook's user that no group or others can write; none when
        there is none."""
        var fd: OwnedFd
        try:
            fd = openat(dir, self._record, OpenFlags.READ_ONLY | OpenFlags.NO_FOLLOW)
        except e:
            if e.errno == Errno.ENOENT:
                return None
            raise Error(String(e))
        var stat = fstat(fd.raw())
        if stat.kind != FileKind.REGULAR:
            raise Error("is not a regular file")
        if stat.uid != self._owner:
            raise Error(String("is owned by user ", Int(stat.uid), ", not ", Int(self._owner)))
        if (stat.mode & 0o022) != 0:
            raise Error("can be written by a group or others")
        return Optional(fd^)

    def load(mut self) raises -> Optional[List[UInt8]]:
        """The bytes of the record, or none when there is none."""
        var dir = self._dir_fd()
        var path = join_path(self._dir, self._record)
        var fd = Optional[OwnedFd]()
        try:
            fd = self._open_record(dir)
        except e:
            raise Error(String("read ", path, ": ", e))
        if not fd:
            return None
        try:
            var bytes = read_all(fd.value().raw(), 1 << 40)
            _ = fd^
            return Optional(bytes^)
        except e:
            raise Error(String("read ", path, ": ", e))

    def save(mut self, bytes: Span[UInt8, _]) raises:
        """Replaces the record by `bytes`, whole: written to a temporary file
        beside it (one a crash left is removed first), synced, renamed over the
        record, and the directory synced. A record that the service could have
        written is not replaced."""
        var dir = self._dir_fd()
        var path = join_path(self._dir, self._record)
        try:
            _ = self._open_record(dir)
            self._write_temp(dir, bytes)
            renameat(dir, self._temp, dir, self._record)
            fdatasync(dir)
        except e:
            try:
                unlinkat(dir, self._temp, False)
            except:
                pass
            raise Error(String("write ", path, ": ", e))

    def _write_temp(self, dir: Int32, bytes: Span[UInt8, _]) raises:
        """Writes the temporary file anew, made exclusively and without
        following a link."""
        try:
            unlinkat(dir, self._temp, False)
        except:
            pass
        var fd = openat(
            dir,
            self._temp,
            OpenFlags.WRITE_ONLY | OpenFlags.CREATE | OpenFlags.EXCLUSIVE | OpenFlags.NO_FOLLOW,
            0o600,
        )
        _ = write_all_fd(fd.raw(), bytes, "state record")
        fdatasync(fd.raw())
        _ = fd^


def _octal4(mode: Int) -> String:
    """`mode` in octal, at least four digits, as `{:04o}` writes it."""
    var digits = String()
    var rest = mode
    if rest == 0:
        digits = "0"
    while rest > 0:
        digits = String(rest % 8, digits)
        rest //= 8
    while digits.byte_length() < 4:
        digits = String("0", digits)
    return digits^
