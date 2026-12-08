# =============================================================================
# test_interfaces.mojo: the [[interface]] entries of a cache node: the S3
# front's addresses, the mount provider and the fs interface's params of
# other types, each refusal in the Rust release's words.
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
comptime FS = '[[interface]]\ntype = "fs"\nparams = { mountpoint = "@/mnt", runtime_dir = "@/run", client_group = "0", owner = "0:0" }\n\n'


def _front(name: String, front: String) raises -> Tuple[String, CheckRun]:
    var dir = _node_dir(name)
    var file = _node(dir, "", "", front=front.replace("@", dir))
    return (file, _check(file, _host(dir)))


def _front_refused(name: String, front: String, line: String) raises:
    var got = _front(name, front)
    var dir = _node_dir(name)
    assert_equal(got[1].stderr, String("tierstore: config file ", got[0], ": ", line.replace("@", dir), "\n"))
    assert_equal(got[1].status, 2)


def _s3(params: String) -> String:
    return String('[[interface]]\ntype = "s3"\nparams = { ', params, " }\n\n")


def _addresses(name: String, front: String) raises -> String:
    var dir = _node_dir(name)
    var file = _node(dir, "", "", front=front.replace("@", dir))
    return load_config(file, _host(dir), RunFlags.none()).settings.text("interface.s3.addresses")


def test_the_addresses_of_the_s3_front() raises:
    """A port is every IPv4 address; IPv6 addresses are written as their
    eight groups. Catches an address read to another one."""
    assert_equal(_addresses("a-port", _s3("port = 9300")), '["0.0.0.0:9300"]')
    assert_equal(
        _addresses("a-v6", _s3('addresses = ["[::1]:80", "[0001:2::]:81", "[1:2:3:4:5:6:7:8]:82", "[::]:83"]')),
        '["[0:0:0:0:0:0:0:1]:80", "[1:2:0:0:0:0:0:0]:81", "[1:2:3:4:5:6:7:8]:82", "[0:0:0:0:0:0:0:0]:83"]',
    )
    assert_equal(_addresses("a-one", _s3('addresses = "10.1.2.3:9000"')), '["10.1.2.3:9000"]')
    assert_equal(_addresses("a-zero-twice", _s3('addresses = ["127.0.0.1:0", "127.0.0.1:0"]')), '["127.0.0.1:0", "127.0.0.1:0"]')


def test_an_address_that_is_not_one_is_refused() raises:
    """Each malformed address: a short IPv4, an octet past 255, a leading
    zero, no port, an empty port, a port past 65535, letters in the port,
    two `::`, a long group, a letter that is not hex, nine groups, eight
    groups and `::`, a host name. Catches an address taken loosely, which a
    start could not bind."""
    var bad = String(
        "1.2.3:80 256.1.1.1:80 01.1.1.1:80 1.2.3.4 1.2.3.4: 1.2.3.4:99999 1.2.3.4:8a 1.2.3.4:123456 [1::2::3]:80",
        " [12345::]:80 [g::]:80 [1:2:3:4:5:6:7:8:9]:80 [1:2:3:4:5:6:7::8]:80 localhost:80 [::1:80 1.2.3.a:80 :80",
    ).split(" ")
    for i in range(len(bad)):
        _front_refused(
            String("a-bad-", i), _s3(String('addresses = ["', String(bad[i]), '"]')),
            "interface[0].params.addresses: invalid socket address syntax",
        )
    _front_refused("a-kind", _s3("addresses = 5"), String("interface[0].params.addresses: ", HIDDEN, "a socket address, or a list of them"))
    _front_refused("a-item", _s3("addresses = [5]"), String("interface[0].params.addresses: ", HIDDEN, "a socket address, or a list of them"))


def test_the_s3_entry_takes_a_port_or_addresses() raises:
    """Both, neither, port 0, no address, an address twice. Catches a front
    that would listen on nothing, or bind one address twice."""
    _front_refused("p-both", _s3('port = 9300, addresses = ["127.0.0.1:1"]'), "interface[0].params: give port or addresses, not both")
    _front_refused("p-none", '[[interface]]\ntype = "s3"\n\n', "interface[0].params: it needs port or addresses")
    _front_refused("p-zero", _s3("port = 0"), "interface[0].params.port: 0 is not between 1 and 65535")
    _front_refused("p-empty", _s3("addresses = []"), "interface[0].params.addresses: it needs at least one address")
    _front_refused("p-twice", _s3('addresses = ["127.0.0.1:9300", "127.0.0.1:9300"]'), "interface[0].params: the address 127.0.0.1:9300 is listed twice")
    _refused("p-listen-empty", "listen = []\n", "", "", "", "interface[1].params.addresses: it needs at least one address")


def test_the_s3_entry_refuses_the_params_of_other_types() raises:
    """TLS, an OCI param, a provider param, an fs param. Catches a param
    accepted that the front does not use."""
    _front_refused("s3-tls", _s3('port = 1, tls_cert_file = "/c"'), "interface[0].params.tls_cert_file: an s3 interface has no TLS yet")
    _front_refused("s3-prefix", _s3('port = 1, prefix = "oci/"'), 'interface[0].params.prefix: not for type "s3"')
    _front_refused("s3-socket", _s3('port = 1, socket = "/s"'), 'interface[0].params.socket: not for type "s3"')
    _front_refused("s3-owner", _s3('port = 1, owner = "1:1"'), 'interface[0].params.owner: not for type "s3"')


def test_the_entries_are_tables_of_a_type_and_params() raises:
    """Not a list, not a table, an unknown field, no type, an unknown param,
    an unknown type, the removed trees type, no s3 entry. Catches an entry
    read loosely."""
    _front_refused("e-list", "interface = 1\n\n", String("interface: ", HIDDEN, "a sequence"))
    _front_refused("e-table", "interface = [1]\n\n", String("interface[0]: ", HIDDEN, "struct InterfaceTable"))
    _front_refused("e-field", '[[interface]]\ntype = "s3"\nextra = 1\n\n', "interface[0]: unknown field `extra`, expected `type` or `params`")
    _front_refused("e-type", "[[interface]]\nparams = { port = 1 }\n\n", "interface[0].type: it is needed")
    _front_refused(
        "e-param", _s3("bogus = 1"),
        "interface[0].params: unknown field `bogus`, expected one of `port`, `addresses`, `tls_cert_file`, `tls_key_file`, `prefix`, `max_connections`, `connection_lifetime`, `require_auth`, `stage_read`, `max_manifest_bytes`, `read_chunk_bytes`, `echo_bytes`, `upstream`, `socket`, `mountpoint`, `fetch_timeout`, `owner`, `client_group`, `runtime_dir`, `control_socket`, `threads`, `handoff_wait`, `recover_wait`, `reattach_concurrency`, `tree_idle_secs`, `tree_list_ram_bytes`, `read_buffers`, `nfs`, `put`, `fill_socket`, `cache_path`, `handoff_socket`",
    )
    _front_refused("e-kind", '[[interface]]\ntype = "nfs"\n\n', 'interface[0].type: not an interface type; the types are "s3", "oci", "mount-provider" and "fs"')
    _front_refused(
        "e-trees", '[[interface]]\ntype = "trees"\n\n',
        "interface[0].type: the trees interface was removed: delete this [[interface]] entry (the tree store, the mount provider and the fs interface are unchanged)",
    )
    _front_refused("e-no-s3", FS, 'interface: it needs at least one interface with type = "s3"')


def _provider(params: String) -> String:
    return String(_s3("port = 9300"), '[[interface]]\ntype = "mount-provider"\nparams = { ', params, " }\n\n", FS)


def test_the_mount_provider() raises:
    """It takes its socket and mountpoint from the fs interface; each fault
    of its params is refused. Catches a provider that answers under another
    mount than the file system's, or listens where it cannot."""
    var dir = _node_dir("prov-ok")
    var file = _node(dir, "", "", front=_provider('socket = "@/p.sock", fetch_timeout = "5s"').replace("@", dir))
    var settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.text("interface.mount_provider.mountpoint"), String(dir, "/mnt"))
    assert_equal(settings.number("interface.mount_provider.fetch_timeout"), UInt64(5000))
    _front_refused("prov-port", _provider('socket = "@/p.sock", port = 1'),
        'interface[1].params.port: not for type "mount-provider": it listens on its socket alone')
    _front_refused("prov-owner", _provider('socket = "@/p.sock", owner = "1:1"'), 'interface[1].params.owner: not for type "mount-provider"')
    _front_refused("prov-nosock", _provider('mountpoint = "@/mnt"'), "interface[1].params.socket: it is needed")
    _front_refused("prov-rel", _provider('socket = "p.sock"'), 'interface[1].params.socket: "p.sock" must be an absolute path')
    var long = String("/")
    for _ in range(103):
        long += "s"
    _front_refused("prov-long", _provider(String('socket = "', long, '"')),
        String('interface[1].params.socket: "', long, '" is 104 bytes; the path of a Unix socket is at most 103'))
    _front_refused("prov-mnt", _provider('socket = "@/p.sock", mountpoint = "mnt"'), 'interface[1].params.mountpoint: "mnt" must be an absolute path')
    _front_refused("prov-zero", _provider('socket = "@/p.sock", fetch_timeout = "0s"'), "interface[1].params.fetch_timeout: it must be longer than zero")
    _front_refused(
        "prov-other", _provider('socket = "@/p.sock", mountpoint = "/elsewhere"'),
        'interface[1].params.mountpoint: "/elsewhere" is not the mountpoint of the fs interface, interface[2].params.mountpoint ("@/mnt"): the provider answers a source\'s directory under that mount; leave it out to take it',
    )
    _front_refused("prov-two", String(_provider('socket = "@/p.sock"'), '[[interface]]\ntype = "mount-provider"\n\n'),
        "interface[3].type: a second mount-provider interface: a node has one mount provider")
    _front_refused("prov-cache", _provider('socket = "@/cache/p.sock"'),
        'mount-provider interface params.socket: "@/cache/p.sock" is inside local_cache.path: it is not a place for the cache\'s files')
    var hdir = _node_dir("prov-hand2")
    var hfile = _node(hdir, String('handoff_socket = "', hdir, '/p.sock"\n'), "", front=_provider('socket = "@/p.sock"').replace("@", hdir))
    var run = _check(hfile, _host(hdir))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", hfile, ': mount-provider interface params.socket: "', hdir, '/p.sock" is server.handoff_socket too; the two sockets are two files\n'),
    )


def test_the_fs_entry_refuses_the_params_of_other_types() raises:
    """A port, the provider's socket, and the params of the two-process fs:
    fill_socket, cache_path, handoff_socket. Catches a param of the release
    before taken for one this release has."""
    var start = String('[[interface]]\ntype = "fs"\nparams = { ')
    var base = String(_s3("port = 9300"), start)
    _front_refused("fs-port", String(base, "port = 1 }\n\n"), 'interface[1].params.port: not for type "fs": the file system is served on its mount point alone')
    _front_refused("fs-socket", String(base, 'socket = "/s" }\n\n'), 'interface[1].params.socket: not for type "fs": the file system is served on its mount point alone')
    _front_refused("fs-fill", String(base, 'fill_socket = "/f" }\n\n'),
        "interface[1].params.fill_socket: not a param of an fs interface: the file system is served by the process that holds the cache, which it asks for fills itself")
    _front_refused("fs-cache", String(base, 'cache_path = "/c" }\n\n'),
        "interface[1].params.cache_path: not a param of an fs interface: the cache directory is local_cache.path of this file")
    _front_refused("fs-hand", String(base, 'handoff_socket = "/h" }\n\n'),
        "interface[1].params.handoff_socket: not a param of an fs interface: the process hands over on server.handoff_socket")
    _front_refused("fs-two", String(_s3("port = 9300"), FS, FS), "interface[2].type: a second fs interface: a node has one file system")


def main() raises:
    test_the_addresses_of_the_s3_front()
    test_an_address_that_is_not_one_is_refused()
    test_the_s3_entry_takes_a_port_or_addresses()
    test_the_s3_entry_refuses_the_params_of_other_types()
    test_the_entries_are_tables_of_a_type_and_params()
    test_the_mount_provider()
    test_the_fs_entry_refuses_the_params_of_other_types()
