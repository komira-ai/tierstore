# =============================================================================
# gc_legacy_lock.mojo: the lock file `<cache>/.lock` that `tierstore gc legacy
# --apply` takes, as the Rust release's `try_take` takes it
# (crates/tierstore/src/server/lock.rs).
#
# `try_take` opens the file read-write, making it (mode 0600) if it is not
# there, without following a link in the last component, refuses (on Linux) a network
# file system (`flock` is not a promise between hosts there), takes an
# exclusive `flock` without waiting, and then looks again that the name still
# leads to the file it holds: a file removed and made again under the name is
# another file, and the lock on the old one would exclude nothing. `None`
# answers a lock another open file holds, or a name given to another file
# meanwhile.
#
# Where it differs from the Rust release: only `try_take` is ported (the
# waiting take and the hand-over belong to the start of a server, which this
# package does not run); an error carries komira's text of the failed call
# (`openat(...): ELOOP (errno 40)`), where Rust writes the operating system's
# (`Too many levels of symbolic links (os error 40)`); the lock is released by
# closing the file, which is what the Rust drop does after its unlock.
# =============================================================================

from std.collections import Optional
from std.sys.info import CompilationTarget

from libc.at_calls import OpenFlags, at_cwd, openat
from libc.fd_calls import FlockAnswer, FlockMode, flock_try
from libc.file_calls import fstat, fstatfs
from libc.owned_fd import OwnedFd
from libc.path_calls import FileStat, lstat

comptime LOCK_MODE = 0o600
"""The mode of a lock file this module makes."""


def is_network_fs(magic: Int) -> Bool:
    """Whether `magic`, the `f_type` of `statfs(2)`, is a file system whose
    `flock` is not exclusive between processes on other hosts, or not kept at
    all: NFS, SMB, CIFS, SMB2, Ceph, FUSE (sshfs, glusterfs, virtiofs),
    Lustre, GPFS, OCFS2, 9p and AFS."""
    return (
        magic == 0x6969
        or magic == 0x517B
        or magic == 0xFF534D42
        or magic == 0xFE534D42
        or magic == 0x00C36400
        or magic == 0x65735546
        or magic == 0x0BD00BD0
        or magic == 0x47504653
        or magic == 0x7461636F
        or magic == 0x01021997
        or magic == 0x5346414F
    )


def check_type(magic: Int, path: String) raises:
    """Refuses a lock file at `path` on a file system of type `magic` that is
    a network one, in the Rust release's words."""
    if is_network_fs(magic):
        raise Error(
            String(
                path,
                " is on a network file system (FUSE and cluster file systems included); a lock file must be on a local one",
            )
        )


struct CacheLock(Movable):
    """A lock file that is held while the value lives: the file stays open,
    and closing it frees the lock."""

    var _path: String
    var _file: OwnedFd

    def __init__(out self, *, var path: String, var file: OwnedFd):
        """Private (`try_take` is the way in): it takes a file whose lock it
        does not check."""
        self._path = path^
        self._file = file^

    def path(self) -> String:
        """The lock file."""
        return self._path.copy()

    def is_current(self) -> Bool:
        """Whether the name this lock was taken under still leads to the file
        that is held (the `fstat` of the descriptor against the `lstat` of the
        path): false if the file was replaced, turned into a link or removed,
        and false if either cannot be looked at, as in the Rust release."""
        var held: FileStat
        try:
            held = fstat(self._file.raw())
        except:
            return False
        var named: Optional[FileStat]
        try:
            named = lstat(self._path)
        except:
            return False
        if not named:
            return False
        return held.device == named.value().device and held.inode == named.value().inode


def _open_checked(path: String) raises -> OwnedFd:
    """The lock file at `path`, opened as `try_take` says, on a local file
    system."""
    var file: OwnedFd
    try:
        file = openat(at_cwd(), path, OpenFlags.READ_WRITE | OpenFlags.CREATE | OpenFlags.NO_FOLLOW, LOCK_MODE)
    except e:
        raise Error(String(e))
    # As in the Rust release, the type of the file system is looked at on
    # Linux alone, whose magic numbers `check_type` knows.
    comptime if CompilationTarget.is_linux():
        var magic: Int
        try:
            magic = fstatfs(file.raw()).magic
        except e:
            raise Error(String(e))
        check_type(magic, path)
    return file^


def try_take(path: String) raises -> Optional[CacheLock]:
    """Opens the lock file at `path` (making it, mode 0600, if it is not
    there) and tries the exclusive lock without waiting: the lock if this call
    holds it now, none if another open file holds it or the name was given to
    another file between the open and the lock. Raises what the system said of
    the file: it cannot be opened, it is a link, or it is on a network file
    system."""
    var file = _open_checked(path)
    var answer: FlockAnswer
    try:
        answer = flock_try(file.raw(), FlockMode.EXCLUSIVE)
    except e:
        raise Error(String(e))
    if answer != FlockAnswer.TAKEN:
        return None
    var taken = CacheLock(path=path, file=file^)
    if not taken.is_current():
        return None
    return taken^
