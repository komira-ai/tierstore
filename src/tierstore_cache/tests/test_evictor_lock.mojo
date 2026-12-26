# =============================================================================
# test_evictor_lock.mojo: the directory lock that makes one holder the
# evictor of a cache directory.
#
# It ports crates/tierstore-evict/tests/lock.rs:
#   - a_second_evictor_of_one_cache_is_refused_until_the_first_is_dropped
#   - a_cache_directory_that_is_a_file_is_an_error_naming_the_directory
#   - a_lock_path_that_cannot_be_opened_is_an_error_naming_it
# and proves, beyond them, that an `Evictor` holds the lock for its life.
# The refusal's cause is the lock's own text (`another holder has the lock`),
# where the Rust release writes the operating system's.
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_equal, assert_true

from libc.path_calls import lstat

from tierstore_cache.evictor import EvictConfig, Evictor
from tierstore_cache.evictor_lock import EVICTOR_LOCK, EvictorLock


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _acquire_error(cache_dir: String) raises -> String:
    try:
        var lock = EvictorLock.acquire(cache_dir)
        _ = lock^
    except e:
        return String(e)
    return String("acquired")


def test_a_second_acquire_is_refused_until_the_first_is_dropped() raises:
    """The lock file is `<cache>/packs-v2/.lock`; while one lock lives a
    second acquire of the same cache is refused at once with the exact text,
    and once the first is dropped the lock is taken again."""
    var dir = _scratch("evictor-lock")
    var first = EvictorLock.acquire(dir)
    var path = String(dir, "/packs-v2/", EVICTOR_LOCK)
    assert_equal(first.path(), path)
    assert_equal(
        _acquire_error(dir),
        String("LockError: locking ", path, ": another holder has the lock"),
    )
    _ = first^
    var again = EvictorLock.acquire(dir)
    assert_true(Bool(lstat(again.path())))
    _ = again^


def test_a_cache_directory_that_is_a_file_is_refused_naming_the_directory() raises:
    """A cache directory that is a file cannot hold `packs-v2`: the refusal
    names the directory that was being made."""
    var file = String(_scratch("evictor-lock-file"), "/cache")
    with open(file, "w") as f:
        f.write("")
    var refusal = _acquire_error(file)
    assert_true(
        refusal.startswith(String("LockError: making ", file, "/packs-v2: ")),
        String("unexpected: ", refusal),
    )


def test_a_lock_path_that_is_a_directory_is_refused_naming_the_path() raises:
    """A directory where the lock file goes cannot be opened as a lock: the
    refusal names the path."""
    var dir = _scratch("evictor-lock-dir")
    var lock = String(dir, "/packs-v2/", EVICTOR_LOCK)
    makedirs(lock, exist_ok=True)
    var refusal = _acquire_error(dir)
    assert_true(
        refusal.startswith(String("LockError: opening ", lock, ": ")),
        String("unexpected: ", refusal),
    )


def test_an_evictor_holds_the_lock_until_it_is_dropped() raises:
    """Making an `Evictor` takes the lock of the cache and keeps it: another
    acquire is refused while the evictor lives and succeeds after it."""
    var dir = _scratch("evictor-lock-evictor")
    var evictor = Evictor(EvictorLock.acquire(dir), EvictConfig.of(0), 0)
    assert_equal(
        _acquire_error(dir),
        String("LockError: locking ", dir, "/packs-v2/", EVICTOR_LOCK, ": another holder has the lock"),
    )
    _ = evictor^
    assert_equal(_acquire_error(dir), "acquired")


def main() raises:
    test_a_second_acquire_is_refused_until_the_first_is_dropped()
    test_a_cache_directory_that_is_a_file_is_refused_naming_the_directory()
    test_a_lock_path_that_is_a_directory_is_refused_naming_the_path()
    test_an_evictor_holds_the_lock_until_it_is_dropped()
    print("test_evictor_lock: PASS")
