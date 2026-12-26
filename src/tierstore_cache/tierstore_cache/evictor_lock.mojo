# =============================================================================
# evictor_lock.mojo: the directory lock that makes exactly one holder the
# evictor of a cache directory (the Rust release's `EvictorLock`,
# crates/tierstore-evict/src/lock.rs).
#
# `acquire` makes `<cache>/packs-v2` if it is missing, opens (making it if it
# is missing) `<cache>/packs-v2/.lock` and takes `flock(LOCK_EX)` on it
# without waiting. The lock belongs to the open file, so a second `acquire`
# in this process is refused as another process would be, until the first
# value is dropped.
#
# Every error raised here starts with `LockError:`.
# =============================================================================

from std.os import makedirs

from libc.fd_calls import FlockAnswer, FlockMode, flock_try
from libc.path_calls import lstat
from libc.posix_io import RawWriteFd

from .pack_layout import PACKS_DIR

comptime EVICTOR_LOCK = ".lock"


def _open_lock(path: String) raises -> RawWriteFd:
    """The lock file at `path`, made empty if it is missing. A file another
    evictor made between the look and the create is opened as it is, so the
    later of two evictors that start together is refused by the lock, not by
    the open."""
    try:
        if not lstat(path):
            try:
                return RawWriteFd.open_create_exclusive(path)
            except:
                # Made since the look: open the one that is there.
                pass
        return RawWriteFd.open_existing_append(path)
    except e:
        raise Error(String("LockError: opening ", path, ": ", String(e)))


def _take(file: RawWriteFd, path: String) raises -> Bool:
    """Whether `file` took `flock(LOCK_EX)` without waiting."""
    try:
        return flock_try(file.raw(), FlockMode.EXCLUSIVE) == FlockAnswer.TAKEN
    except e:
        raise Error(String("LockError: locking ", path, ": ", String(e)))


struct EvictorLock(Movable):
    """The lock of `<cache>/packs-v2/.lock`, held while the value lives."""

    var _path: String
    var _file: RawWriteFd

    def __init__(out self, *, var _path: String, var _file: RawWriteFd):
        """Private (`EvictorLock.acquire` is the way in): it takes a file
        whose lock it does not check."""
        self._path = _path^
        self._file = _file^

    @staticmethod
    def acquire(cache_dir: String) raises -> EvictorLock:
        """Takes the lock of the cache in `cache_dir`, making `packs-v2` and
        the lock file if they are missing. A lock another open file holds is
        refused at once; a directory that cannot be made and a lock file that
        cannot be opened are refused, naming the path."""
        var dir = String(cache_dir, "/", PACKS_DIR)
        try:
            makedirs(dir, exist_ok=True)
        except e:
            raise Error(String("LockError: making ", dir, ": ", String(e)))
        var path = String(dir, "/", EVICTOR_LOCK)
        var file = _open_lock(path)
        if not _take(file, path):
            raise Error(String("LockError: locking ", path, ": another holder has the lock"))
        return EvictorLock(_path=path^, _file=file^)

    def path(self) -> String:
        """The lock file."""
        return self._path.copy()
