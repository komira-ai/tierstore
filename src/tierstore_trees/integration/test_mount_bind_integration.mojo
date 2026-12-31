# =============================================================================
# test_mount_bind_integration.mojo: the bind of `tierstore mount`, made for real
# =============================================================================
#
# The Mojo `BindMounter` (tierstore_trees/mount_system.mojo) makes the read-only
# bind of a tree's directory with the kernel's mount API; the Rust release's
# counterpart is the root-only test crates/tierstore/tests/mount_verb_integration.rs.
# The unit tests (tests/test_mount_system.mojo) cannot run it: attaching a mount
# needs CAP_SYS_ADMIN and must not touch the host. So this is a named target,
# `//src/tierstore_trees:mount_bind_integration`, not one of the package's
# `test_srcs`; `buck2 test //src/tierstore_trees:mount_bind_integration` runs it,
# as the farm lane (.github/workflows/farm.yml) does after its build.
#
# With CAP_SYS_ADMIN (read from `CapEff` of /proc/self/status, as komira's
# //src/libc:libc_kernel_integration does) each case first gives the main thread
# a mount namespace of its own (`unshare`) and makes every mount of it private
# (`mount_setattr` of the root, which komira applies to the whole tree: private,
# nosuid, nodev, nothing else cleared), and checks in the mount table that no
# mount of it is shared or a slave; only then does it attach anything. A bind
# made there cannot propagate to the host, and goes away with the process, so
# the host's mount table is never changed, whatever the outcome. The cases:
# the bind shows the source's files at the target and refuses a new file
# (EROFS), the unmount leaves the empty original directory and says it is not
# mounted, and a bind of a source that is not there attaches nothing.
#
# Without the capability, or when the namespace cannot be made private, a case
# prints `SKIP <test>: <reason>` and does nothing else: the bind is never made
# in a namespace that shares mounts with the host. On a system that is not
# Linux (macOS has no mount API, mount namespace or /proc) every case prints
# its `SKIP` line too, so the target needs no platform restriction.
# =============================================================================

from std.os import listdir, makedirs
from std.pathlib import Path
from std.sys.info import CompilationTarget
from std.testing import TestSuite, assert_equal, assert_false, assert_true

from libc.at_calls import OpenFlags, at_cwd, openat
from libc.mount_calls import MountAttrs, mount_setattr
from libc.namespaces import Namespace, unshare
from libc.path_calls import readlink
from tierstore_trees.mount_system import BindMounter
from tierstore_trees.testing import scratch

comptime _CAP_SYS_ADMIN = 21


def _skip_line(name: String, reason: String):
    print("SKIP " + name + ": " + reason)


def _read(path: String) raises -> String:
    with open(path, "r") as f:
        return f.read()


def _has_cap_sys_admin() raises -> Bool:
    """Whether CapEff of /proc/self/status has CAP_SYS_ADMIN."""
    for line in _read("/proc/self/status").split("\n"):
        var text = String(line)
        if text.startswith("CapEff:"):
            var digits = String(String(text[byte=7:]).strip())
            var value = UInt64(0)
            for b in digits.as_bytes():
                var c = Int(b)
                var d = c - 48 if c <= 57 else c - 87
                value = value * 16 + UInt64(d)
            return (value >> UInt64(_CAP_SYS_ADMIN)) & 1 == 1
    return False


def _private_namespace() raises -> String:
    """Gives the main thread a mount namespace of its own with every mount
    private, and returns "" when that is so, else the reason it could not be
    made (nothing is attached then)."""
    try:
        unshare(Namespace.MOUNT)
    except e:
        return "unshare of the mount namespace was refused: " + String(e)
    try:
        var root = openat(at_cwd(), "/", OpenFlags.DIRECTORY | OpenFlags.PATH)
        mount_setattr(root.raw(), MountAttrs(False, False))
        _ = root^
    except e:
        return "the mounts of the new namespace could not be made private: " + String(e)
    var table = _read("/proc/self/mountinfo")
    if table.find(" shared:").or_else(-1) >= 0 or table.find(" master:").or_else(-1) >= 0:
        return "a mount of the new namespace is still shared or a slave"
    return ""


def _source_and_target(tag: String) raises -> List[String]:
    """A source directory holding `a.txt` and `sub/b.txt`, and an empty target
    directory, under the test's scratch folder."""
    var base = scratch("bind_" + tag)
    var source = base + "/source"
    var target = base + "/target"
    makedirs(source + "/sub", exist_ok=True)
    makedirs(target, exist_ok=True)
    Path(source + "/a.txt").write_text("alpha")
    Path(source + "/sub/b.txt").write_text("beta")
    return [source, target]


def _refusal_of_a_new_file(at: String) raises -> String:
    """What the system says to a file created in the directory `at`."""
    try:
        var made = openat(at_cwd(), at + "/new", OpenFlags.CREATE | OpenFlags.WRITE_ONLY)
        _ = made^
    except e:
        return String(e)
    return "no error"


def test_a_bind_shows_the_tree_read_only_and_the_unmount_restores_the_empty_target() raises:
    """The bind shows the source's files at the target, refuses a new file
    there, and after the unmount the target is the empty original directory and
    not mounted. Catches a bind that attaches nothing, one that is writable, and
    an unmount that leaves the tree or the mount behind."""
    var why = _private_namespace()
    if why != "":
        _skip_line("test_a_bind_shows_the_tree_read_only_and_the_unmount_restores_the_empty_target", why)
        return
    var dirs = _source_and_target("shows")
    var source = dirs[0]
    var target = dirs[1]
    var mounter = BindMounter()
    assert_false(mounter.mounted(target), "nothing is mounted before the bind")
    assert_equal(len(listdir(target)), 0)
    mounter.bind(source, target)
    try:
        assert_true(mounter.mounted(target), "the target is a mount point after the bind")
        assert_equal(_read(target + "/a.txt"), "alpha")
        assert_equal(_read(target + "/sub/b.txt"), "beta")
        assert_true("EROFS (errno 30)" in _refusal_of_a_new_file(target), "a new file is refused as read-only")
        assert_true("EROFS (errno 30)" in _refusal_of_a_new_file(target + "/sub"), "and so one below it")
    finally:
        mounter.unmount(target)
    assert_false(mounter.mounted(target), "the target is not a mount point after the unmount")
    assert_equal(len(listdir(target)), 0)
    assert_equal(_refusal_of_a_new_file(target), "no error")
    assert_equal(len(listdir(source)), 3, "the source keeps its files and the unmount took none")


def test_a_bind_of_a_missing_source_attaches_nothing() raises:
    """A source directory that is not there is refused and nothing is mounted
    at the target. Catches a bind that attaches before it has checked its
    source."""
    var why = _private_namespace()
    if why != "":
        _skip_line("test_a_bind_of_a_missing_source_attaches_nothing", why)
        return
    var dirs = _source_and_target("missing")
    var mounter = BindMounter()
    var message = String("no error")
    try:
        mounter.bind(dirs[0] + "/not-there", dirs[1])
    except e:
        message = String(e)
    assert_true("ENOENT (errno 2)" in message, message)
    assert_false(mounter.mounted(dirs[1]))
    assert_equal(len(listdir(dirs[1])), 0)


def test_the_namespace_made_for_the_bind_is_its_own_and_private() raises:
    """After the setup the thread is in another mount namespace than the one the
    process started in, and no mount of it is shared. Catches a setup that
    leaves the bind able to reach the host."""
    var before = readlink("/proc/thread-self/ns/mnt")
    var why = _private_namespace()
    if why != "":
        _skip_line("test_the_namespace_made_for_the_bind_is_its_own_and_private", why)
        return
    var after = readlink("/proc/thread-self/ns/mnt")
    assert_false(after == before, "a new mount namespace")
    assert_equal(readlink("/proc/self/ns/mnt"), after, "the main thread, whose table /proc/self reads")
    var table = _read("/proc/self/mountinfo")
    assert_equal(table.find(" shared:").or_else(-1), -1)
    assert_equal(table.find(" master:").or_else(-1), -1)


def main() raises:
    # Everything that may raise is read before the suite exists: a suite must
    # end in `run()`.
    var admin = False
    var why = "needs CAP_SYS_ADMIN for a private mount namespace, which the process lacks"
    comptime if CompilationTarget.is_linux():
        admin = _has_cap_sys_admin()
    else:
        why = "the mount API, mount namespaces and /proc are Linux's; this system has none of them"
    var suite = TestSuite()
    if admin:
        suite.test[test_the_namespace_made_for_the_bind_is_its_own_and_private]()
        suite.test[test_a_bind_of_a_missing_source_attaches_nothing]()
        suite.test[test_a_bind_shows_the_tree_read_only_and_the_unmount_restores_the_empty_target]()
    else:
        _skip_line("test_the_namespace_made_for_the_bind_is_its_own_and_private", why)
        suite.test[test_the_namespace_made_for_the_bind_is_its_own_and_private]()
        suite.skip[test_the_namespace_made_for_the_bind_is_its_own_and_private]()
        _skip_line("test_a_bind_of_a_missing_source_attaches_nothing", why)
        suite.test[test_a_bind_of_a_missing_source_attaches_nothing]()
        suite.skip[test_a_bind_of_a_missing_source_attaches_nothing]()
        _skip_line("test_a_bind_shows_the_tree_read_only_and_the_unmount_restores_the_empty_target", why)
        suite.test[test_a_bind_shows_the_tree_read_only_and_the_unmount_restores_the_empty_target]()
        suite.skip[test_a_bind_shows_the_tree_read_only_and_the_unmount_restores_the_empty_target]()
    suite^.run()
