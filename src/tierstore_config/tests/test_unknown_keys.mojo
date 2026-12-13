# =============================================================================
# test_unknown_keys.mojo: a key neither release knows is warned about, word
# for word as the Rust release warns, and ignored.
#
# The warning is one line on standard error per key, sorted, each key once,
# printed only when the file loads; the run still exits 0 and prints nothing
# on standard output, so a key a later release adds is harmless.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import CheckRun, HostFacts, RunFlags, check_config_run, load_config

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


def _node_dir(name: String) raises -> String:
    """A scratch directory with the key files of a cache node (mode 0600)."""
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
    return dir^


comptime S3_FRONT = '[[interface]]\ntype = "s3"\nparams = { addresses = ["127.0.0.1:0"] }\n\n'


def _node(dir: String, server: String, rest: String, front: String = S3_FRONT) raises -> String:
    """The file of a cache node in `dir`: `front` first, then `[server]` with
    `server` added, and `rest` after the tables; written to `dir/node.toml`."""
    var text = String(
        front,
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
        rest,
    )
    var file = String(dir, "/node.toml")
    _write(file, text)
    return file^


def _host(dir: String, memory_bytes: UInt64 = 64 * GIB) raises -> HostFacts:
    """This process as the host: the owner of the files it writes, with
    `memory_bytes` of memory and no state directory."""
    var probe = String(dir, "/ids")
    _write(probe, "")
    return HostFacts(euid=UInt32(Int(stat(probe).st_uid)), memory_bytes=memory_bytes)


def _check(file: String, host: HostFacts) raises -> CheckRun:
    var args = List[String]()
    args.append("--config")
    args.append(file)
    args.append("--check-config")
    return check_config_run(args, host)


def test_each_unknown_key_is_warned_once_in_sorted_order() raises:
    """Three keys no release knows, given out of order (a key of [server], a
    table of its own, a key of [local_cache]): exit 0, nothing on standard
    output, and on standard error the three lines word for word, sorted.
    Catches a warning in other words than the Rust release's, keys in file
    order, and an unknown key refused instead of ignored."""
    var dir = _node_dir("unknown-sorted")
    var file = _node(dir, "later_knob = 1\n", "\n[later_table]\nx = 1\n")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    _write(file, text.replace('budget = "1GiB"\n', 'budget = "1GiB"\nzz_later = true\n'))
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String(
            "tierstore: config key later_table is not known to this release and is ignored\n",
            "tierstore: config key local_cache.zz_later is not known to this release and is ignored\n",
            "tierstore: config key server.later_knob is not known to this release and is ignored\n",
        ),
    )
    assert_equal(run.stdout, "")
    assert_equal(run.status, 0)


def test_a_key_of_two_entries_is_warned_once() raises:
    """The same unknown key in two [[policy]] entries is one line, without an
    index. Catches a warning per entry."""
    var dir = _node_dir("unknown-twice")
    var file = _node(dir, "", '\n[[policy]]\nprefix = "a/"\ncache = true\nlater = 1\n')
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    _write(file, text.replace('prefix = ""\ncache = true\n', 'prefix = ""\ncache = true\nlater = 2\n'))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "tierstore: config key policy.later is not known to this release and is ignored\n")
    assert_equal(run.status, 0)


def test_a_known_key_is_not_warned() raises:
    """Keys of the Rust release that the node file of the farm sets beyond the
    defaults are not warned about. Catches a key list that misses one."""
    var dir = _node_dir("unknown-none")
    var file = _node(dir, "s3_endpoint_attempts = 6\nmax_request_bytes = 536870912\n", "")
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)


def test_a_retired_trees_key_is_warned_once_and_changes_no_setting() raises:
    """A file that sets `trees.fill_concurrency`, which the Rust release
    retired (a preparation reads no file now), loads: exit 0, nothing on
    standard output, the one warning line on standard error, and the setting
    is not held, so the key changes nothing; a value the key's old range
    refused (0) loads too. Catches a retired key still read, or refused."""
    for value in ["3", "0"]:
        var dir = _node_dir(String("unknown-retired-", value))
        var file = _node(dir, "", String("\n[trees]\nfill_concurrency = ", value, "\n"))
        var run = _check(file, _host(dir))
        assert_equal(
            run.stderr,
            "tierstore: config key trees.fill_concurrency is not known to this release and is ignored\n",
        )
        assert_equal(run.stdout, "")
        assert_equal(run.status, 0)
        var settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
        assert_false(settings.has("trees.fill_concurrency"))
        assert_equal(settings.number("trees.max_placements"), UInt64(1024))


def test_no_warning_is_printed_when_the_file_is_refused() raises:
    """An unknown key in a file that is refused for another reason: only the
    refusal is printed, as the Rust release prints it. Catches warnings
    printed before the load ends."""
    var dir = _node_dir("unknown-refused")
    var file = _node(dir, "later_knob = 1\n", "")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    _write(file, text.replace('bucket = "build-cas"\naccess_key_file', 'access_key_file'))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, String("tierstore: config file ", file, ": server.bucket: it is needed\n"))
    assert_equal(run.status, 2)


def main() raises:
    test_each_unknown_key_is_warned_once_in_sorted_order()
    test_a_key_of_two_entries_is_warned_once()
    test_a_known_key_is_not_warned()
    test_a_retired_trees_key_is_warned_once_and_changes_no_setting()
    test_no_warning_is_printed_when_the_file_is_refused()
