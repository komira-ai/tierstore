# =============================================================================
# test_units.mojo: the pieces under the loader: the duration, size and rate
# strings, the quoting of a value in a refusal, paths compared by their
# names, the settings a load gives, the account files, and the host facts.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import CheckRun, HostFacts, RunFlags, Settings, check_config_run, load_config
from tierstore_config import AccountTable
from tierstore_config.host import effective_uid
from tierstore_config.units import file_name_of, holds, normalised, parse_duration_ms, parse_rate, parse_size, quoted, shown_ms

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


def test_durations_sizes_and_rates() raises:
    """Each unit, a missing number or unit, a unit no release takes, and a
    value past u64. Catches a typo read as a number or a number wrapped."""
    assert_equal(parse_duration_ms("5ms").value(), UInt64(5))
    assert_equal(parse_duration_ms("2s").value(), UInt64(2000))
    assert_equal(parse_duration_ms("15m").value(), UInt64(900000))
    assert_equal(parse_duration_ms("1h").value(), UInt64(3600000))
    for word in String(",s,5,5d,5 s,-5s,18446744073709551616ms,18446744073709551615h").split(","):
        assert_false(parse_duration_ms(String(word)), String("a duration: ", word))
    assert_equal(parse_size("1B").value(), UInt64(1))
    assert_equal(parse_size("2KiB").value(), UInt64(2048))
    assert_equal(parse_size("3MiB").value(), UInt64(3 << 20))
    assert_equal(parse_size("4GiB").value(), UInt64(4) << 30)
    assert_equal(parse_size("5TiB").value(), UInt64(5) << 40)
    for word in String(",1,KiB,1kb,1 GiB,16777216TiB").split(","):
        assert_false(parse_size(String(word)), String("a size: ", word))
    assert_equal(parse_rate("off").value(), UInt64(0))
    assert_equal(parse_rate("50MiB/s").value(), UInt64(50 << 20))
    for word in String("50MiB,x/s,/s,Off").split(","):
        assert_false(parse_rate(String(word)), String("a rate: ", word))
    assert_equal(shown_ms(0), "0s")
    assert_equal(shown_ms(2000), "2s")
    assert_equal(shown_ms(1500), "1500ms")


def test_a_value_is_quoted_as_the_rust_release_quotes_it() raises:
    """Quotes, backslashes, the named controls, other controls and DEL.
    Catches a refusal whose value breaks the line it is on."""
    assert_equal(quoted(""), '""')
    assert_equal(quoted("plain/path"), '"plain/path"')
    var text = String('a"b\\c\nd\re\tf')
    text += chr(1)
    text += chr(31)
    text += chr(127)
    text += "é"
    assert_equal(quoted(text), '"a\\"b\\\\c\\nd\\re\\tf\\u{1}\\u{1f}\\u{7f}é"')


def test_paths_are_compared_by_their_names() raises:
    """Relative paths, dot names, a parent above the root, trailing
    slashes; one path holds another only by whole names. Catches /cache2
    taken for a place under /cache."""
    assert_false(normalised("a/b"))
    assert_equal(normalised("/").value(), "/")
    assert_equal(normalised("/..").value(), "/")
    assert_equal(normalised("/a/./b/../c//").value(), "/a/c")
    assert_true(holds("/", "/x"))
    assert_true(holds("/a", "/a"))
    assert_true(holds("/a", "/a/b"))
    assert_false(holds("/a", "/ab"))
    assert_false(holds("/a/b", "/a"))
    assert_equal(file_name_of("/a/b/"), "b")
    assert_equal(file_name_of("x"), "x")
    assert_equal(file_name_of("/"), "")
    assert_equal(file_name_of("a/.."), "")


def test_the_settings_of_a_load() raises:
    """Each kind of setting, its text, a key it does not hold, a text that
    is not a number, equality, and the sorted lines. Catches two loads
    compared equal when one has a setting the other lacks."""
    var a = Settings()
    a.put("b.text", "x")
    a.put_number("a.count", 42)
    a.put_flag("c.on", True)
    a.put_flag("c.off", False)
    var items = List[String]()
    items.append("p/")
    items.append('q"')
    a.put_list("d.list", items)
    assert_true(a.has("a.count"))
    assert_false(a.has("z"))
    assert_equal(a.number("a.count"), UInt64(42))
    assert_true(a.flag("c.on"))
    assert_false(a.flag("c.off"))
    assert_equal(a.text("d.list"), '["p/", "q\\""]')
    assert_equal(len(a.list("d.list")), 2)
    assert_equal(a.list("d.list")[1], 'q"')
    assert_equal(String(a), String('a.count = 42\nb.text = x\nc.off = false\nc.on = true\nd.list = ["p/", "q\\""]\n'))
    try:
        _ = a.text("z")
        assert_true(False, "a key it does not hold was read")
    except e:
        assert_equal(String(e), "no setting z")
    try:
        _ = a.number("b.text")
        assert_true(False, "a text read as a number")
    except e:
        assert_equal(String(e), "the setting b.text is not a number")
    try:
        _ = a.list("b.text")
        assert_true(False, "a text read as a list")
    except e:
        assert_equal(String(e), "no list setting b.text")
    var b = a.copy()
    assert_true(a == b)
    b.put("b.text", "y")
    assert_false(a == b)
    var c = a.copy()
    c.put("e.more", "1")
    assert_false(a == c)
    assert_false(c == a)
    var d = Settings()
    d.put("other", "x")
    var e = Settings()
    e.put("b.text", "x")
    assert_false(d == e)


def test_the_account_files() raises:
    """Lines with too few fields, an empty name, an id that is not a decimal
    u32, and a name given twice (the first wins). Catches a group read with
    a later line's id."""
    var text = String(
        "root:x:0:0::/root:/bin/sh\n",
        "short:x\n",
        ":x:5:\n",
        "user:x:1000:\n",
        "user:x:2:\n",
        "big:x:4294967296:\n",
        "huge:x:12345678901:\n",
        "neg:x:-1:\n",
        "top:x:4294967295:\n",
    )
    var table = AccountTable.parse(text)
    assert_equal(table.id_of("root").value(), UInt32(0))
    assert_equal(table.id_of("user").value(), UInt32(1000))
    assert_equal(table.id_of("top").value(), UInt32(4294967295))
    for name in String("short,,big,huge,neg,none").split(","):
        assert_false(table.id_of(String(name)), String("an id for ", name))
    table.add("later", 7)
    assert_equal(table.id_of("later").value(), UInt32(7))


def test_the_facts_of_this_host() raises:
    """The user this process runs as, the first of STATE_DIRECTORY's
    directories, the two account files, and none when they cannot be read.
    Catches a check run as the wrong user."""
    var dir = _node_dir("facts")
    _write(String(dir, "/passwd"), "svc:x:901:901::/:/bin/false\n")
    _write(String(dir, "/group"), "builders:x:902:\n")
    var host = HostFacts.read(UInt64(5), "/s/one:/s/two", String(dir, "/passwd"), String(dir, "/group"))
    assert_equal(host.euid, _host(dir).euid)
    assert_equal(host.euid, effective_uid())
    assert_equal(host.memory_bytes, UInt64(5))
    assert_equal(host.state_dir, "/s/one")
    assert_equal(host.users.id_of("svc").value(), UInt32(901))
    assert_equal(host.groups.id_of("builders").value(), UInt32(902))
    var none = HostFacts.read(UInt64(0), "", String(dir, "/no-passwd"), String(dir, "/no-group"))
    assert_equal(none.state_dir, "")
    assert_false(none.users.id_of("svc"))
    assert_false(none.groups.id_of("builders"))
    assert_equal(none.subuid_file, "/etc/subuid")
    assert_equal(none.subgid_file, "/etc/subgid")


def main() raises:
    test_durations_sizes_and_rates()
    test_a_value_is_quoted_as_the_rust_release_quotes_it()
    test_paths_are_compared_by_their_names()
    test_the_settings_of_a_load()
    test_the_account_files()
    test_the_facts_of_this_host()
