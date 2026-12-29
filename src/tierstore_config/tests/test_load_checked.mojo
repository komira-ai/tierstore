# =============================================================================
# test_load_checked.mojo: `load_checked`, the load and the checks of
# `--check-config` for a start: the file it reads, the line it raises for
# each kind of refusal (the line `check_config_run` prints after
# `tierstore: `), and the notes of a file it keeps.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_true

from tierstore_config import HostFacts, RunFlags, load_checked

comptime GIB: UInt64 = 1 << 30


def _chmod_600(path: String) raises:
    var p = path
    # SAFETY: `p` owns the NUL-terminated path and lives past this
    # synchronous call; chmod(2) keeps no pointer to it.
    var rc = external_call["chmod", Int32](p.as_c_string_slice().unsafe_ptr(), UInt32(0o600))
    assert_equal(Int(rc), 0, String("chmod 0600 of ", path))


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def _node(name: String, server: String) raises -> String:
    """A cache node's file in a scratch directory, with its key files (mode
    0600) and `server` added to `[server]`; written to `<dir>/node.toml`."""
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(String(dir, "/cache"), exist_ok=True)
    var keys = List[String]()
    keys.append("access")
    keys.append("upstream")
    for key in keys:
        var path = String(dir, "/", key, ".key")
        _write(path, String("AKIDFIXTURE\nfixture-secret-of-", key, "\n"))
        _chmod_600(path)
    var file = String(dir, "/node.toml")
    _write(
        file,
        String(
            '[[interface]]\ntype = "s3"\nparams = { addresses = ["127.0.0.1:0"] }\n\n',
            "[server]\n",
            'proxy_id = "tierstore-node-1"\n',
            'bucket = "build-cas"\n',
            'access_key_file = "', dir, '/access.key"\n',
            server,
            "\n[local_cache]\n",
            'path = "', dir, '/cache"\n',
            'budget = "1GiB"\n',
            "\n[cold_store]\n",
            'kind = "s3"\n',
            'bucket = "build-cas"\n',
            'endpoint = "http://127.0.0.1:8333"\n',
            'credentials_file = "', dir, '/upstream.key"\n',
            "\n[[policy]]\n",
            'prefix = ""\n',
            "cache = true\n",
        ),
    )
    return file^


def _host(file: String) raises -> HostFacts:
    """This process as the host: the owner of the files it wrote."""
    return HostFacts(euid=UInt32(Int(stat(file).st_uid)), memory_bytes=64 * GIB)


def _refusal(file: String, host: HostFacts) raises -> String:
    try:
        _ = load_checked(file, host, RunFlags.none())
    except e:
        return String(e)
    return String("loaded")


def test_a_file_that_loads_and_passes_the_checks_keeps_its_notes() raises:
    """The settings of the file and the note of a key it ignores. Catches the
    checks' notes dropped, or the settings not those of the file."""
    var file = _node("lc-pass", 'grant_max_lifetime = "1h"\nio_lane_threads = 3\n')
    var loaded = load_checked(file, _host(file), RunFlags.none())
    assert_equal(loaded.settings.number("server.io_lane_threads"), UInt64(3))
    assert_equal(len(loaded.notes), 1)
    assert_equal(
        loaded.notes[0], "tierstore: server.grant_max_lifetime is ignored: the read grant was removed; use a presigned GET URL"
    )


def test_a_file_that_cannot_be_read_is_refused_with_its_path() raises:
    """Catches a missing file taken as an empty one."""
    var tmp = getenv("TEST_TMPDIR", "")
    var file = String(tmp, "/lc-none.toml")
    assert_equal(
        _refusal(file, HostFacts(euid=0, memory_bytes=0)),
        String("reading the config file ", file, ": No such file or directory (os error 2)"),
    )


def test_a_file_the_load_refuses_is_refused_with_its_path_and_key() raises:
    """The line `--check-config` prints for it. Catches a load refusal
    without the file's path."""
    var file = _node("lc-load", "io_lane_threads = 0\n")
    assert_equal(
        _refusal(file, _host(file)),
        String("config file ", file, ": server.io_lane_threads: 0 is not between 1 and 4096"),
    )


def test_a_file_the_checks_after_the_load_refuse_is_refused() raises:
    """A key file of another user. Catches a start that skips the checks
    `--check-config` makes after the load."""
    var file = _node("lc-check", "")
    var other = _host(file)
    other.euid = other.euid + 1
    var dir = String(file[byte = 0 : file.rfind("/")])
    assert_equal(
        _refusal(file, other),
        String("server.access_key_file ", dir, "/access.key: is not owned by the user the server runs as"),
    )


def main() raises:
    test_a_file_that_loads_and_passes_the_checks_keeps_its_notes()
    test_a_file_that_cannot_be_read_is_refused_with_its_path()
    test_a_file_the_load_refuses_is_refused_with_its_path_and_key()
    test_a_file_the_checks_after_the_load_refuse_is_refused()
