# =============================================================================
# test_gc_legacy_lock.mojo: the lock file `<cache>/.lock` of `gc legacy
# --apply` (src/tierstore_cache/tierstore_cache/gc_legacy_lock.mojo), as the
# Rust release's `try_take` (crates/tierstore/src/server/lock.rs) takes it: made
# with mode 0600, never through a link, refused on a network file system,
# exclusive without waiting, and held only on the file the name still leads to.
# =============================================================================

from std.os import makedirs, remove
from std.testing import assert_equal, assert_true

from libc.at_calls import at_cwd, symlinkat
from libc.path_calls import lstat
from runtime_paths import test_tmpdir

from tierstore_cache.gc_legacy_lock import check_type, is_network_fs, try_take


def _dir(name: String) raises -> String:
    var dir = String(test_tmpdir(), "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _taken(path: String) raises -> Bool:
    var lock = try_take(path)
    var held = Bool(lock)
    _ = lock^
    return held


def _refusal(path: String) -> String:
    try:
        _ = try_take(path)
    except e:
        return String(e)
    return String("taken")


def test_a_lock_file_is_made_with_mode_0600_and_held_until_dropped() raises:
    """`try_take` makes a missing lock file with mode 0600, holds it so that a
    second take of the name is refused with none, and takes it again once the
    first is dropped. Catches a lock that excludes no one, or a file made
    readable to others."""
    var path = String(_dir("gc-lock-held"), "/.lock")
    var first = try_take(path)
    assert_true(Bool(first))
    assert_equal(first.value().path(), path)
    assert_equal(lstat(path).value().mode, 0o600)
    assert_true(not _taken(path))
    _ = first^
    assert_true(_taken(path))


def test_a_link_is_not_followed_to_a_lock_file() raises:
    """A link where the lock file goes is refused (the open does not follow
    it), and the file it leads to is not made. Catches a lock that is taken on
    the target of a link someone put there."""
    var dir = _dir("gc-lock-link")
    var target = String(dir, "/elsewhere")
    var path = String(dir, "/.lock")
    symlinkat(target, at_cwd(), path)
    var why = _refusal(path)
    assert_true("ELOOP" in why, why)
    assert_true(not lstat(target))


def test_a_lock_file_in_a_directory_that_is_not_there_is_refused() raises:
    """A lock file whose directory is missing is refused with the system's
    words and the directory is not made. Catches a lock that makes the cache
    directory."""
    var dir = String(_dir("gc-lock-missing"), "/cache")
    var why = _refusal(String(dir, "/.lock"))
    assert_true("ENOENT" in why, why)
    assert_true(not lstat(dir))


def test_a_network_file_system_is_refused_in_the_release_words() raises:
    """Each of the 11 file system types whose `flock` is no promise between
    hosts is refused with the Rust release's sentence naming the file; a local
    type (tmpfs, ext4, xfs, btrfs) and 0 are not. Catches a type missing from
    the list, or a local one refused."""
    var network = List[Int]()
    network.append(0x6969)
    network.append(0x517B)
    network.append(0xFF534D42)
    network.append(0xFE534D42)
    network.append(0x00C36400)
    network.append(0x65735546)
    network.append(0x0BD00BD0)
    network.append(0x47504653)
    network.append(0x7461636F)
    network.append(0x01021997)
    network.append(0x5346414F)
    assert_equal(len(network), 11)
    for i in range(len(network)):
        assert_true(is_network_fs(network[i]))
        var said = String()
        try:
            check_type(network[i], "/c/.lock")
        except e:
            said = String(e)
        assert_equal(
            said,
            "/c/.lock is on a network file system (FUSE and cluster file systems included); a lock file must be on a local one",
        )
    var local = List[Int]()
    local.append(0)
    local.append(0x01021994)
    local.append(0xEF53)
    local.append(0x58465342)
    local.append(0x9123683E)
    for i in range(len(local)):
        assert_true(not is_network_fs(local[i]))
        check_type(local[i], "/c/.lock")


def test_a_lock_is_not_current_once_its_name_leads_to_another_file() raises:
    """A lock is current while the name leads to the file that is held, and
    not once the file is removed, or removed and made again (another file
    under the same name). Catches a lock that is trusted on a file nothing
    else will look at."""
    var path = String(_dir("gc-lock-current"), "/.lock")
    var taken = try_take(path)
    var lock = taken.take()
    assert_true(lock.is_current())
    remove(path)
    assert_true(not lock.is_current())
    with open(path, "w") as file:
        file.write("")
    assert_true(not lock.is_current())
    _ = lock^


def main() raises:
    test_a_lock_file_is_made_with_mode_0600_and_held_until_dropped()
    test_a_link_is_not_followed_to_a_lock_file()
    test_a_lock_file_in_a_directory_that_is_not_there_is_refused()
    test_a_network_file_system_is_refused_in_the_release_words()
    test_a_lock_is_not_current_once_its_name_leads_to_another_file()
    print("test_gc_legacy_lock: PASS")
