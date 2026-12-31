# =============================================================================
# test_cache_tables.mojo: the tables of a cache node besides [server] and
# the interfaces: the cold tier, the policies, [local_cache],
# [content_addressed], [trees], and the shape of the file. Every case is the
# test node of the helpers below with one change; `@` stands for its
# directory.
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
    var rc = external_call["chmod", Int32](p.as_c_string_span().ptr(), UInt32(0o600))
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
comptime KIND = 'kind = "s3"\n'
comptime BUDGET = 'budget = "1GiB"\n'
comptime ENDPOINT = 'endpoint = "http://127.0.0.1:8333"\n'
comptime CREDS = 'credentials_file = "@/upstream.key"\n'
comptime POLICY = 'prefix = ""\ncache = true\n'


def _cold(name: String, old: String, new: String, line: String) raises:
    _refused(name, "", "", old, new, line)


def test_the_cold_tier_is_an_s3_tier() raises:
    """A key only the hot tier has, skip_checks, no kind, an unknown kind, a
    path, no bucket. Catches a storage node's tier read as a cache node's."""
    _cold("c-hot", KIND, String(KIND, "marks_bucket = \"m\"\n"), "cold_store.marks_bucket: only [hot_store] has it")
    _cold("c-hot-head", KIND, String(KIND, "create_head_min_bytes = \"1MiB\"\n"), "cold_store.create_head_min_bytes: only [hot_store] has it")
    _cold("c-skip", KIND, String(KIND, "skip_checks = true\n"), "cold_store.skip_checks: not for a cache node")
    _cold("c-nokind", KIND, "", "cold_store.kind: it is needed")
    _cold("c-kind", KIND, 'kind = "ftp"\n', String("cold_store.kind: ", HIDDEN, "one of `memory`, `dir`, `s3`"))
    _cold("c-path", KIND, String(KIND, 'path = "/x"\n'), 'cold_store.path: not for kind "s3"')
    _cold("c-bucket", String(KIND, 'bucket = "build-cas"\n'), KIND, "cold_store.bucket: it is needed")


def test_the_endpoints_of_the_cold_tier() raises:
    """endpoint or endpoints, at least one, none twice; the list is kept in
    order. Catches a tier with no upstream, or one asked twice as often."""
    _cold("e-both", ENDPOINT, String(ENDPOINT, 'endpoints = ["http://a"]\n'), "cold_store.endpoints: give endpoint or endpoints, not both")
    _cold("e-none", ENDPOINT, "", "cold_store.endpoint: it is needed")
    _cold("e-empty", ENDPOINT, "endpoints = []\n", "cold_store.endpoints: is empty; give at least one endpoint")
    _cold("e-twice", ENDPOINT, 'endpoints = ["http://a", "http://b", "http://a"]\n', 'cold_store.endpoints: "http://a" is given twice')
    var dir = _node_dir("e-list")
    var file = _node(dir, "", "")
    _edit(file, ENDPOINT, 'endpoints = ["http://a", "http://b"]\nregion = "eu-1"\nconditional_delete = false\n')
    var settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.text("cold_store.endpoints"), '["http://a", "http://b"]')
    assert_equal(settings.text("cold_store.region"), "eu-1")
    assert_equal(settings.flag("cold_store.conditional_delete"), False)


def test_the_credentials_of_the_cold_tier() raises:
    """The credential sources and their files: each pairing the Rust release
    refuses is refused; a source with no file loads. Catches credentials read
    from two places, or none."""
    _cold("k-source", CREDS, String(CREDS, 'credential_source = "vault"\n'),
        String("cold_store.credential_source: ", HIDDEN, "one of `file`, `auto`, `environment`, `profile`, `web-identity`, `container`, `instance-metadata`"))
    _cold("k-profile", CREDS, String(CREDS, 'credential_profile = "p"\n'), 'cold_store.credential_profile: only for the credential sources "profile" and "auto"')
    _cold("k-nofile", CREDS, "", "cold_store.credentials_file: it is needed")
    _cold("k-both", CREDS, String(CREDS, 'credential_source = "environment"\n'),
        'cold_store.credentials_file: not with credential_source = "environment": the credentials come from the one or the other')
    var dir = _node_dir("k-profile-ok")
    var file = _node(dir, "", "")
    _edit(file, String('credentials_file = "', dir, '/upstream.key"\n'), 'credential_source = "profile"\ncredential_profile = "build"\n')
    var settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.text("cold_store.credential_source"), "profile")
    assert_equal(settings.text("cold_store.credential_profile"), "build")
    assert_false(settings.has("cold_store.credentials_file"))


def _policy(name: String, policies: String, line: String) raises:
    _refused(name, "", policies, POLICY, 'prefix = "z/"\ncache = true\n', line)


def test_the_policies() raises:
    """Each fault of a policy and of the list: a prefix without a slash or
    under the store's own, two equal or overlapping prefixes, no policy that
    keeps, the levels of write-behind, an empty order. Catches a prefix
    served by two policies, or writes answered before the upstream has them."""
    var entry = String("\n[[policy]]\n")
    _policy("pol-slash", String(entry, 'prefix = "a"\n'), 'policy[1].prefix: "a" does not end in /')
    _policy("pol-reserved", String(entry, 'prefix = "_tiering/x/"\n'), 'policy[1].prefix: "_tiering/x/" is under "_tiering/", which tierstore keeps for itself')
    _policy("pol-same", String(entry, 'prefix = "z/"\n'), 'policy[1].prefix: "z/" is also the prefix of policy[0]')
    _policy("pol-over", String(entry, 'prefix = "z/y/"\n'), 'policy[1].prefix: "z/y/" overlaps "z/" of policy[0]')
    _policy("pol-noprefix", String(entry, "cache = true\n"), "policy[1].prefix: it is needed")
    _policy("pol-ack", String(entry, 'prefix = "a/"\nack = "never"\n'), String("policy[1].ack: ", HIDDEN, "one of `page`, `disk`, `hot`, `cold`"))
    _policy("pol-writers", String(entry, 'prefix = "a/"\nwriters = "all"\n'), "policy[1].writers: the one value is \"node\": the prefix is this node's alone")
    _policy("pol-page", String(entry, 'prefix = "a/"\nack = "page"\n'),
        'policy[1].ack: "page" is answered before the upstream has the write, which only a prefix one node owns may be: it needs writers = "node"')
    _policy("pol-node", String(entry, 'prefix = "a/"\nack = "disk"\nwriters = "node"\n'),
        "policy[1].writers: no prefix is open to write-behind in this release: every write is sent to the upstream before it is answered; leave it out")
    _policy("pol-order", String(entry, 'prefix = "a/"\norder = ""\n'), "policy[1].order: it names an order group: give a name")
    _policy("pol-revalidate", String(entry, 'prefix = "a/"\nrevalidate_after = "1h"\n'),
        "policy[1].revalidate_after: a policy without cache = true keeps nothing to check: give it cache = true or leave out revalidate_after")
    _policy("pol-revalidate-kind", String(entry, 'prefix = "a/"\ncache = true\nrevalidate_after = "1d"\n'),
        String("policy[1].revalidate_after: ", HIDDEN, 'a duration such as "15m" (a number and ms, s, m or h)'))
    _policy("pol-cold", String(entry, 'prefix = "a/"\nack = "cold"\n'),
        'policy[1].ack: "cold" is more than this node confirms: its writes are answered when its upstream has them, which counts as "hot"')
    _refused("pol-keep", "", "", "cache = true\n", "cache = false\n", "policy: no policy has cache = true, so nothing would be kept")
    _refused("pol-none", "", "", String("[[policy]]\n", POLICY), "", "policy: no policy has cache = true, so nothing would be kept")
    _refused("pol-list", "", "", String("[[policy]]\n", POLICY), "", String("policy: ", HIDDEN, "a sequence"), front=String("policy = 1\n", S3_FRONT))
    _refused("pol-entry", "", "", String("[[policy]]\n", POLICY), "", String("policy[0]: ", HIDDEN, "struct Policy"), front=String("policy = [1]\n", S3_FRONT))
    _accepted("pol-cold-ok", "", '\n[[policy]]\nprefix = "a/"\nack = "cold"\norder = "g"\n', BUDGET, String(BUDGET, 'upstream_level = "cold"\n'))


def _cache(name: String, extra: String, line: String) raises:
    _refused(name, "", "", BUDGET, String(BUDGET, extra), line)


def test_the_local_cache() raises:
    """Each fault of [local_cache], in the Rust release's words. Catches a
    cache that cannot hold what it is given, or evicts at the wrong marks."""
    _refused("lc-path", "", "", 'path = "@/cache"\n', "", "local_cache.path: it is needed")
    _refused("lc-budget", "", "", BUDGET, "", "local_cache.budget: it is needed")
    _refused("lc-budget-zero", "", "", BUDGET, "budget = 0\n", "local_cache.budget: 0 is not between 1 and 18446744073709551615")
    _refused("lc-budget-neg", "", "", BUDGET, "budget = -1\n", "local_cache.budget: a size is not negative")
    _refused("lc-budget-kind", "", "", BUDGET, "budget = true\n", String("local_cache.budget: ", HIDDEN, 'a number of bytes, or a string such as "500GiB"'))
    _refused("lc-budget-text", "", "", BUDGET, 'budget = "1 GB"\n', "local_cache.budget: not a size; use a number and B, KiB, MiB, GiB or TiB, as in 500GiB")
    _cache("lc-layout", 'layout = "flat"\n', 'local_cache.layout: the only layout is "digest-v1"')
    _cache("lc-off", "cache = false\n", "local_cache.cache: false turns the cache off; leave out [local_cache] to run without one")
    _cache("lc-high", "high_water = 101\n", "local_cache.high_water: 101 is not between 1 and 100")
    _cache("lc-floor", "free_floor = 100\n", "local_cache.free_floor: 100 is not between 0 and 99")
    _cache("lc-low", "low_water = 90\n", "local_cache.low_water: must be below high_water")
    _cache("lc-crit", "critical = 80\n", "local_cache.high_water: must not be above critical")
    _cache("lc-fills", "max_concurrent_fills = 0\n", "local_cache.max_concurrent_fills: 0 is not between 1 and 64")
    _cache("lc-buffers", "read_buffers = 1\n", "local_cache.read_buffers: 1 is not between 2 and 65536")
    _cache("lc-deadline", 'keep_deadline = "0s"\n', "local_cache.keep_deadline: must be above 0")
    _cache("lc-wait", 'keep_wait = "2m"\n', "local_cache.keep_deadline: must not be below keep_wait (the default is 60s: set both)")
    _cache("lc-level", 'upstream_level = "disk"\n', 'local_cache.upstream_level: the upstream is a store: "hot" or "cold"')
    _cache("lc-level-kind", 'upstream_level = "warm"\n', String("local_cache.upstream_level: ", HIDDEN, "one of `page`, `disk`, `hot`, `cold`"))
    _cache("lc-chunk", "fill_chunk = 1\n", "local_cache.fill_chunk: 1 is not between 4096 and 1073741824")
    _cache("lc-round", 'scrub_tick = "2s"\nscrub_min_round = "1s"\n', "local_cache.scrub_min_round: must be at least 2s (scrub_tick: the scrub ticks that often), or 0s for no minimum")
    _cache("lc-round-ms", 'scrub_tick = "1500ms"\nscrub_min_round = "1s"\n', "local_cache.scrub_min_round: must be at least 1500ms (scrub_tick: the scrub ticks that often), or 0s for no minimum")
    _cache("lc-whole", 'whole_fill_limit = "2GiB"\n', "local_cache.whole_fill_limit: 2147483648 is not between 1 and 1073741824")
    _cache("lc-pin", 'pin_limit = "2GiB"\n', "local_cache.pin_limit: 2147483648 is not between 0 and 1073741824")
    _cache("lc-rate", 'scrub_rate = "fast"\n', String("local_cache.scrub_rate: ", HIDDEN, 'a rate such as "50MiB/s", or "off"'))
    _cache("lc-rate-kind", "scrub_rate = 5\n", String("local_cache.scrub_rate: ", HIDDEN, 'a rate such as "50MiB/s", or "off"'))
    _cache("lc-through", "write_through = 1\n", String("local_cache.write_through: ", HIDDEN, "a boolean"))


def test_the_settings_of_the_local_cache() raises:
    """The defaults, and the values given. Catches a default other than the
    Rust release's."""
    var dir = _node_dir("lc-defaults")
    var settings = load_config(_node(dir, "", ""), _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.number("local_cache.read_buffers"), UInt64(128))
    assert_equal(settings.number("local_cache.whole_fill_limit"), UInt64(64) << 20)
    assert_equal(settings.number("local_cache.pin_limit"), UInt64(1) << 29)
    assert_equal(settings.number("local_cache.scrub_rate"), UInt64(16) << 20)
    assert_equal(settings.number("local_cache.keep_deadline"), UInt64(60000))
    assert_equal(settings.text("local_cache.upstream_level"), "hot")
    assert_false(settings.has("local_cache.revalidate_after"))
    assert_false(settings.has("policy[0].revalidate_after"))
    assert_false(settings.has("local_cache.put_ingest_prefixes"))
    var given = _node_dir("lc-given")
    var file = _node(given, "", "")
    _edit(file, BUDGET, String(BUDGET, 'scrub_rate = "off"\nrevalidate_after = "1h"\nhead_before_put = true\nwhole_fill_limit = 4096\n'))
    settings = load_config(file, _host(given), RunFlags.none()).settings.copy()
    assert_equal(settings.number("local_cache.scrub_rate"), UInt64(0))
    assert_equal(settings.number("local_cache.revalidate_after"), UInt64(3600000))
    assert_equal(settings.flag("local_cache.head_before_put"), True)
    assert_equal(settings.number("local_cache.whole_fill_limit"), UInt64(4096))
    _edit(file, "cache = true\n", 'cache = true\nrevalidate_after = "30s"\n')
    settings = load_config(file, _host(given), RunFlags.none()).settings.copy()
    assert_equal(settings.number("policy[0].revalidate_after"), UInt64(30000))
    var run = _check(file, _host(given))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)


def test_the_put_ingest() raises:
    """An absolute directory apart from the cache's, with write-through, and
    its prefixes: `cas/b/` when the file names none, each checked as the put
    directory's, none without a root. Catches the jobs' files taken for the
    cache's, and an ingest that takes keys of the store's own."""
    _cache("pi-rel", 'put_ingest = "put"\n', 'local_cache.put_ingest: "put" is not an absolute path')
    _cache("pi-through", 'put_ingest = "@/put"\n',
        "local_cache.put_ingest: each object the ingest stores is a put to the upstream: it needs local_cache.write_through = true, and a key of the upstream that may write")
    _cache("pi-in", 'put_ingest = "@/cache/put"\nwrite_through = true\n',
        'local_cache.put_ingest: "@/cache/put" is the cache directory, inside it or around it: the jobs\' files are not the cache\'s')
    _cache("pi-around", 'put_ingest = "@"\nwrite_through = true\n',
        'local_cache.put_ingest: "@" is the cache directory, inside it or around it: the jobs\' files are not the cache\'s')
    _refused("pi-cache-rel", "", "", 'path = "@/cache"\n', 'path = "cache"\nput_ingest = "@/put"\nwrite_through = true\n',
        "local_cache.path: must be an absolute path to be compared with local_cache.put_ingest")
    _accepted("pi-ok", "", "", BUDGET, String(BUDGET, 'put_ingest = "@/put"\nwrite_through = true\n'))
    var ingest = String(BUDGET, 'put_ingest = "@/put"\nwrite_through = true\n')
    _cache("pi-prefixes-alone", 'put_ingest_prefixes = ["a/"]\n',
        "local_cache.put_ingest_prefixes: names the prefixes of a put ingest, and local_cache.put_ingest names no root")
    _refused("pi-prefixes-empty", "", "", BUDGET, String(ingest, "put_ingest_prefixes = []\n"),
        "local_cache.put_ingest_prefixes: is empty: no key could be written")
    _refused("pi-prefixes-form", "", "", BUDGET, String(ingest, 'put_ingest_prefixes = ["_tiering/x/", "a/./"]\n'),
        'local_cache.put_ingest_prefixes: "a/./" is not a key prefix of names joined by `/` and ending in `/`')
    _refused("pi-prefixes-reserved", "", "", BUDGET, String(ingest, 'put_ingest_prefixes = ["a/", "_tiering/x/"]\n'),
        'local_cache.put_ingest_prefixes: "_tiering/x/" is under a prefix the proxy keeps for itself')
    var dir = _node_dir("pi-settings")
    var file = _node(dir, "", "")
    _edit(file, BUDGET, ingest.replace("@", dir))
    var settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.text("local_cache.put_ingest"), String(dir, "/put"))
    assert_equal(len(settings.list("local_cache.put_ingest_prefixes")), 1)
    assert_equal(settings.list("local_cache.put_ingest_prefixes")[0], "cas/b/")
    _edit(file, "write_through = true\n", 'write_through = true\nput_ingest_prefixes = ["cas/b/", "out/"]\n')
    settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.text("local_cache.put_ingest_prefixes"), '["cas/b/", "out/"]')
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, "")
    assert_equal(run.status, 0)


def test_content_addressed() raises:
    """The prefix and the hash of the objects named by their hash. Catches a
    prefix under which no key could be named, or under the store's own."""
    _refused("ca-hash", "", '\n[content_addressed]\nhash = "md5"\n', "", "", String("content_addressed.hash: ", HIDDEN, '"sha256"'))
    _refused("ca-empty", "", '\n[content_addressed]\nprefix = ""\n', "", "", 'content_addressed.prefix: the prefix is empty; give a folder such as "cas/"')
    _refused("ca-slash", "", '\n[content_addressed]\nprefix = "cas"\n', "", "", 'content_addressed.prefix: the prefix "cas" does not end in "/"')
    _refused("ca-lead", "", '\n[content_addressed]\nprefix = "/cas/"\n', "", "",
        'content_addressed.prefix: the prefix "/cas/" has an empty name: it starts with "/" or has "//"')
    _refused("ca-double", "", '\n[content_addressed]\nprefix = "a//b/"\n', "", "",
        'content_addressed.prefix: the prefix "a//b/" has an empty name: it starts with "/" or has "//"')
    _refused("ca-reserved", "", '\n[content_addressed]\nprefix = "_entries/c/"\n', "", "",
        'content_addressed.prefix: the prefix "_entries/c/" is under "_entries/", which tierstore keeps for itself')
    var dir = _node_dir("ca-ok")
    var file = _node(dir, "", '\n[content_addressed]\nprefix = "objects/"\nhash = "sha256"\n')
    assert_equal(load_config(file, _host(dir), RunFlags.none()).settings.text("content_addressed.prefix"), "objects/")


def test_the_trees() raises:
    """The tree store's numbers and words. Catches a ttl past its maximum, or
    a prefetch this release does not do."""
    _refused("tr-ttl", "", '\n[trees]\nttl = "2h"\nttl_max = "1h"\n', "", "", "trees.ttl: must not be above ttl_max")
    _refused("tr-range", "", '\n[trees]\nttl = "0s"\n', "", "", "trees.ttl: 0ms is not between 1000ms and 604800000ms")
    _refused("tr-depth", "", "\n[trees]\nmax_depth = 0\n", "", "", "trees.max_depth: 0 is not between 1 and 4096")
    _refused("tr-prefetch", "", '\n[trees]\nprefetch_default = "all"\n', "", "", String("trees.prefetch_default: ", HIDDEN, "one of `none`, `background`, `wait`"))
    _refused("tr-prepare", "", '\n[trees]\nprepare_prefetch = "wait"\n', "", "", String("trees.prepare_prefetch: ", HIDDEN, '"background" or "none"'))
    _refused("tr-kind", "", "", "", "", String("trees: ", HIDDEN, "a table"), front=String("trees = 1\n", S3_FRONT))
    _refused("ca-kind", "", "", "", "", String("content_addressed: ", HIDDEN, "a table"), front=String("content_addressed = 1\n", S3_FRONT))
    var dir = _node_dir("tr-ok")
    var file = _node(dir, "", '\n[trees]\nenabled = false\nprefetch_default = "none"\nprepare_prefetch = "none"\n')
    var settings = load_config(file, _host(dir), RunFlags.none()).settings.copy()
    assert_equal(settings.flag("trees.enabled"), False)
    assert_equal(settings.text("trees.prefetch_default"), "none")
    assert_equal(settings.number("trees.create_timeout"), UInt64(120000))


def test_the_shape_of_the_file() raises:
    """No [server], no [cold_store], a cold tier with no cache, a read path
    of its own. Catches a file of another shape of node loaded as a cache
    node."""
    var dir = _node_dir("sh-server")
    var file = _node(dir, "", "")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    var cut = text.find("[local_cache]").or_else(-1)
    var at = text.find("[server]").or_else(-1)
    _write(file, String(text[byte=0:at], text[byte=cut:]))
    var run = _check(file, _host(dir))
    assert_equal(run.stderr, String("tierstore: config file ", file, ": server: missing field `server`\n"))
    var cold = _node_dir("sh-cold")
    file = _node(cold, "", "")
    with open(file, "r") as f:
        text = f.read()
    _write(file, String(text[byte=0:text.find("[cold_store]").or_else(-1)], text[byte=text.find("[[policy]]").or_else(-1):]))
    run = _check(file, _host(cold))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": hot_store, cold_store, local_cache: the file needs [cold_store]: with [hot_store] (the storage-node shape), with [local_cache] (the cache-node shape), with both, or alone (a node over the cold tier)\n"),
    )
    var alone = _node_dir("sh-alone")
    file = _node(alone, "", "")
    with open(file, "r") as f:
        text = f.read()
    _write(file, String(text[byte=0:text.find("[local_cache]").or_else(-1)], text[byte=text.find("[cold_store]").or_else(-1):]))
    run = _check(file, _host(alone))
    assert_equal(
        run.stderr,
        String("tierstore: config file ", file, ": cold_store: is not served by this release (a node over the cold tier, with no [local_cache]); a node whose file has it stays on a release that serves it\n"),
    )
    _refused("sh-cache", "", '\n[cache]\nroot = "/r"\n', "", "",
        "cache: is not served by this release (a read path of its own beside [local_cache]); a node whose file has it stays on a release that serves it")
    _refused("sh-lc-kind", "", "", "[local_cache]\n", "[later]\n", String("local_cache: ", HIDDEN, "a table"), front=String("local_cache = 1\n", S3_FRONT))


def main() raises:
    test_the_cold_tier_is_an_s3_tier()
    test_the_endpoints_of_the_cold_tier()
    test_the_credentials_of_the_cold_tier()
    test_the_policies()
    test_the_local_cache()
    test_the_settings_of_the_local_cache()
    test_the_put_ingest()
    test_content_addressed()
    test_the_trees()
    test_the_shape_of_the_file()
