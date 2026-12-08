# =============================================================================
# test_secret_keys.mojo: a key whose name looks like a secret is refused
# wherever it is, by the Rust release's rule and in its words; the value is
# never printed.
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


comptime WHY = "a secret is never in the file; give the path of the file that holds it (a key whose name ends in _file)"


def _refusal(file: String, key: String) -> String:
    return String("tierstore: config file ", file, ": ", key, ": ", WHY, "\n")


def test_a_secret_in_a_table_is_refused_and_not_shown() raises:
    """cold_store.secret_access_key: exit 2, the one line naming the key, and
    the value appears nowhere in the output. Catches a secret accepted (or
    warned as unknown and ignored) and a refusal that prints the value."""
    var dir = _node_dir("secret-table")
    var file = _node(dir, "", "")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    _write(file, text.replace('kind = "s3"\n', 'kind = "s3"\nsecret_access_key = "s3cr3t-in-the-file"\n'))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, _refusal(file, "cold_store.secret_access_key"))
    assert_equal(run.stdout, "")
    assert_equal(run.status, 2)
    assert_false("s3cr3t-in-the-file" in run.stderr)


def test_the_first_secret_in_sorted_order_is_named() raises:
    """server.api_key and cold_store.password: the Rust release scans keys
    sorted, depth first, so cold_store.password is named. Catches a scan in
    file order, which names another key than the Rust release."""
    var dir = _node_dir("secret-order")
    var file = _node(dir, 'api_key = "one"\n', "")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    _write(file, text.replace('kind = "s3"\n', 'kind = "s3"\npassword = "two"\n'))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, _refusal(file, "cold_store.password"))
    assert_equal(run.status, 2)


def test_a_secret_in_an_entry_is_named_without_an_index() raises:
    """A token in a [[policy]] entry is `policy.token`, as the Rust release
    names it. Catches a scan that skips arrays of tables."""
    var dir = _node_dir("secret-entry")
    var file = _node(dir, "", '\n[[policy]]\nprefix = "a/"\ncache = true\ntoken = "x"\n')
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, _refusal(file, "policy.token"))
    assert_equal(run.status, 2)


def test_an_unknown_secret_like_key_is_refused_not_warned() raises:
    """server.later_token is a key no release knows: it is refused as a
    secret, not warned about and ignored. Catches the unknown-key rule
    running before the secret rule."""
    var dir = _node_dir("secret-unknown")
    var file = _node(dir, 'later_token = "x"\n', "")
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, _refusal(file, "server.later_token"))
    assert_equal(run.status, 2)


def test_the_names_the_rule_allows_load() raises:
    """server.min_secret_bytes (the one name exempted) and keys ending in
    _file (access_key_file, credentials_file of the node file) load: exit 0,
    nothing printed. Catches a rule that refuses the paths of key files."""
    var dir = _node_dir("secret-allowed")
    var file = _node(dir, "min_secret_bytes = 20\n", "")
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)


def main() raises:
    test_a_secret_in_a_table_is_refused_and_not_shown()
    test_the_first_secret_in_sorted_order_is_named()
    test_a_secret_in_an_entry_is_named_without_an_index()
    test_an_unknown_secret_like_key_is_refused_not_warned()
    test_the_names_the_rule_allows_load()
