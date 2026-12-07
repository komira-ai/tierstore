# =============================================================================
# test_not_served.mojo: each part of the Rust release this release does not
# serve is refused by name, so a node whose file has one stays on the release
# that serves it (docs/design/mojo-tierstore.md, section 5.2).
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


comptime TAIL = "; a node whose file has it stays on a release that serves it\n"


def _refused(name: String, edit_old: String, edit_new: String, rest: String, key: String, what: String) raises:
    var dir = _node_dir(name)
    var file = _node(dir, "", rest)
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    if edit_old.byte_length() > 0:
        assert_true(edit_old in text, edit_old)
        text = text.replace(edit_old, edit_new)
    _write(file, text)
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": ", key, ": is not served by this release (", what, ")", TAIL),
    )
    assert_equal(run.stdout, "")
    assert_equal(run.status, 2)


def test_hot_store_is_refused_by_name() raises:
    """A [hot_store] table: exit 2 with the line naming hot_store and what it
    is. Catches a hot tier ignored (the node would start without the tier its
    file asks for) or refused in words that do not name it."""
    _refused("ns-hot", "", "", '\n[hot_store]\nkind = "s3"\nbucket = "hot"\n', "hot_store", "the hot tier of a storage node")


def test_an_empty_hot_store_is_refused_by_name() raises:
    """An empty [hot_store] table is refused the same way. Catches a check
    that looks at the table's keys instead of the table."""
    _refused("ns-hot-empty", "", "", "\n[hot_store]\n", "hot_store", "the hot tier of a storage node")


def test_the_oci_front_is_refused_by_name() raises:
    """An [oci] table, and an interface of type "oci". Catches the OCI front
    ignored."""
    _refused("ns-oci", "", "", '\n[oci]\nlisten = "127.0.0.1:0"\n', "oci", "the OCI front")
    _refused(
        "ns-oci-entry",
        "",
        "",
        '\n[[interface]]\ntype = "oci"\nparams = { addresses = ["127.0.0.1:0"] }\n',
        "interface[1].type",
        "the OCI front",
    )


def test_a_dir_or_memory_tier_is_refused_by_name() raises:
    """cold_store.kind "dir" and "memory". Catches a cold tier of a kind this
    release cannot read taken as s3."""
    _refused("ns-dir", 'kind = "s3"', 'kind = "dir"', "", "cold_store.kind", 'a tier of kind "dir"')
    _refused("ns-memory", 'kind = "s3"', 'kind = "memory"', "", "cold_store.kind", 'a tier of kind "memory"')


def test_write_behind_is_refused_by_name() raises:
    """local_cache.outbox. Catches writes acknowledged before the cold tier
    holds them by a release that has no outbox."""
    _refused(
        "ns-outbox", 'budget = "1GiB"\n', 'budget = "1GiB"\noutbox = { path = "/x", budget = "1GiB" }\n', "",
        "local_cache.outbox", "write-behind",
    )


def test_tls_on_the_s3_front_is_refused_by_name() raises:
    """server.tls_cert_file and server.tls_key_file. Catches a front served
    in plain text to clients configured for TLS."""
    _refused(
        "ns-tls", 'bucket = "build-cas"\naccess', 'bucket = "build-cas"\ntls_cert_file = "/c.pem"\naccess', "",
        "server.tls_cert_file", "TLS on the S3 front",
    )
    _refused(
        "ns-tls-key", 'bucket = "build-cas"\naccess', 'bucket = "build-cas"\ntls_key_file = "/k.pem"\naccess', "",
        "server.tls_key_file", "TLS on the S3 front",
    )


def main() raises:
    test_hot_store_is_refused_by_name()
    test_an_empty_hot_store_is_refused_by_name()
    test_the_oci_front_is_refused_by_name()
    test_a_dir_or_memory_tier_is_refused_by_name()
    test_write_behind_is_refused_by_name()
    test_tls_on_the_s3_front_is_refused_by_name()
