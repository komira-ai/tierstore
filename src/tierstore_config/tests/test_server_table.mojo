# =============================================================================
# test_server_table.mojo: `[server]` of a cache node: the node's id, the
# facts file, the numbers with their ranges, the domains, the drain waits,
# the hand-over socket, the threads of the I/O lane and the memory limit,
# each refused in the Rust release's words. Every case is the test node of
# the helpers below with one change; `@` stands for its directory.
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


comptime HIDDEN = "not a value this key takes (it is not shown); expected "
comptime ID = 'proxy_id = "tierstore-node-1"\n'


def test_the_node_id_is_given_once() raises:
    """proxy_id and proxy_id_from_facts together, and neither. Catches an id
    taken from one of two places silently, or none."""
    _refused(
        "id-both", 'proxy_id_from_facts = { path = "@/facts.json", prefix = "t-" }\n', "", "", "",
        "server.proxy_id_from_facts: give proxy_id or proxy_id_from_facts, not both",
    )
    _refused("id-none", "", "", ID, "", "server.proxy_id: it is needed; give proxy_id or proxy_id_from_facts")


def test_the_id_from_the_facts_file() raises:
    """The id is the prefix and the facts file's host_id. Catches the prefix
    or the host id dropped."""
    var dir = _node_dir("facts-ok")
    var file = _node(dir, "", "")
    _edit(file, ID, String('proxy_id_from_facts = { path = "', dir, '/facts.json", prefix = "tierstore-" }\n'))
    var loaded = load_config(file, _host(dir), RunFlags.none())
    assert_equal(loaded.settings.text("server.proxy_id"), "tierstore-node-1")


def test_proxy_id_from_facts_is_refused_when_wrong() raises:
    """Each fault of the table: an unknown field, no path, no prefix, a
    relative path, an id with a slash. Catches a table read loosely."""
    var facts = String('proxy_id_from_facts = { path = "@/facts.json", prefix = "t-"')
    _refused("facts-extra", "", "", ID, facts + ", extra = 1 }\n",
        "server.proxy_id_from_facts: unknown field `extra`, expected `path` or `prefix`")
    _refused("facts-nopath", "", "", ID, 'proxy_id_from_facts = { prefix = "t-" }\n',
        "server.proxy_id_from_facts.path: it is needed")
    _refused("facts-noprefix", "", "", ID, 'proxy_id_from_facts = { path = "@/facts.json" }\n',
        "server.proxy_id_from_facts.prefix: it is needed")
    _refused("facts-relative", "", "", ID, 'proxy_id_from_facts = { path = "facts.json", prefix = "t-" }\n',
        "server.proxy_id_from_facts: path is not an absolute path")
    _refused("facts-slash", "", "", ID, 'proxy_id_from_facts = { path = "@/facts.json", prefix = "a/" }\n',
        'server.proxy_id_from_facts: the proxy id "a/node-1" has a "/", which an id may not')
    _refused("facts-table", "", "", ID, "proxy_id_from_facts = 1\n",
        String("server.proxy_id_from_facts: ", HIDDEN, "a table"))


def _facts_refused(name: String, facts: String, why: String) raises:
    var dir = _node_dir(name)
    var file = _node(dir, "", "")
    _edit(file, ID, String('proxy_id_from_facts = { path = "', dir, '/facts.json", prefix = "t-" }\n'))
    _write(String(dir, "/facts.json"), facts)
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": server.proxy_id_from_facts: the facts file ", dir, "/facts.json: ", why, "\n"),
    )
    assert_equal(run.status, 2)


def test_a_facts_file_that_is_not_hostkeepers_is_refused() raises:
    """A facts file that is missing, not JSON, not an object, of another
    schema, with no string host id, or an empty one. Catches an id made from
    a file hostkeeper did not write."""
    var dir = _node_dir("facts-missing")
    var file = _node(dir, "", "")
    _edit(file, ID, String('proxy_id_from_facts = { path = "', dir, '/none.json", prefix = "t-" }\n'))
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": server.proxy_id_from_facts: the facts file ", dir, "/none.json: cannot be read: entity not found\n"),
    )
    _edit(file, String(dir, "/none.json"), dir)
    run = _check(file, _host(dir))
    assert_true(
        run.stderr.startswith(
            String("tierstore: config file ", file, ": server.proxy_id_from_facts: the facts file ", dir, ": cannot be read: ")
        ),
        run.stderr,
    )
    _facts_refused("facts-json", "{", "is not JSON")
    _facts_refused("facts-object", "[1]", "is not a JSON object")
    _facts_refused("facts-schema", '{"schema":2,"host_id":"n"}', "schema is not the integer 1")
    _facts_refused("facts-schema-text", '{"schema":"1","host_id":"n"}', "schema is not the integer 1")
    _facts_refused("facts-schema-half", '{"schema":1.5,"host_id":"n"}', "schema is not the integer 1")
    _facts_refused("facts-schema-none", '{"host_id":"n"}', "schema is not the integer 1")
    _facts_refused("facts-id", '{"schema":1,"host_id":7}', "host_id is not a string")
    _facts_refused("facts-noid", '{"schema":1}', "host_id is not a string")
    _facts_refused("facts-empty", '{"schema":1,"host_id":""}', "host_id is empty")


def test_the_numbers_of_server_are_held_to_their_ranges() raises:
    """A count, a duration and a signed number past their ranges, and the
    slot. Catches a range not checked, or written in other words."""
    _refused("srv-slot", "slot = 0\n", "", "", "", "server.slot: 0 is not between 1 and 65535")
    _refused("srv-conns", "max_connections = 0\n", "", "", "", "server.max_connections: 0 is not between 1 and 1000000")
    _refused("srv-connect", 's3_connect_timeout = "0s"\n', "", "", "",
        "server.s3_connect_timeout: 0ms is not between 1ms and 600000ms")
    _refused("srv-backlog", "listen_backlog = -1\n", "", "", "", "server.listen_backlog: -1 is not between 1 and 65535")
    _refused("srv-backlog-big", "listen_backlog = 70000\n", "", "", "", "server.listen_backlog: 70000 is not between 1 and 65535")
    _refused("srv-backlog-type", 'listen_backlog = "1"\n', "", "", "", String("server.listen_backlog: ", HIDDEN, "i32"))
    _accepted("srv-slot-ok", "slot = 7\nlisten_backlog = 64\n", "", "", "")


def test_the_door_look_is_within_the_grace() raises:
    """door_look longer than door_grace, and outside 1ms..10s. Catches a
    door that closes before it looked twice."""
    _refused("door-long", 'door_grace = "1s"\ndoor_look = "2s"\n', "", "", "",
        "server.door_look: it must not be longer than server.door_grace: the door would close at the grace before it looked twice")
    _refused("door-zero", 'door_look = "0s"\n', "", "", "", "server.door_look: 0ms is not between 1ms and 10000ms")
    _accepted("door-ok", 'door_grace = "5ms"\n', "", "", "")


def test_the_domains_are_domain_names() raises:
    """An entry with a scheme is refused naming its place; a good one is kept
    in lower case. Catches a URL taken as a domain."""
    _refused("dom-url", 'domains = ["s3.example.com", "http://x"]\n', "", "", "",
        "server.domains: entry 2 is not a domain name such as s3.example.com (labels of letters, digits and hyphens, separated by dots; no scheme, port or path)")
    _refused("dom-hyphen", 'domains = ["-a.example"]\n', "", "", "",
        "server.domains: entry 1 is not a domain name such as s3.example.com (labels of letters, digits and hyphens, separated by dots; no scheme, port or path)")
    var dir = _node_dir("dom-ok")
    var file = _node(dir, 'domains = ["Objects.Example.ORG"]\n', "")
    var loaded = load_config(file, _host(dir), RunFlags.none())
    assert_equal(loaded.settings.text("server.domains"), '["objects.example.org"]')


def test_backend_check_wait_is_not_for_a_cache_node() raises:
    """Catches a storage node's key accepted in a cache node's file."""
    _refused("bcw", 'backend_check_wait = "5s"\n', "", "", "", "server.backend_check_wait: not used by a cache node")


def test_the_handoff_socket() raises:
    """The default under the state directory, and each refusal: a wait with
    no socket, a relative path, a directory, a path past 103 bytes, a wait
    out of range, a socket in the cache directory. Catches a hand-over that
    cannot bind, or binds among the cache's files."""
    var dir = _node_dir("hand-default")
    var file = _node(dir, "", "")
    var host = _host(dir)
    host.state_dir = String(dir, "/state")
    var loaded = load_config(file, host, RunFlags.none())
    assert_equal(loaded.settings.text("server.handoff_socket"), String(dir, "/state/handoff.sock"))
    assert_equal(loaded.settings.number("server.handoff_wait"), UInt64(10000))
    assert_false(load_config(file, _host(dir), RunFlags.none()).settings.has("server.handoff_socket"))
    _refused("hand-wait", 'handoff_wait = "5s"\n', "", "", "",
        "server.handoff_wait: it is the wait for the running instance of server.handoff_socket, which is not given")
    _refused("hand-rel", 'handoff_socket = "h.sock"\n', "", "", "", 'server.handoff_socket: "h.sock" must be an absolute path')
    _refused("hand-dir", 'handoff_socket = "/"\n', "", "", "", 'server.handoff_socket: "/" must name a file, not a directory')
    var long = String("/")
    for _ in range(103):
        long += "x"
    _refused("hand-long", String('handoff_socket = "', long, '"\n'), "", "", "",
        String("server.handoff_socket: \"", long, "\" is 104 bytes; the path of a Unix socket is at most 103"))
    _refused("hand-range", 'handoff_socket = "@/h.sock"\nhandoff_wait = "2h"\n', "", "", "",
        "server.handoff_wait: 7200000ms is not between 1ms and 3600000ms")
    _refused("hand-cache", 'handoff_socket = "@/cache/h.sock"\n', "", "", "",
        "local_cache.path: must not hold server.handoff_socket: it is not a place for the cache's files")
    _refused("hand-cache-rel", 'handoff_socket = "@/h.sock"\n', "", 'path = "@/cache"', 'path = "cache"',
        "local_cache.path: must be an absolute path to be compared with server.handoff_socket")


def test_the_io_lane_threads_are_from_1_to_4096() raises:
    """16 when the file gives none; 0 and 4097 are refused in the words of
    the other counts. Catches a lane of no thread, or a lane the file cannot
    size."""
    _refused("io-zero", "io_lane_threads = 0\n", "", "", "", "server.io_lane_threads: 0 is not between 1 and 4096")
    _refused("io-big", "io_lane_threads = 4097\n", "", "", "", "server.io_lane_threads: 4097 is not between 1 and 4096")
    var dir = _node_dir("io-default")
    var loaded = load_config(_node(dir, "", ""), _host(dir), RunFlags.none())
    assert_equal(loaded.settings.number("server.io_lane_threads"), UInt64(16))
    var given = _node_dir("io-given")
    loaded = load_config(_node(given, "io_lane_threads = 4096\n", ""), _host(given), RunFlags.none())
    assert_equal(loaded.settings.number("server.io_lane_threads"), UInt64(4096))


def test_the_memory_limit_is_a_size_above_zero() raises:
    """Catches a limit of 0, which no node fits."""
    _refused("mem-zero", "memory_limit = 0\n", "", "", "", "server.memory_limit: 0 is not between 1 and 18446744073709551615")


def test_a_value_of_the_wrong_kind_is_refused_without_its_value() raises:
    """A number where a string belongs, a string where a number, a duration
    or a list belongs: the key and the kind it takes, never the value.
    Catches a value echoed (it may be a secret pasted in the wrong place)."""
    _refused("kind-string", "", "", 'bucket = "build-cas"\naccess', 'bucket = 5\naccess', String("server.bucket: ", HIDDEN, "a string"))
    _refused("kind-u16", 'slot = "1"\n', "", "", "", String("server.slot: ", HIDDEN, "u16"))
    _refused("kind-u16-big", "slot = 70000\n", "", "", "", String("server.slot: ", HIDDEN, "u16"))
    _refused("kind-dur", "door_grace = 5\n", "", "", "",
        String("server.door_grace: ", HIDDEN, 'a duration such as "15m" (a number and ms, s, m or h)'))
    _refused("kind-dur-text", 'door_grace = "5 parsecs"\n', "", "", "",
        String("server.door_grace: ", HIDDEN, 'a duration such as "15m" (a number and ms, s, m or h)'))
    _refused("kind-list", 'read_only_key_files = "x"\n', "", "", "", String("server.read_only_key_files: ", HIDDEN, "a sequence"))
    _refused("kind-item", "domains = [1]\n", "", "", "", String("server.domains: ", HIDDEN, "a string"))
    _refused("kind-server", "", "", "[server]\n", "[later]\n", String("server: ", HIDDEN, "a table"), front=String("server = 1\n", S3_FRONT))


def main() raises:
    test_the_node_id_is_given_once()
    test_the_id_from_the_facts_file()
    test_proxy_id_from_facts_is_refused_when_wrong()
    test_a_facts_file_that_is_not_hostkeepers_is_refused()
    test_the_numbers_of_server_are_held_to_their_ranges()
    test_the_door_look_is_within_the_grace()
    test_the_domains_are_domain_names()
    test_backend_check_wait_is_not_for_a_cache_node()
    test_the_handoff_socket()
    test_the_io_lane_threads_are_from_1_to_4096()
    test_the_memory_limit_is_a_size_above_zero()
    test_a_value_of_the_wrong_kind_is_refused_without_its_value()
