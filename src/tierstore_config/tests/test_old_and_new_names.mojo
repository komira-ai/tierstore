# =============================================================================
# test_old_and_new_names.mojo: a setting the Rust release takes under an old
# name and a new one loads to the same settings under either, and is refused
# when both give it.
#
# - The S3 front: `server.listen` (the form before [[interface]]) and an
#   [[interface]] of type "s3" with `addresses`.
# - The drain waits: the flags `--drain-lb-wait` and `--drain-deadline` of the
#   release before, and the keys `server.drain_lb_wait` and
#   `server.drain_deadline`.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import CheckRun, HostFacts, RunFlags, Settings, check_config_run, load_config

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


def _settings(file: String, dir: String, flags: RunFlags) raises -> Settings:
    return load_config(file, _host(dir), flags).settings.copy()


def test_server_listen_loads_as_an_s3_interface() raises:
    """`server.listen` with no [[interface]], and an s3 interface with the
    same address: the same settings, the address the front's. Catches the
    old name ignored (no front) or read to other settings."""
    var dir = _node_dir("names-listen")
    var old = _settings(_node(dir, 'listen = "127.0.0.1:0"\n', "", front=""), dir, RunFlags.none())
    var new = _settings(_node(dir, "", ""), dir, RunFlags.none())
    assert_equal(new.text("interface.s3.addresses"), '["127.0.0.1:0"]')
    assert_true(old == new, String("server.listen loads to\n", old, "and the interface to\n", new))


def test_the_drain_flags_load_as_the_drain_keys() raises:
    """`--drain-lb-wait 5s --drain-deadline 2m` and `drain_lb_wait = "5s"`,
    `drain_deadline = "2m"` in [server]: the same settings, 5000 and 120000
    milliseconds. Catches a flag dropped, or read in other units."""
    var dir = _node_dir("names-drain")
    var old = _settings(_node(dir, "", ""), dir, RunFlags(drain_lb_wait_ms=UInt64(5000), drain_deadline_ms=UInt64(120000)))
    var new = _settings(_node(dir, 'drain_lb_wait = "5s"\ndrain_deadline = "2m"\n', ""), dir, RunFlags.none())
    assert_equal(new.number("server.drain_lb_wait"), UInt64(5000))
    assert_equal(new.number("server.drain_deadline"), UInt64(120000))
    assert_true(old == new, String("the flags load to\n", old, "and the keys to\n", new))


def test_a_drain_flag_is_parsed_from_the_command_line() raises:
    """`--drain-lb-wait 5s` and `--drain-deadline=2m` on the command line of
    a check: exit 0. A bad duration is refused naming the flag. Catches the
    flags of the release before refused as unknown arguments."""
    var dir = _node_dir("names-args")
    var file = _node(dir, "", "")
    var args = List[String]()
    args.append("--config")
    args.append(file)
    args.append("--drain-lb-wait")
    args.append("5s")
    args.append("--drain-deadline=2m")
    args.append("--check-config")
    var run = check_config_run(args, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)
    args[3] = "five"
    run = check_config_run(args, _host(dir))
    assert_equal(run.stderr, 'tierstore: --drain-lb-wait: "five" is not a duration; use a number and ms, s, m or h, as in 15m\n')
    assert_equal(run.status, 2)


def test_a_setting_given_by_both_names_is_refused() raises:
    """`server.listen` beside an s3 interface on the same address, and a
    drain key beside its flag: each refused, naming what to remove. Catches
    one of the two silently winning."""
    var dir = _node_dir("names-both")
    var both = _node(dir, 'listen = "127.0.0.1:9300"\n', "", front='[[interface]]\ntype = "s3"\nparams = { addresses = ["127.0.0.1:9300"] }\n\n')
    var run = _check(both, _host(dir))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", both, ": interface[1].params: the address 127.0.0.1:9300 is already used by interface[0]\n"),
    )
    assert_equal(run.status, 2)
    var file = _node(dir, 'drain_lb_wait = "5s"\n', "")
    var args = List[String]()
    args.append("--config")
    args.append(file)
    args.append("--drain-lb-wait")
    args.append("5s")
    args.append("--check-config")
    run = check_config_run(args, _host(dir))
    assert_equal(
        run.stderr,
        String(
            "tierstore: config file ",
            file,
            ": server.drain_lb_wait: is set in the file and by --drain-lb-wait too; give it once, in the file\n",
        ),
    )
    assert_equal(run.status, 2)


def main() raises:
    test_server_listen_loads_as_an_s3_interface()
    test_the_drain_flags_load_as_the_drain_keys()
    test_a_drain_flag_is_parsed_from_the_command_line()
    test_a_setting_given_by_both_names_is_refused()
