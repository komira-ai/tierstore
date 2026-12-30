# =============================================================================
# test_host.mojo: the host a check of a node file is made on, read from the
# files the program is given: the memory of the host (`MemTotal` of a
# meminfo file), its accounts (a passwd and a group file) and the state
# directory the service manager made. The tests write those files in their
# own scratch directory; nothing here reads the host's own files.
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from runtime_paths import test_tmpdir

from tierstore_cli import HostFiles, host_from, mem_total_bytes


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def _dir(name: String) raises -> String:
    var dir = String(test_tmpdir(), "/cli_host_", name)
    makedirs(dir, exist_ok=True)
    return dir^


def test_the_memory_is_the_mem_total_of_the_meminfo_text() raises:
    """`MemTotal` in kB, wherever its line stands, is the memory in bytes;
    a text with no `MemTotal`, or one that is not a whole number of kB, gives
    0, which the check reads as a host of unknown memory. Catches: the
    available memory taken for the host's, which refuses pools on a busy
    host that fit an idle one, or a number in kB read as bytes."""
    assert_equal(mem_total_bytes("MemTotal:       16318412 kB\nMemFree:  12 kB\n"), UInt64(16318412) * 1024)
    assert_equal(mem_total_bytes("MemFree: 12 kB\nMemTotal: 4 kB\n"), UInt64(4096))
    assert_equal(mem_total_bytes("MemTotal: 4 kB"), UInt64(4096))
    assert_equal(mem_total_bytes("MemFree: 12 kB\n"), UInt64(0))
    assert_equal(mem_total_bytes(""), UInt64(0))
    assert_equal(mem_total_bytes("MemTotal: four kB\n"), UInt64(0))
    assert_equal(mem_total_bytes("MemTotal: 4 MB\n"), UInt64(0))
    assert_equal(mem_total_bytes("MemTotal:\n"), UInt64(0))
    assert_equal(mem_total_bytes("MemAvailable: 9 kB\n"), UInt64(0))
    assert_equal(mem_total_bytes("MemTotal: 99999999999999999999 kB\n"), UInt64(0))


def test_the_host_is_read_from_the_files_it_is_given() raises:
    """The host has the memory of its meminfo file, the accounts of its passwd
    and group files, and the first directory of the state directory the
    service manager names (systemd separates several with `:`), and none
    when that first one is empty or relative. Catches: a check that resolves
    `fs.owner` against no accounts, that takes a state directory list for one
    path, or that puts the hand-over socket under a relative directory."""
    var dir = _dir("read")
    var files = HostFiles(String(dir, "/meminfo"), String(dir, "/passwd"), String(dir, "/group"))
    _write(files.meminfo, "MemTotal: 8 kB\n")
    _write(files.passwd, "tierstore:x:991:992::/:/usr/sbin/nologin\n")
    _write(files.group, "tierstore:x:992:\n")
    var host = host_from(files, "/var/lib/tierstore:/var/lib/other")
    assert_equal(host.memory_bytes, UInt64(8192))
    assert_equal(host.state_dir, "/var/lib/tierstore")
    assert_equal(host.users.id_of("tierstore").value(), UInt32(991))
    assert_equal(host.groups.id_of("tierstore").value(), UInt32(992))
    assert_false(host.users.id_of("root"))
    assert_equal(host_from(files, "relative/dir:/var/lib/tierstore").state_dir, "")
    assert_equal(host_from(files, ":/var/lib/tierstore").state_dir, "")


def test_a_host_whose_files_cannot_be_read_knows_nothing() raises:
    """With none of the files there, the host has unknown memory (0), no
    accounts and, given none, no state directory. Catches: a check that
    fails on a host with no meminfo file (macOS) instead of skipping the
    host's memory."""
    var dir = _dir("absent")
    var host = host_from(HostFiles(String(dir, "/meminfo"), String(dir, "/passwd"), String(dir, "/group")), "")
    assert_equal(host.memory_bytes, UInt64(0))
    assert_equal(host.state_dir, "")
    assert_false(host.users.id_of("tierstore"))
    var system = HostFiles.system()
    assert_equal(system.meminfo, "/proc/meminfo")
    assert_equal(system.passwd, "/etc/passwd")
    assert_equal(system.group, "/etc/group")


def main() raises:
    test_the_memory_is_the_mem_total_of_the_meminfo_text()
    test_the_host_is_read_from_the_files_it_is_given()
    test_a_host_whose_files_cannot_be_read_knows_nothing()
