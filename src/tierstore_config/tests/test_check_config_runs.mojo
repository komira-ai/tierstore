# =============================================================================
# test_check_config_runs.mojo: the farm's node files under --check-config.
#
# The host configurations the build farm runs (crates/tierstore/tests/
# live_configs/, staged at their path by BUCK's `test_data`) are checked as
# the Rust release's crates/tierstore/tests/live_configs.rs checks them: each
# file is moved onto a scratch directory with fixture key files of mode 0600,
# its farm accounts replaced by the numeric ids of this process, and run
# through `--config <file> --check-config` with no state directory. The two
# files of today exit 0 and print nothing; the Mac's file from before its
# switch to one process exits 2 with the two lines the Rust binary prints.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import CheckRun, HostFacts, check_config_run

comptime LIVE = "crates/tierstore/tests/live_configs/"
comptime GIB: UInt64 = 1 << 30
comptime NO_FS = 'a mount-provider needs an [[interface]] with type = "fs" in the same file: the provider answers directories under that interface\'s mount, and no other process serves one (tierstore fs is no longer a process of its own)'
comptime FILL_SOCKET_NOTE = "tierstore: local_cache.fill_socket is ignored: no fill socket is served, the file system of an fs interface calls the cache in this process"


def _chmod_600(path: String) raises:
    var p = path
    # SAFETY: `p` owns the NUL-terminated path and lives past this
    # synchronous call; chmod(2) keeps no pointer to it.
    var rc = external_call["chmod", Int32](p.as_c_string_span().ptr(), UInt32(0o600))
    assert_equal(Int(rc), 0, String("chmod 0600 of ", path))


def _read(path: String) raises -> String:
    with open(path, "r") as f:
        return f.read()


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(String(dir, "/etc"), exist_ok=True)
    makedirs(String(dir, "/cache/build-cas"), exist_ok=True)
    return dir^


def _count(text: String, part: String) -> Int:
    var n = 0
    var at = text.find(part).or_else(-1)
    while at >= 0:
        n += 1
        at = text.find(part, at + part.byte_length()).or_else(-1)
    return n


def _swap(text: String, old: String, new: String, count: Int) raises -> String:
    """`text` with every `old` replaced by `new`, where `old` occurs exactly
    `count` times."""
    assert_equal(_count(text, old), count, String(old, " occurs a number of times other than ", count))
    return text.replace(old, new)


def _ids(dir: String) raises -> Tuple[Int, Int]:
    """The user and group ids of the files this process writes in `dir`."""
    var probe = String(dir, "/ids")
    _write(probe, "")
    var st = stat(probe)
    return (Int(st.st_uid), Int(st.st_gid))


def _write_keys(dir: String, names: List[String]) raises -> List[String]:
    """Writes the key files `names` (mode 0600, a key id and a secret of
    their own each) and the facts file of hostkeeper; returns the secrets."""
    var secrets = List[String]()
    for n in range(len(names)):
        var path = String(dir, "/etc/", names[n])
        var number = String(n)
        while number.byte_length() < 4:
            number = String("0", number)
        var secret = String("integration-fixture-secret-", number)
        _write(path, String("AKIDINTEG", n, "\n", secret, "\n"))
        _chmod_600(path)
        secrets.append(secret)
    _write(String(dir, "/facts.json"), '{"schema":1,"host_id":"node-1"}\n')
    return secrets^


def _write_scoped_key(dir: String, name: String) raises -> String:
    var secret = String("integration-scoped-secret-0000")
    var path = String(dir, "/etc/", name)
    _write(
        path,
        String(
            '{"access_key_id":"AKIDSCOPED","secret_access_key":"',
            secret,
            '","read_prefixes":["cas/"],"write_prefixes":[],"delete_prefixes":[]}\n',
        ),
    )
    _chmod_600(path)
    return secret^


def _assert_rebased(text: String, dir: String) raises:
    """Every quoted absolute path of `text` is below `dir`."""
    var inside = String('"', dir, "/")
    var at = text.find('"/').or_else(-1)
    while at >= 0:
        assert_true(
            text.find(inside, at).or_else(-1) == at,
            String("a path outside the scratch directory: ", text[byte=at:]),
        )
        at = text.find('"/', at + 2).or_else(-1)


def _linux_on(dir: String) raises -> String:
    var ids = _ids(dir)
    var text = _read(String(LIVE, "linux-build-node.toml"))
    text = _swap(text, "params = { port = 9300 }", 'params = { addresses = ["127.0.0.1:0"] }', 1)
    text = _swap(text, '"/var/lib/tierstore/', String('"', dir, "/state/"), 2)
    text = _swap(text, '"/run/tierstore/fs"', String('"', dir, '/mnt"'), 2)
    text = _swap(
        text,
        "tree_list_ram_bytes = 2147483648\n",
        String('tree_list_ram_bytes = 2147483648\nruntime_dir = "', dir, '/run"\n'),
        1,
    )
    text = _swap(text, '"/var/lib/tierstore-cache/', String('"', dir, "/cache/"), 2)
    text = _swap(text, '"/etc/tierstore/', String('"', dir, "/etc/"), 4)
    text = _swap(text, '"/var/lib/hostkeeper/facts.json"', String('"', dir, '/facts.json"'), 1)
    text = _swap(text, 'client_group = "tierstore"', String('client_group = "', ids[1], '"'), 1)
    text = _swap(
        text,
        'owner        = { subids_of = "jsjob", id = 1000 }',
        String('owner        = "', ids[0], ":", ids[1], '"'),
        1,
    )
    _assert_rebased(text, dir)
    return text^


def _mac_on(file: String, dir: String, mounts: Int) raises -> String:
    """The Mac file `file` (today's, or the one from before the switch, which
    names its mount `mounts` times) moved onto `dir`."""
    var ids = _ids(dir)
    var text = _read(String(LIVE, file))
    text = _swap(text, '"127.0.0.1:9300"', '"127.0.0.1:0"', 1)
    text = _swap(text, 'listen = "127.0.0.1:12049"', 'listen = "127.0.0.1:0"', mounts - 1)
    text = _swap(text, '"/private/var/tierstore/fs"', String('"', dir, '/mnt"'), mounts)
    text = _swap(text, '"/var/lib/hostkeeper/facts.json"', String('"', dir, '/facts.json"'), 1)
    text = text.replace('"/usr/local/tierstore/', String('"', dir, "/"))
    text = _swap(text, 'client_group = "_tierstore"', String('client_group = "', ids[1], '"'), mounts - 1)
    text = _swap(
        text,
        'owner        = "_tierstore:_tierstore"',
        String('owner        = "', ids[0], ":", ids[1], '"'),
        mounts - 1,
    )
    _assert_rebased(text, dir)
    return text^


def _host(dir: String) raises -> HostFacts:
    """This process as the host: its own user, 64 GiB of memory, no state
    directory (the Rust test runs the binary with an empty environment)."""
    return HostFacts(euid=UInt32(_ids(dir)[0]), memory_bytes=64 * GIB)


def _check(file: String, host: HostFacts) raises -> CheckRun:
    var args = List[String]()
    args.append("--config")
    args.append(file)
    args.append("--check-config")
    return check_config_run(args, host)


def _assert_no_secret(run: CheckRun, secrets: List[String]) raises:
    for secret in secrets:
        assert_false(secret in run.stdout or secret in run.stderr, "the output holds the secret of a key file")


def test_the_linux_build_node_file_is_accepted() raises:
    """The Linux build node's file exits 0 and prints nothing, and no
    secret. Catches a key, a value or a combination of the farm's file that
    this release refuses, which would leave the host restarting after the
    switch."""
    var dir = _scratch("lc-linux")
    var names = List[String]()
    names.append("access.key")
    names.append("mac-build-upstream-1.key")
    names.append("swfs.credentials")
    var secrets = _write_keys(dir, names)
    secrets.append(_write_scoped_key(dir, "build-cold.key"))
    var file = String(dir, "/config.toml")
    _write(file, _linux_on(dir))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.stdout, "")
    assert_equal(run.status, 0)
    _assert_no_secret(run, secrets)


def test_the_mac_build_node_file_is_accepted() raises:
    """The Mac build node's file exits 0 and prints nothing, and no secret.
    Catches the same as the Linux file, for the NFS-served Mac shape."""
    var dir = _scratch("lc-mac")
    var names = List[String]()
    names.append("access.key")
    names.append("daemons.key")
    names.append("upstream.key")
    var secrets = _write_keys(dir, names)
    var file = String(dir, "/tierstore.toml")
    _write(file, _mac_on("mac-build-node.toml", dir, 2))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.stdout, "")
    assert_equal(run.status, 0)
    _assert_no_secret(run, secrets)


def test_the_mac_file_from_before_the_switch_is_refused() raises:
    """The Mac's file from before its switch to one process has a mount
    provider and no fs interface: exit 2, nothing on standard output, and on
    standard error the fill_socket note and then the line naming the file and
    the provider's entry, word for word the Rust binary's. Catches a release
    that starts a node whose provider answers every job UNAVAILABLE, and a
    refusal that does not name what to change."""
    var dir = _scratch("lc-before")
    var names = List[String]()
    names.append("access.key")
    names.append("daemons.key")
    names.append("upstream.key")
    var secrets = _write_keys(dir, names)
    var file = String(dir, "/tierstore.toml")
    _write(file, _mac_on("mac-build-node-before-switch.toml", dir, 1))
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String(FILL_SOCKET_NOTE, "\ntierstore: config file ", file, ": interface[1].type: ", NO_FS, "\n"),
    )
    assert_equal(run.stdout, "")
    assert_equal(run.status, 2)
    _assert_no_secret(run, secrets)


def main() raises:
    test_the_linux_build_node_file_is_accepted()
    test_the_mac_build_node_file_is_accepted()
    test_the_mac_file_from_before_the_switch_is_refused()
