# =============================================================================
# test_memory_limit.mojo: `--check-config` adds up the memory pools, the
# connection state and the tree-list budget (docs/design/mojo-tierstore.md,
# sections 3.4 and 3.5) and refuses a sum above `server.memory_limit` or
# above the memory the host reports.
#
# The node of these tests sizes each pool: 16 concurrent reads of two 1 MiB
# pieces (32 MiB), 8 read buffers of the cache of 1 MiB (8 MiB) and 32
# connections of 64 KiB (2 MiB): 44040192 bytes in all.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import CheckRun, HostFacts, check_config_run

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


comptime POOLS = "max_concurrent_reads = 16\nmax_connections = 32\n"
comptime SUM = 44040192


def _sized(dir: String, server: String) raises -> String:
    var file = _node(dir, String(POOLS, server), "")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    _write(file, text.replace('budget = "1GiB"\n', 'budget = "1GiB"\nread_buffers = 8\n'))
    return file^


def test_pools_that_fit_the_limit_exactly_are_accepted() raises:
    """A limit equal to the sum: exit 0, nothing printed. Catches a
    comparison that refuses the bound itself."""
    var dir = _node_dir("mem-equal")
    var run = _check(_sized(dir, String("memory_limit = ", SUM, "\n")), _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)


def test_pools_past_the_limit_are_refused() raises:
    """A limit one byte below the sum: exit 2 and the line giving the sum and
    the limit. Catches the limit not checked, or a sum that leaves a pool
    out (it would fit)."""
    var dir = _node_dir("mem-over")
    var file = _sized(dir, String("memory_limit = ", SUM - 1, "\n"))
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String(
            "tierstore: config file ", file, ": server.memory_limit: the memory pools add up to ",
            SUM, " bytes, more than the limit of ", SUM - 1, " bytes\n",
        ),
    )
    assert_equal(run.stdout, "")
    assert_equal(run.status, 2)


def test_the_limit_takes_a_size() raises:
    """`memory_limit = "42MiB"` is 44040192 bytes: accepted. Catches a limit
    read as a number only."""
    var dir = _node_dir("mem-size")
    var run = _check(_sized(dir, 'memory_limit = "42MiB"\n'), _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)


def test_pools_past_the_memory_of_the_host_are_refused() raises:
    """No limit, and a host whose memory is one byte below the sum: exit 2
    and the line giving both. The same host with the sum is accepted.
    Catches the host's memory not checked."""
    var dir = _node_dir("mem-host")
    var file = _sized(dir, "")
    var run = _check(file, _host(dir, memory_bytes=UInt64(SUM - 1)))
    assert_equal(
        run.stderr,
        String(
            "tierstore: config file ", file, ": server.memory_limit: the memory pools add up to ",
            SUM, " bytes, more than the ", SUM - 1, " bytes of memory this host has\n",
        ),
    )
    assert_equal(run.status, 2)
    run = _check(file, _host(dir, memory_bytes=UInt64(SUM)))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)


def test_a_host_whose_memory_is_unknown_is_held_to_the_limit_alone() raises:
    """A host that reports no memory (0: no procfs, as on macOS): the sum is
    checked against the limit alone. Catches every pool refused on such a
    host."""
    var dir = _node_dir("mem-unknown")
    var run = _check(_sized(dir, ""), _host(dir, memory_bytes=UInt64(0)))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)
    var file = _sized(dir, String("memory_limit = ", SUM - 1, "\n"))
    run = _check(file, _host(dir, memory_bytes=UInt64(0)))
    assert_equal(run.status, 2)


def test_the_defaults_are_counted() raises:
    """With no pool given, the defaults add up to 1.625 GiB and more (512
    reads of 2 MiB, 128 buffers of 1 MiB, 8192 connections of 64 KiB): a 1 GiB
    limit is refused. Catches a sum of only the keys the file gives."""
    var dir = _node_dir("mem-defaults")
    var file = _node(dir, 'memory_limit = "1GiB"\n', "")
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String(
            "tierstore: config file ", file, ": server.memory_limit: the memory pools add up to ",
            1744830464, " bytes, more than the limit of ", 1073741824, " bytes\n",
        ),
    )
    assert_equal(run.status, 2)


def main() raises:
    test_pools_that_fit_the_limit_exactly_are_accepted()
    test_pools_past_the_limit_are_refused()
    test_the_limit_takes_a_size()
    test_pools_past_the_memory_of_the_host_are_refused()
    test_a_host_whose_memory_is_unknown_is_held_to_the_limit_alone()
    test_the_defaults_are_counted()
