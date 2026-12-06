# =============================================================================
# test_fs_interface.mojo: the fs interface of a cache node: its owner (a
# pair of ids or names, or the subordinate ids of a user), its client group,
# its paths and numbers, `nfs` and `put`, and its checks against the cache
# directory and the node's other sockets. The host's accounts and
# subordinate id files are the test's own (HostFacts).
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
comptime S3 = '[[interface]]\ntype = "s3"\nparams = { port = 9300 }\n\n'


def _fs_front(params: String, mount: String = "@/mnt", runtime: String = "@/run") -> String:
    return String(
        S3, '[[interface]]\ntype = "fs"\n[interface.params]\nmountpoint = "', mount, '"\nruntime_dir = "', runtime, '"\n', params, "\n"
    )


def _accounts_host(dir: String) raises -> HostFacts:
    var host = _host(dir)
    _write(String(dir, "/passwd"), "root:x:0:0::/root:/bin/sh\nbuilder:x:2001:2001::/home:/bin/sh\nbyuid:x:2004:2004::/:/bin/sh\nhigh:x:2005:2005::/:/bin/sh\n")
    _write(String(dir, "/group"), "root:x:0:\nbuilders:x:3001:\n")
    _write(String(dir, "/subuid"), "short:1:2\nbuilder:100000:1000\nbuilder:300000:65536\n2004:500000:65536\nhigh:4294901760:65536\nbad:x:65536\nfour:1:65536:9\n")
    _write(String(dir, "/subgid"), "builder:310000:65536\n2004:600000:65536\nhigh:4294901760:65536\n")
    var read = HostFacts.read(UInt64(64) << 30, "", String(dir, "/passwd"), String(dir, "/group"))
    host.users = read.users.copy()
    host.groups = read.groups.copy()
    host.subuid_file = String(dir, "/subuid")
    host.subgid_file = String(dir, "/subgid")
    return host^


def _fs_run(
    name: String, params: String, server: String = "", mount: String = "@/mnt", runtime: String = "@/run"
) raises -> Tuple[String, CheckRun, String]:
    var dir = _node_dir(name)
    var file = _node(dir, server.replace("@", dir), "", front=_fs_front(params, mount, runtime).replace("@", dir))
    return (file, _check(file, _accounts_host(dir)), dir)


def _fs_refused(
    name: String, params: String, line: String, server: String = "", mount: String = "@/mnt", runtime: String = "@/run"
) raises:
    var got = _fs_run(name, params, server, mount, runtime)
    assert_equal(got[1].stderr, String("tierstore: config file ", got[0], ": ", line.replace("@", got[2]), "\n"))
    assert_equal(got[1].status, 2)


def _fs_settings(name: String, params: String) raises -> Settings:
    var dir = _node_dir(name)
    var file = _node(dir, "", "", front=_fs_front(params).replace("@", dir))
    return load_config(file, _accounts_host(dir), RunFlags.none()).settings.copy()


comptime IDS = 'client_group = "0"\nowner = "0:0"\n'


def test_the_owner_and_group_by_number_and_by_name() raises:
    """Numbers are taken as they are; names are found in the host's account
    files. Catches a name read as a number, or looked up in the wrong file."""
    var settings = _fs_settings("fs-names", 'client_group = "builders"\nowner = "builder:builders"\n')
    assert_equal(settings.text("fs.owner"), "2001:3001")
    assert_equal(settings.number("fs.client_group"), UInt64(3001))
    assert_equal(settings.text("fs.mountpoint").endswith("/mnt"), True)
    assert_equal(settings.text("fs.control_socket").endswith("/run/control.sock"), True)
    assert_equal(settings.flag("fs.put"), False)
    _fs_refused("fs-nogroup", 'client_group = "nobody-here"\nowner = "0:0"\n',
        'interface[1].params.client_group: "nobody-here" is neither a group id nor the name of a group of this system')
    _fs_refused("fs-nouser", 'client_group = "0"\nowner = "ghost:0"\n',
        'interface[1].params.owner: "ghost" is neither a user id nor the name of a user of this system')
    _fs_refused("fs-big", 'client_group = "0"\nowner = "4294967296:0"\n', "interface[1].params.owner: the user id 4294967296 is too large")
    _fs_refused("fs-pair", 'client_group = "0"\nowner = "1"\n',
        'interface[1].params.owner: must be user:group, two parts joined by one colon, each a number or a name of this system, not "1"')
    _fs_refused("fs-pair-empty", 'client_group = "0"\nowner = ":1"\n',
        'interface[1].params.owner: must be user:group, two parts joined by one colon, each a number or a name of this system, not ":1"')
    _fs_refused("fs-owner-kind", 'client_group = "0"\nowner = 5\n', 'interface[1].params.owner: expected "user:group" or a table { subids_of, id }')
    _fs_refused("fs-no-group", 'owner = "0:0"\n', "interface[1].params.client_group: it is needed")
    _fs_refused("fs-no-owner", 'client_group = "0"\n', "interface[1].params.owner: it is needed")


def test_the_owner_from_subordinate_ids() raises:
    """`{ subids_of, id }`: the first range of 65536 ids at least of the user
    (by name, or by uid), plus the id; each fault refused. Catches a job's
    files reported as owned by the host's own users."""
    var settings = _fs_settings("sub-ok", 'client_group = "0"\nowner = { subids_of = "builder", id = 1000 }\n')
    assert_equal(settings.text("fs.owner"), "301000:311000")
    settings = _fs_settings("sub-uid", 'client_group = "0"\nowner = { subids_of = "2004", id = 1 }\n')
    assert_equal(settings.text("fs.owner"), "500001:600001")
    settings = _fs_settings("sub-high", 'client_group = "0"\nowner = { subids_of = "high", id = 65534 }\n')
    assert_equal(settings.text("fs.owner"), "4294967294:4294967294")
    _fs_refused("sub-past", 'client_group = "0"\nowner = { subids_of = "high", id = 65535 }\n',
        "interface[1].params.owner: 4294901760 + 65535 in @/subuid is 4294967295, past 4294967294, the largest id of a user or a group")
    _fs_refused("sub-outside", 'client_group = "0"\nowner = { subids_of = "builder", id = 70000 }\n',
        'interface[1].params.owner: id 70000 is outside the range of 65536 ids of the user "builder" in @/subuid, which starts at 300000')
    _fs_refused("sub-norange", 'client_group = "0"\nowner = { subids_of = "root", id = 1 }\n',
        'interface[1].params.owner: the user "root" (uid 0) has no range of at least 65536 ids in @/subuid')
    _fs_refused("sub-nouser", 'client_group = "0"\nowner = { subids_of = "typo", id = 1 }\n',
        'interface[1].params.owner: "typo" is neither a user id nor the name of a user of this system')
    _fs_refused("sub-extra", 'client_group = "0"\nowner = { subids_of = "builder", id = 1, x = 1 }\n', "interface[1].params.owner: unknown field `x`")
    _fs_refused("sub-noid", 'client_group = "0"\nowner = { subids_of = "builder" }\n', "interface[1].params.owner: missing field `id`")
    _fs_refused("sub-nouid", 'client_group = "0"\nowner = { id = 1 }\n', "interface[1].params.owner: missing field `subids_of`")


def test_a_subordinate_id_past_the_largest_id_is_refused() raises:
    """A range whose start plus the id passes 4294967294. Catches an id that
    wraps round, or is the id that means none."""
    var dir = _node_dir("sub-sum")
    _write(String(dir, "/subuid-edge"), "builder:4294967290:65536\n")
    var file = _node(dir, "", "", front=_fs_front('client_group = "0"\nowner = { subids_of = "builder", id = 5 }\n').replace("@", dir))
    var host = _accounts_host(dir)
    host.subuid_file = String(dir, "/subuid-edge")
    var run = _check(file, host)
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": interface[1].params.owner: 4294967290 + 5 in ", dir,
            "/subuid-edge is 4294967295, past 4294967294, the largest id of a user or a group\n"),
    )
    _write(String(dir, "/subuid-edge"), "builder:18446744073709551615:65536\n")
    run = _check(file, host)
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": interface[1].params.owner: 18446744073709551615 + 5 in ", dir,
            "/subuid-edge is more than 18446744073709551615, past 4294967294, the largest id of a user or a group\n"),
    )
    host.subuid_file = String(dir, "/none")
    run = _check(file, host)
    assert_true(
        run.stderr.startswith(String("tierstore: config file ", file, ": interface[1].params.owner: ", dir, "/none could not be read: ")),
        run.stderr,
    )


def test_the_paths_and_numbers_of_the_fs_interface() raises:
    """A relative mountpoint, a control socket past 103 bytes, threads out of
    range, a relative cache directory, a runtime directory in the cache, a
    control socket that is another socket of the node. Catches a file system
    that cannot mount, or serves among the cache's files."""
    _fs_refused("fs-mnt", IDS, "interface[1].params.mountpoint: must be an absolute path", mount="mnt")
    var long = String("/")
    for _ in range(100):
        long += "c"
    _fs_refused("fs-ctl", String(IDS, 'control_socket = "', long, '/c.sock"\n'),
        String("interface[1].params.control_socket: is 108 bytes; the path of a Unix socket is at most 103"))
    _fs_refused("fs-threads", String(IDS, "threads = 0\n"), "interface[1].params.threads: 0 is not between 1 and 252")
    _fs_refused("fs-run-in-cache", String(IDS, 'control_socket = "@/c.sock"\n'),
        'interface[1].params.runtime_dir: "@/cache/run" is inside local_cache.path: it is not a place for the cache\'s files',
        runtime="@/cache/run")
    _fs_refused("fs-ctl-hand", String(IDS, 'control_socket = "@/h.sock"\n'),
        'interface[1].params.control_socket: "@/h.sock" is server.handoff_socket too; the two sockets are two files',
        server='handoff_socket = "@/h.sock"\n')
    var dir = _node_dir("fs-ctl-prov")
    var front = String(
        S3, '[[interface]]\ntype = "mount-provider"\nparams = { socket = "@/p.sock" }\n\n',
        '[[interface]]\ntype = "fs"\n[interface.params]\nmountpoint = "@/mnt"\nruntime_dir = "@/run"\ncontrol_socket = "@/p.sock"\n', IDS,
    )
    var file = _node(dir, "", "", front=front.replace("@", dir))
    var run = _check(file, _accounts_host(dir))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ': interface[2].params.control_socket: "', dir,
            '/p.sock" is mount-provider interface params.socket too; the two sockets are two files\n'),
    )
    var rel = _node_dir("fs-rel-cache")
    var rfile = _node(rel, "", "", front=_fs_front(IDS).replace("@", rel))
    _edit(rfile, String('path = "', rel, '/cache"'), 'path = "cache"')
    run = _check(rfile, _accounts_host(rel))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", rfile,
            ": local_cache.path: must be an absolute path in a file with an fs interface: the file system reads the cache's files by it\n"),
    )


def test_the_nfs_table() raises:
    """The Mac's NFS front: its defaults, and each fault refused. Catches a
    mount that the kernel would end while a fill is still waited for, or a
    front listening off loopback."""
    var settings = _fs_settings("nfs-ok", String(IDS, '[interface.params.nfs]\nlisten = "127.0.0.1:0"\nmount_user = "_tier.store-1"\n'))
    assert_equal(settings.number("fs.nfs.dead_timeout"), UInt64(90000))
    assert_equal(settings.text("fs.nfs.listen"), "127.0.0.1:0")
    assert_equal(settings.text("fs.nfs.mount_user"), "_tier.store-1")
    settings = _fs_settings("nfs-default", IDS)
    assert_equal(settings.text("fs.nfs.listen"), "127.0.0.1:12049")
    var nfs = String(IDS, "[interface.params.nfs]\n")
    _fs_refused("nfs-key", String(nfs, "handoff_socket = 1\n"),
        "interface[1].params.nfs: unknown field `handoff_socket`, expected one of `listen`, `mount`, `mount_user`, `mount_wait`, `mount_retry`, `fd_cache_shards`, `fd_cache_per_shard`, `jukebox_after`, `drain_wait`, `dead_timeout`, `unmount_wait`")
    _fs_refused("nfs-shards", String(nfs, "fd_cache_shards = 0\n"), "interface[1].params.nfs.fd_cache_shards: 0 is not between 1 and 4096")
    _fs_refused("nfs-dead-short", String(nfs, 'dead_timeout = "60s"\n'),
        "interface[1].params.nfs.dead_timeout: 60000ms is not more than interface[1].params.fetch_timeout (60000ms): a fill that the server still waits for would end the mount")
    _fs_refused("nfs-dead-long", String(nfs, 'dead_timeout = "3h"\n'), "interface[1].params.nfs.dead_timeout: 10800000ms is more than 7200000ms")
    _fs_refused("nfs-dead-drain", String(nfs, 'dead_timeout = "65s"\n'),
        "interface[1].params.nfs.dead_timeout: 65000ms is not more than interface[1].params.nfs.drain_wait and interface[1].params.fetch_timeout together (70000ms): a hand-over to the next image may leave the mount unanswered that long, and the kernel would end the mount")
    _fs_refused("nfs-listen", String(nfs, 'listen = "localhost"\n'), "interface[1].params.nfs.listen: must be an address and a port, as 127.0.0.1:12049")
    _fs_refused("nfs-public", String(nfs, 'listen = "10.0.0.1:2049"\n'),
        "interface[1].params.nfs.listen: must be an IPv4 loopback address: the protocol has no authentication a network could rely on")
    _fs_refused("nfs-user", String(nfs, 'mount_user = "-x"\n'),
        "interface[1].params.nfs.mount_user: must be a user name of letters, digits, `_`, `.` and `-`, not starting with `-`")
    _fs_refused("nfs-user-char", String(nfs, 'mount_user = "a b"\n'),
        "interface[1].params.nfs.mount_user: must be a user name of letters, digits, `_`, `.` and `-`, not starting with `-`")
    _fs_refused("nfs-unmount", String(nfs, 'unmount_wait = "26s"\n'), "interface[1].params.nfs.unmount_wait: 26000ms is not between 1000ms and 25000ms")


def test_the_put_directory() raises:
    """Served when enabled on Linux, with its stage directory on the cache's
    file system; each fault refused, and the limits checked even when it is
    off. Catches a put directory served where no FUSE front is, or with keys
    the store keeps for itself."""
    var put = String(IDS, "[interface.params.put]\n")
    var settings = _fs_settings("put-ok", String(put, 'enabled = true\nprefixes = ["cas/b/"]\nstage_dir = "@/cache/put-stage"\n'))
    assert_equal(settings.flag("fs.put"), True)
    assert_equal(settings.text("fs.put.prefixes"), '["cas/b/"]')
    assert_equal(settings.number("fs.put.stage_ttl_secs"), UInt64(43200))
    settings = _fs_settings("put-off", String(put, "enabled = false\n"))
    assert_equal(settings.flag("fs.put"), False)
    _fs_refused("put-key", String(put, "later = 1\n"),
        "interface[1].params.put: unknown field `later`, expected one of `enabled`, `prefixes`, `stage_dir`, `max_object_bytes`, `max_dir_bytes`, `max_dir_files`, `min_free_bytes`, `commit_deadline_secs`, `stage_ttl_secs`, `committed_ttl_secs`")
    _fs_refused("put-zero", String(put, "max_dir_files = 0\n"), "interface[1].params.put.max_dir_files: must be at least 1")
    _fs_refused("put-ttl", String(put, "stage_ttl_secs = 900\n"), "interface[1].params.put.stage_ttl_secs: 900 is not between 901 and 604800")
    var on = String(put, "enabled = true\n")
    _fs_refused("put-noprefix", on, "interface[1].params.put.prefixes: it is needed")
    _fs_refused("put-empty", String(on, "prefixes = []\n"), "interface[1].params.put.prefixes: is empty: no key could be written")
    var bad = String("cas cas//b/ ./ / a\tb/").split(" ")
    for i in range(len(bad)):
        _fs_refused(String("put-bad-", i), String(on, 'prefixes = ["', String(bad[i]).replace("\t", "\\t"), '"]\n'),
            String("interface[1].params.put.prefixes: \"", String(bad[i]).replace("\t", "\\t"), "\" is not a key prefix of names joined by `/` and ending in `/`"))
    _fs_refused("put-reserved", String(on, 'prefixes = ["_journal/x/"]\n'),
        'interface[1].params.put.prefixes: "_journal/x/" is under a prefix the proxy keeps for itself')
    _fs_refused("put-nostage", String(on, 'prefixes = ["a/"]\n'), "interface[1].params.put.stage_dir: it is needed")
    _fs_refused("put-relstage", String(on, 'prefixes = ["a/"]\nstage_dir = "stage"\n'), "interface[1].params.put.stage_dir: must be an absolute path")
    var dir = _node_dir("put-mac")
    var file = _node(dir, "", "", front=_fs_front(String(on, 'prefixes = ["a/"]\nstage_dir = "@/cache/s"\n')).replace("@", dir))
    var host = _accounts_host(dir)
    host.linux = False
    var run = _check(file, host)
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": interface[1].params.put.enabled: the put directory is served by the FUSE frontend (Linux) alone in this release\n"),
    )


def main() raises:
    test_the_owner_and_group_by_number_and_by_name()
    test_the_owner_from_subordinate_ids()
    test_a_subordinate_id_past_the_largest_id_is_refused()
    test_the_paths_and_numbers_of_the_fs_interface()
    test_the_nfs_table()
    test_the_put_directory()
