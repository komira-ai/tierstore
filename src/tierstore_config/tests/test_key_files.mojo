# =============================================================================
# test_key_files.mojo: the checks `--check-config` makes after the file
# loads: the key files of [server] (the file itself, its owner, its mode,
# its form), distinct key ids, the shortest secret, the bucket's name, the
# waits that must not be zero, and the warnings of the removed read grant.
# A refusal names the setting and the file, and never a secret.
# =============================================================================

from std.ffi import external_call
from std.os import getenv, makedirs, stat
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import CheckRun, HostFacts, RunFlags, Settings, check_config_run, load_config
from tierstore_config.keys import read_access_key
from std.os import symlink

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


def _key(dir: String, name: String, text: String) raises -> String:
    var path = String(dir, "/", name)
    _write(path, text)
    _chmod_600(path)
    return path^


def _key_refused(name: String, server: String, files: List[String], texts: List[String], line: String) raises:
    """The node with the key files `files` (each `texts`) and `server` added
    is refused, after it loads, with `line` (`@` its directory)."""
    var dir = _node_dir(name)
    for i in range(len(files)):
        _ = _key(dir, files[i], texts[i])
    var file = _node(dir, server.replace("@", dir), "")
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, String("tierstore: ", line.replace("@", dir), "\n"))
    assert_equal(run.stdout, "")
    assert_equal(run.status, 2)
    for secret in String("fixture-secret-of-access sssssssssssssssssssssss0 sssssssssssssssssssssss1").split(" "):
        assert_false(String(secret) in run.stderr, "a refusal shows a secret")


def _one(name: String, setting: String, text: String, line: String) raises:
    var files = List[String]()
    files.append("k.key")
    var texts = List[String]()
    texts.append(text)
    _key_refused(name, String(setting, ' = ["@/k.key"]\n'), files, texts, line)


comptime JSON_TEXT = "not JSON of exactly access_key_id and secret_access_key, both non-empty strings"
comptime S0 = "sssssssssssssssssssssss0"
comptime S1 = "sssssssssssssssssssssss1"


def test_a_key_file_must_be_the_owners_alone() raises:
    """A link, a missing file, a file of another user, a file others may
    read. Catches a key another user could read or swap."""
    var dir = _node_dir("kf-link")
    var file = _node(dir, "", "")
    _edit(file, String('access_key_file = "', dir, '/access.key"'), String('access_key_file = "', dir, '/link.key"'))
    symlink(String(dir, "/access.key"), String(dir, "/link.key"))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, String("tierstore: server.access_key_file ", dir, "/link.key: is a symbolic link; name the file itself\n"))
    _edit(file, "/link.key", "/none.key")
    run = _check(file, _host(dir))
    assert_equal(run.stderr, String("tierstore: server.access_key_file ", dir, "/none.key: No such file or directory (os error 2)\n"))
    _edit(file, "/none.key", "/access.key")
    var other = _host(dir)
    other.euid = other.euid + 1
    run = _check(file, other)
    assert_equal(run.stderr, String("tierstore: server.access_key_file ", dir, "/access.key: is not owned by the user the server runs as\n"))
    var p = String(dir, "/access.key")
    # SAFETY: `p` owns the NUL-terminated path past this synchronous call.
    var rc = external_call["chmod", Int32](p.as_c_string_slice().unsafe_ptr(), UInt32(0o640))
    assert_equal(Int(rc), 0)
    run = _check(file, _host(dir))
    assert_equal(run.stderr, String("tierstore: server.access_key_file ", dir, "/access.key: others can read it; make it mode 0600\n"))


def test_the_two_forms_of_an_access_key() raises:
    """JSON of exactly the id and the secret, or two lines; each malformed
    one refused. Catches a key whose id or secret is empty."""
    var json = String('{"access_key_id":"AKIDJSON","secret_access_key":"', S0, '"}')
    var files = List[String]()
    files.append("k.key")
    var texts = List[String]()
    texts.append(json)
    var dir = _node_dir("kf-json")
    _ = _key(dir, "k.key", json)
    var file = _node(dir, String('read_only_key_files = ["', dir, '/k.key"]\n'), "")
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)
    var form = "not JSON of exactly access_key_id and secret_access_key, both non-empty strings"
    _one("kf-json-extra", "read_only_key_files", '{"access_key_id":"A","secret_access_key":"x","more":1}',
        String("server.read_only_key_files @/k.key: ", form))
    _one("kf-json-empty", "read_only_key_files", '{"access_key_id":"","secret_access_key":"x"}', String("server.read_only_key_files @/k.key: ", form))
    _one("kf-json-kind", "read_only_key_files", '{"access_key_id":1,"secret_access_key":"x"}', String("server.read_only_key_files @/k.key: ", form))
    _one("kf-json-bad", "read_only_key_files", "{nope", String("server.read_only_key_files @/k.key: ", form))
    _one("kf-lines", "read_only_key_files", "AKIDONE\n\n",
        "server.read_only_key_files @/k.key: the id is on the first line and the secret on the second")
    _one("kf-empty", "read_only_key_files", "", "server.read_only_key_files @/k.key: the id is on the first line and the secret on the second")


def test_the_presign_gc_and_scoped_keys() raises:
    """A good key of each kind loads; each fault of each is refused. Catches
    a key with rights the file did not give it."""
    var dir = _node_dir("kf-kinds")
    var presign = _key(dir, "p.key", String('{"access_key_id":"AKIDP","secret_access_key":"', S0, '","ceiling":{"prefix":"up/","max_expires_secs":3600,"max_object_bytes":1048576}}'))
    var gc = _key(dir, "g.key", String('{"access_key_id":"AKIDG","secret_access_key":"', S0, '","prefix":"cas/"}'))
    var scoped = _key(dir, "s.key", String('{"access_key_id":"AKIDS","secret_access_key":"', S1, '","read_prefixes":["cas/"],"write_prefixes":["a/b/"],"delete_prefixes":[]}'))
    var file = _node(dir, String('presign_key_files = ["', presign, '"]\ngc_key_files = ["', gc, '"]\nscoped_key_files = ["', scoped, '"]\n'), "")
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)
    var bad = "invalid presigning key: "
    var p = "server.presign_key_files @/k.key: "
    var ceiling = String('{"access_key_id":"AKIDP","secret_access_key":"', S0, '","ceiling":{"prefix":"')
    _one("kp-form", "presign_key_files", '{"access_key_id":"A"}', String(p, "not JSON of exactly access_key_id, secret_access_key and a ceiling"))
    _one("kp-ceiling", "presign_key_files", String('{"access_key_id":"A","secret_access_key":"', S0, '","ceiling":{"prefix":"a/"}}'),
        String(p, "not JSON of exactly access_key_id, secret_access_key and a ceiling"))
    _one("kp-ceiling-kind", "presign_key_files", String(ceiling, 'a/","max_expires_secs":"1","max_object_bytes":1}}'),
        String(p, "not JSON of exactly access_key_id, secret_access_key and a ceiling"))
    _one("kp-odd", "presign_key_files", String('{"access_key_id":"A/B","secret_access_key":"', S0, '","ceiling":{"prefix":"a/","max_expires_secs":1,"max_object_bytes":1}}'),
        String(p, bad, "the id or the secret is empty, or the id is odd"))
    _one("kp-prefix", "presign_key_files", String(ceiling, '_journal/","max_expires_secs":1,"max_object_bytes":1}}'),
        String(p, bad, "the ceiling prefix is not a valid prefix"))
    _one("kp-slash", "presign_key_files", String(ceiling, 'a","max_expires_secs":1,"max_object_bytes":1}}'),
        String(p, bad, "the ceiling prefix does not end in /"))
    _one("kp-expires", "presign_key_files", String(ceiling, 'a/","max_expires_secs":604801,"max_object_bytes":1}}'),
        String(p, bad, "max_expires_secs is from 1 to 604800"))
    _one("kp-bytes", "presign_key_files", String(ceiling, 'a/","max_expires_secs":1,"max_object_bytes":0}}'),
        String(p, bad, "max_object_bytes is from 1 to 5368709120"))
    var g = "server.gc_key_files @/k.key: "
    _one("kg-form", "gc_key_files", "[]", String(g, "not JSON of exactly access_key_id, secret_access_key and prefix"))
    _one("kg-kind", "gc_key_files", '{"access_key_id":"A","secret_access_key":"x","prefix":1}', String(g, "not JSON of exactly access_key_id, secret_access_key and prefix"))
    _one("kg-empty", "gc_key_files", '{"access_key_id":"A","secret_access_key":"","prefix":"a/"}', String(g, bad, "the id or the secret is empty, or the id is odd"))
    _one("kg-prefix", "gc_key_files", String('{"access_key_id":"A","secret_access_key":"', S0, '","prefix":"a"}'), String(g, bad, "the prefix is not a valid prefix ending in /"))
    var s = "server.scoped_key_files @/k.key: "
    var scope = String('{"access_key_id":"A","secret_access_key":"', S0, '","read_prefixes":')
    _one("ks-form", "scoped_key_files", '{"access_key_id":"A"}',
        String(s, "not JSON of exactly access_key_id, secret_access_key, read_prefixes, write_prefixes and delete_prefixes (the last three lists of strings)"))
    _one("ks-list", "scoped_key_files", String(scope, '[1],"write_prefixes":[],"delete_prefixes":[]}'),
        String(s, "not JSON of exactly access_key_id, secret_access_key, read_prefixes, write_prefixes and delete_prefixes (the last three lists of strings)"))
    _one("ks-id", "scoped_key_files", '{"access_key_id":1,"secret_access_key":"x","read_prefixes":[],"write_prefixes":[],"delete_prefixes":[]}',
        String(s, "not JSON of exactly access_key_id, secret_access_key, read_prefixes, write_prefixes and delete_prefixes (the last three lists of strings)"))
    _one("ks-empty", "scoped_key_files", String(scope, '[],"write_prefixes":[],"delete_prefixes":[]}'), String(s, bad, "the three prefix lists are all empty"))
    _one("ks-prefix", "scoped_key_files", String(scope, '["a"],"write_prefixes":[],"delete_prefixes":[]}'), String(s, bad, "a prefix is not a valid prefix ending in /"))
    _one("ks-reserved", "scoped_key_files", String(scope, '["a/_tiering/"],"write_prefixes":[],"delete_prefixes":[]}'),
        String(s, bad, "a prefix is, or contains, _journal/, _tiering/ or _entries/"))
    _one("ks-odd", "scoped_key_files", '{"access_key_id":"A=","secret_access_key":"x","read_prefixes":["a/"],"write_prefixes":[],"delete_prefixes":[]}',
        String(s, bad, "the id or the secret is empty, or the id is odd"))


def test_a_name_is_not_a_prefix_a_key_may_cover() raises:
    """A prefix with a character XML forbids, a dot segment, past 1024
    bytes, a leading slash, a prefix of the store's own. Catches a scope
    over keys the front refuses to store."""
    var scope = String('{"access_key_id":"A","secret_access_key":"', S0, '","read_prefixes":["')
    var tail = '"],"write_prefixes":[],"delete_prefixes":[]}'
    var why = "server.scoped_key_files @/k.key: invalid presigning key: a prefix is not a valid prefix ending in /"
    var long = String()
    for _ in range(1025):
        long += "a"
    var names = List[String]()
    names.append("a\\u0001b/")
    names.append("a/./")
    names.append(String(long, "/"))
    names.append("/a/")
    names.append("_jour")
    names.append("a\\uffffb/")
    for i in range(len(names)):
        _one(String("kn-", i), "scoped_key_files", String(scope, names[i], tail), why)


def test_the_ids_of_the_keys_are_distinct() raises:
    """The full key's id in a read-only file, and a gc key's id in a scoped
    file. Catches a request that could be signed by either of two keys."""
    var files = List[String]()
    files.append("r.key")
    var texts = List[String]()
    texts.append("AKIDFIXTURE\nanother-secret-of-24-bytes\n")
    _key_refused("id-ro", 'read_only_key_files = ["@/r.key"]\n', files, texts,
        'the access key id "AKIDFIXTURE" is used twice among server.access_key_file and server.read_only_key_files')
    files.append("g.key")
    texts[0] = String('{"access_key_id":"AKIDS","secret_access_key":"', S0, '","read_prefixes":["a/"],"write_prefixes":[],"delete_prefixes":[]}')
    texts.append(String('{"access_key_id":"AKIDS","secret_access_key":"', S1, '","prefix":"a/"}'))
    _key_refused("id-gc", 'scoped_key_files = ["@/r.key"]\ngc_key_files = ["@/g.key"]\n', files, texts,
        'the access key id "AKIDS" is used twice among the key flags')


def test_a_secret_shorter_than_the_least_is_refused() raises:
    """min_secret_bytes above the access key's secret: the line names the
    setting, the id and the lengths, never the secret. Catches a guessable
    secret accepted."""
    var files = List[String]()
    var texts = List[String]()
    _key_refused("short", "min_secret_bytes = 25\n", files, texts,
        'server.access_key_file: the secret of the access key "AKIDFIXTURE" has 24 bytes; at least 25 are required (server.min_secret_bytes)')


def test_the_checks_after_the_load() raises:
    """A bucket named like a probe path, a zero request timeout, a zero body
    timeout; the read grant's settings are warned about and ignored. Catches
    a node whose probes or requests could never answer."""
    var none = List[String]()
    _refused_after("probe", "", "", 'bucket = "build-cas"\naccess', 'bucket = "healthz"\naccess', 'server.bucket "healthz" is the name of a probe path')
    _key_refused("s3-zero", 's3_request_timeout = "0s"\n', none, none, "server.s3_request_timeout must be longer than zero")
    _key_refused("body-zero", 'body_idle_timeout = "0s"\n', none, none, "server.body_idle_timeout must be longer than zero")
    var dir = _node_dir("grant")
    var file = _node(dir, String('grant_key_files = ["', dir, '/none"]\ngrant_max_lifetime = "1h"\n'), "")
    var run = _check(file, _host(dir))
    assert_equal(
        run.stderr,
        String(
            "tierstore: server.grant_key_files is ignored: the read grant was removed; use a presigned GET URL\n",
            "tierstore: server.grant_max_lifetime is ignored: the read grant was removed; use a presigned GET URL\n",
        ),
    )
    assert_equal(run.status, 0)


def _key_said(path: String, host: HostFacts) -> String:
    """The id and secret `read_access_key` reads, or its refusal."""
    try:
        var key = read_access_key("--key-file", path, host)
        return String(key.id, " ", key.secret)
    except e:
        return String(e)


def test_a_key_to_sign_with_is_an_access_key_or_a_scoped_key() raises:
    """`tree put` signs with either form of an access key or with a scoped
    key; a file that is neither is refused in the words of an access key, and
    a file that cannot be read with the read's words."""
    var dir = _node_dir("sign_with")
    var host = _host(dir)
    var lines = _key(dir, "lines.key", "AKIDLINES\n  secret-of-lines  \n")
    assert_equal(_key_said(lines, host), "AKIDLINES secret-of-lines")
    var json = _key(dir, "json.key", '{"access_key_id": "AKIDJSON", "secret_access_key": "secret-of-json"}')
    assert_equal(_key_said(json, host), "AKIDJSON secret-of-json")
    var scoped = _key(
        dir,
        "scoped.key",
        String(
            '{"access_key_id": "AKIDSCOPED", "secret_access_key": "', S0, '", "read_prefixes": ["cas/"], ',
            '"write_prefixes": ["cas/"], "delete_prefixes": []}',
        ),
    )
    assert_equal(_key_said(scoped, host), String("AKIDSCOPED ", S0))
    var neither = _key(dir, "neither.key", '{"access_key_id": "AKIDNONE"}')
    assert_equal(_key_said(neither, host), String("--key-file ", neither, ": ", JSON_TEXT))
    var gone = String(dir, "/gone.key")
    assert_equal(_key_said(gone, host), String("--key-file ", gone, ": No such file or directory (os error 2)"))


def main() raises:
    test_a_key_file_must_be_the_owners_alone()
    test_the_two_forms_of_an_access_key()
    test_the_presign_gc_and_scoped_keys()
    test_a_name_is_not_a_prefix_a_key_may_cover()
    test_the_ids_of_the_keys_are_distinct()
    test_a_secret_shorter_than_the_least_is_refused()
    test_the_checks_after_the_load()
    test_a_key_to_sign_with_is_an_access_key_or_a_scoped_key()
