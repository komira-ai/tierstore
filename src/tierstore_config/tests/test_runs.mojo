# =============================================================================
# test_runs.mojo: the arguments of a run and the file they name. A run
# without --config, without --check-config, with an argument no release
# takes, or with a drain flag that is not a duration is refused; a file that
# is missing, a directory, or not TOML is refused with its path; the drain
# waits come from the file or from the flags, never from both.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import CheckRun, HostFacts, RunArgs, RunFlags, Settings, check_config_run, load_config, parse_run_args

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
    _write(String(dir, "/facts.json"), '{"schema":1,"host_id":"node-1"}\n')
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


def _edit(file: String, old: String, new: String) raises:
    """Replaces the one `old` of `file` with `new`."""
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    assert_true(old in text, String("the node file has no ", old))
    _write(file, text.replace(old, new))


def _run(
    name: String, server: String, rest: String, old: String, new: String, front: String = S3_FRONT
) raises -> Tuple[String, CheckRun]:
    """The check of the node `name` with `server` and `rest` added and `old`
    replaced by `new`; `@` in each stands for the node's directory."""
    var dir = _node_dir(name)
    var file = _node(dir, server.replace("@", dir), rest.replace("@", dir), front=front.replace("@", dir))
    if old.byte_length() > 0:
        _edit(file, old.replace("@", dir), new.replace("@", dir))
    return (file, _check(file, _host(dir)))


def _refused(
    name: String, server: String, rest: String, old: String, new: String, line: String, front: String = S3_FRONT
) raises:
    """The node is refused at load with `line` (`@` the node's directory)."""
    var got = _run(name, server, rest, old, new, front)
    var dir = _node_dir(name)
    assert_equal(got[1].stderr, String("tierstore: config file ", got[0], ": ", line.replace("@", dir), "\n"))
    assert_equal(got[1].stdout, "")
    assert_equal(got[1].status, 2)


def _refused_after(name: String, server: String, rest: String, old: String, new: String, line: String) raises:
    """The node loads and the checks after the load refuse it with `line`."""
    var got = _run(name, server, rest, old, new)
    var dir = _node_dir(name)
    assert_equal(got[1].stderr, String("tierstore: ", line.replace("@", dir), "\n"))
    assert_equal(got[1].status, 2)


def _accepted(name: String, server: String, rest: String, old: String, new: String) raises:
    var got = _run(name, server, rest, old, new)
    assert_equal(got[1].stderr, "")
    assert_equal(got[1].status, 0)


def _run_args(*words: String) -> CheckRun:
    var args = List[String]()
    for w in words:
        args.append(w)
    return check_config_run(args, HostFacts(euid=0, memory_bytes=0))


def _run_as(host: HostFacts, *words: String) -> CheckRun:
    var args = List[String]()
    for w in words:
        args.append(w)
    return check_config_run(args, host)


def _refused_run(run: CheckRun, line: String) raises:
    assert_equal(run.stderr, String("tierstore: ", line, "\n"))
    assert_equal(run.stdout, "")
    assert_equal(run.status, 2)


def test_the_arguments_of_a_run() raises:
    """No --config, --check-config alone, a flag with no value, an argument
    no release takes, a flag given a value it takes none of, and a run that
    would serve. Catches a run that starts with no file or ignores a typo."""
    _refused_run(_run_args(), "--config is needed: the settings are in a file (docs/configuration.md), and tierstore takes no flag for them")
    _refused_run(_run_args("--check-config"), "--check-config checks the file that --config names; give --config")
    _refused_run(_run_args("--check-config", "--config"), "--config needs a value")
    _refused_run(_run_args("--serve"), 'unexpected argument "--serve"')
    _refused_run(_run_args("--check-config=yes"), 'unexpected argument "--check-config=yes"')
    _refused_run(_run_args("node.toml"), 'unexpected argument "node.toml"')
    _refused_run(_run_args("--config=node.toml"), "a check needs --check-config: a start is the serving node's (tierstore_node), not this run's")


def test_a_drain_flag_is_a_duration() raises:
    """--drain-lb-wait and --drain-deadline in both spellings; a word is
    refused with the flag's name. Catches a drain wait read as zero."""
    _refused_run(_run_args("--drain-lb-wait", "five", "--check-config"),
        '--drain-lb-wait: "five" is not a duration; use a number and ms, s, m or h, as in 15m')
    _refused_run(_run_args("--drain-deadline=1d", "--check-config"),
        '--drain-deadline: "1d" is not a duration; use a number and ms, s, m or h, as in 15m')
    var dir = _node_dir("drain")
    var file = _node(dir, "", "")
    var run = _run_as(_host(dir), "--config", file, "--check-config", "--drain-lb-wait=7s", "--drain-deadline", "3m")
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)
    var flags = RunFlags.none()
    flags.drain_lb_wait_ms = UInt64(7000)
    flags.drain_deadline_ms = UInt64(180000)
    var settings = load_config(file, _host(dir), flags).settings.copy()
    assert_equal(settings.number("server.drain_lb_wait"), UInt64(7000))
    assert_equal(settings.number("server.drain_deadline"), UInt64(180000))


def test_a_drain_wait_is_given_once() raises:
    """The file's wait wins over none; the file and the flag both is
    refused. Catches a flag that silently overrides the file."""
    var dir = _node_dir("drain-file")
    var file = _node(dir, 'drain_lb_wait = "9s"\ndrain_deadline = "4m"\n', "")
    var settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.number("server.drain_lb_wait"), UInt64(9000))
    assert_equal(settings.number("server.drain_deadline"), UInt64(240000))
    var flags = RunFlags.none()
    flags.drain_lb_wait_ms = UInt64(1)
    var run = _run_args("--config", file, "--check-config", "--drain-lb-wait", "1ms")
    _refused_run(run, String("config file ", file, ": server.drain_lb_wait: is set in the file and by --drain-lb-wait too; give it once, in the file"))
    run = _run_args("--config", file, "--check-config", "--drain-deadline", "1ms")
    _refused_run(run, String("config file ", file, ": server.drain_deadline: is set in the file and by --drain-deadline too; give it once, in the file"))
    try:
        _ = load_config(file, _host(dir), flags)
        assert_true(False, "a wait given twice loaded")
    except e:
        assert_equal(String(e), String("config file ", file, ": server.drain_lb_wait: is set in the file and by --drain-lb-wait too; give it once, in the file"))


def test_a_file_that_cannot_be_read_or_parsed() raises:
    """A missing file, a directory, text that is not TOML (its line and
    column, never the value on that line), a [server] that is not a table.
    Catches a run that checks nothing and exits 0, or a syntax error that
    prints a secret pasted into the file."""
    var dir = _node_dir("unread")
    var missing = String(dir, "/none.toml")
    _refused_run(_run_args("--config", missing, "--check-config"),
        String("reading the config file ", missing, ": No such file or directory (os error 2)"))
    try:
        _ = load_config(missing, _host(dir), RunFlags.none())
        assert_true(False, "a missing file loaded")
    except e:
        assert_equal(String(e), String("reading the config file ", missing, ": No such file or directory (os error 2)"))
    _refused_run(_run_args("--config", dir, "--check-config"), String("reading the config file ", dir, ": Is a directory (os error 21)"))
    var bad = String(dir, "/bad.toml")
    _write(bad, "[server\n")
    var run = _run_args("--config", bad, "--check-config")
    assert_true(run.stderr.startswith(String("tierstore: config file ", bad, ": line 1, column ")), run.stderr)
    assert_equal(run.status, 2)
    _write(bad, '[server]\nbucket = "a"\nnote = "hunter2-value\n')
    run = _run_args("--config", bad, "--check-config")
    assert_true(run.stderr.startswith(String("tierstore: config file ", bad, ": line 3, column ")), run.stderr)
    assert_false("hunter2-value" in run.stderr, "a syntax error shows the value of its line")
    assert_equal(run.status, 2)
    _write(bad, "server = 1\n")
    _refused_run(_run_args("--config", bad, "--check-config"), String("config file ", bad, ": server: not a value this key takes (it is not shown); expected a table"))
    _write(bad, "[cold_store]\nkind = \"s3\"\n")
    _refused_run(_run_args("--config", bad, "--check-config"), String("config file ", bad, ": server: missing field `server`"))


def _words(*words: String) -> List[String]:
    var args = List[String]()
    for w in words:
        args.append(w)
    return args^


def _parsed(*words: String) raises -> RunArgs:
    var args = List[String]()
    for w in words:
        args.append(w)
    return parse_run_args(args^)


def _parse_refusal(args: List[String]) -> String:
    try:
        _ = parse_run_args(args)
    except e:
        return String(e)
    return "accepted"


def test_the_run_args_are_read_as_the_check_reads_them() raises:
    """`parse_run_args` reads the file, whether the run is a check, and the
    drain flags, in both spellings and in any order, and refuses what
    `check_config_run` refuses with the same words; it needs no file to read
    the arguments, so a run that would serve is told from a check. Catches: a
    binary that reads a unit's command line otherwise than the check does,
    so that the unit's check and its start disagree on the file."""
    var check = _parsed("--config", "/etc/tierstore/config.toml", "--check-config", "--drain-lb-wait=7s")
    assert_equal(check.config.value(), "/etc/tierstore/config.toml")
    assert_true(check.check)
    assert_equal(check.flags.drain_lb_wait_ms.value(), UInt64(7000))
    assert_false(check.flags.drain_deadline_ms)
    var serve = _parsed("--drain-deadline", "3m", "--config=/n.toml")
    assert_equal(serve.config.value(), "/n.toml")
    assert_false(serve.check)
    assert_equal(serve.flags.drain_deadline_ms.value(), UInt64(180000))
    var nothing = _parsed()
    assert_false(nothing.config)
    assert_false(nothing.check)
    assert_equal(_parse_refusal(_words("--serve")), 'unexpected argument "--serve"')
    assert_equal(_parse_refusal(_words("--check-config=yes")), 'unexpected argument "--check-config=yes"')
    assert_equal(_parse_refusal(_words("--config")), "--config needs a value")
    assert_equal(
        _parse_refusal(_words("--drain-lb-wait", "five")),
        '--drain-lb-wait: "five" is not a duration; use a number and ms, s, m or h, as in 15m',
    )


def main() raises:
    test_the_run_args_are_read_as_the_check_reads_them()
    test_the_arguments_of_a_run()
    test_a_drain_flag_is_a_duration()
    test_a_drain_wait_is_given_once()
    test_a_file_that_cannot_be_read_or_parsed()
