# =============================================================================
# cache.mojo: the tables of a cache node besides `[server]` and the
# interfaces: `[cold_store]`, `[local_cache]`, `[[policy]]`,
# `[content_addressed]` and `[trees]`.
#
# The checks run in the Rust release's order (its `CachePart::new` and
# `CacheSettings::new`), so a file with two faults is refused for the same
# one by either release. The parts this release does not serve (a dir or
# memory tier, the outbox) were refused by name before (scan.mojo).
# =============================================================================

from std.collections import Optional

from toml import TomlKind, TomlValue

from .errors import check_ms_within, check_within, needed, refusal
from .fs import check_prefix_list
from .known import contains, hot_only_keys
from .reader import HIDDEN, Section, doc_table
from .settings import Settings
from .tunable import Tunable, apply, count, dur, size
from .units import (
    GIB,
    KIB,
    MIB,
    MS_PER_DAY,
    MS_PER_H,
    MS_PER_S,
    TIB,
    U32_MAX,
    U64_MAX,
    holds,
    normalised,
    quoted,
    shown_ms,
)

comptime RESERVED = "_journal/ _tiering/ _entries/"
comptime READ_BUFFERS: UInt64 = 128
comptime SCRUB_RATE: UInt64 = 16 * MIB
comptime SCRUB_MIN_ROUND_MS: UInt64 = 3600 * MS_PER_S
comptime SCRUB_TICK_MS: UInt64 = MS_PER_S
comptime KEEP_DEADLINE_MS: UInt64 = 60 * MS_PER_S
comptime WHOLE_FILL_LIMIT: UInt64 = 64 * MIB
comptime SOURCES = "file auto environment profile web-identity container instance-metadata"


# The prefixes of a put ingest whose file names none: `cas/b/<build>/<nonce>`,
# the one layout the ingest took before local_cache.put_ingest_prefixes.
comptime DEFAULT_INGEST_PREFIX = "cas/b/"


def _reserved_of(prefix: String) -> Optional[String]:
    for reserved in String(RESERVED).split(" "):
        if prefix.startswith(String(reserved)):
            return String(reserved)
    return None


# --- [cold_store] -----------------------------------------------------------


def _endpoints(cold: Section, mut settings: Settings) raises:
    var one = cold.string("endpoint")
    var many = cold.strings("endpoints")
    if one and many:
        raise refusal("cold_store.endpoints", "give endpoint or endpoints, not both")
    if not one and not many:
        raise needed("cold_store.endpoint")
    var listed = List[String]()
    if one:
        listed.append(one.value())
    else:
        listed = many.value().copy()
        if len(listed) == 0:
            raise refusal("cold_store.endpoints", "is empty; give at least one endpoint")
        for i in range(len(listed)):
            for j in range(i):
                if listed[j] == listed[i]:
                    raise refusal("cold_store.endpoints", String(quoted(listed[i]), " is given twice"))
    settings.put_list("cold_store.endpoints", listed)


def _credentials(cold: Section, mut settings: Settings) raises:
    var given = cold.string("credential_source")
    var source = given.value() if given else String("file")
    var known = False
    for name in String(SOURCES).split(" "):
        if source == String(name):
            known = True
    if not known:
        raise cold.wrong(
            "credential_source",
            "one of `file`, `auto`, `environment`, `profile`, `web-identity`, `container`, `instance-metadata`",
        )
    var profile = cold.string("credential_profile")
    if profile and source != "profile" and source != "auto":
        raise refusal(
            "cold_store.credential_profile", 'only for the credential sources "profile" and "auto"'
        )
    var file = cold.string("credentials_file")
    if source == "file" and not file:
        raise needed("cold_store.credentials_file")
    if source != "file" and file:
        raise refusal(
            "cold_store.credentials_file",
            String("not with credential_source = ", quoted(source), ": the credentials come from the one or the other"),
        )
    settings.put("cold_store.credential_source", source)
    if file:
        settings.put("cold_store.credentials_file", file.value())
    if profile:
        settings.put("cold_store.credential_profile", profile.value())


def read_cold_store(cold: Section, mut settings: Settings) raises:
    """`[cold_store]` of a cache node: an s3 tier (dir and memory tiers were
    refused by name before)."""
    for name in hot_only_keys():
        if cold.has(name):
            raise refusal(String("cold_store.", name), "only [hot_store] has it")
    if cold.has("skip_checks"):
        _ = cold.boolean("skip_checks")
        raise refusal("cold_store.skip_checks", "not for a cache node")
    var kind = cold.string("kind")
    if not kind:
        raise needed("cold_store.kind")
    if kind.value() != "s3":
        raise cold.wrong("kind", "one of `memory`, `dir`, `s3`")
    if cold.has("path"):
        raise refusal("cold_store.path", 'not for kind "s3"')
    var bucket = cold.string("bucket")
    if not bucket:
        raise needed("cold_store.bucket")
    _endpoints(cold, settings)
    _credentials(cold, settings)
    var region = cold.string("region")
    if region:
        settings.put("cold_store.region", region.value())
    var conditional = cold.boolean("conditional_delete")
    settings.put_flag("cold_store.conditional_delete", conditional.value() if conditional else True)
    settings.put("cold_store.kind", "s3")
    settings.put("cold_store.bucket", bucket.value())


# --- [[policy]] -------------------------------------------------------------


def read_policies(doc: TomlValue, mut settings: Settings) raises -> List[String]:
    """`[[policy]]` of a node with a cache: each prefix ends in `/`, is not
    the store's own, and neither repeats nor overlaps an earlier one; one
    policy at least keeps what it covers. Returns each policy's `ack`, empty
    when left out, for the check of `local_cache.upstream_level`."""
    var prefixes = List[String]()
    var acks = List[String]()
    var keeping = False
    if doc.has("policy"):
        ref list = doc.get("policy")
        if list.kind() != TomlKind.ARRAY:
            raise refusal("policy", String(HIDDEN, "a sequence"))
        for i in range(len(list)):
            var at = String("policy[", i, "]")
            ref entry = list.at(i)
            if entry.kind() != TomlKind.TABLE:
                raise refusal(at, String(HIDDEN, "struct Policy"))
            var policy = Section(at, entry)
            var prefix = policy.string("prefix")
            if not prefix:
                raise needed(policy.key("prefix"))
            var p = prefix.value()
            if p.byte_length() > 0 and not p.endswith("/"):
                raise refusal(policy.key("prefix"), String(quoted(p), " does not end in /"))
            var reserved = _reserved_of(p)
            if reserved:
                raise refusal(
                    policy.key("prefix"),
                    String(quoted(p), " is under ", quoted(reserved.value()), ", which tierstore keeps for itself"),
                )
            var cache = policy.boolean("cache")
            var keeps = cache.value() if cache else False
            var revalidate = policy.duration_ms("revalidate_after")
            if revalidate and not keeps:
                raise refusal(
                    policy.key("revalidate_after"),
                    "a policy without cache = true keeps nothing to check: give it cache = true or leave out revalidate_after",
                )
            _check_levels(policy)
            for j in range(len(prefixes)):
                var q = prefixes[j]
                if q == p:
                    raise refusal(policy.key("prefix"), String(quoted(p), " is also the prefix of policy[", j, "]"))
                if p.byte_length() > 0 and q.byte_length() > 0 and (p.startswith(q) or q.startswith(p)):
                    raise refusal(policy.key("prefix"), String(quoted(p), " overlaps ", quoted(q), " of policy[", j, "]"))
            prefixes.append(p)
            var ack = policy.string("ack")
            acks.append(ack.value() if ack else String())
            keeping = keeping or keeps
            settings.put_flag(String(at, ".cache"), keeps)
            settings.put(String(at, ".prefix"), p)
            if revalidate:
                settings.put_number(String(at, ".revalidate_after"), revalidate.value())
    if not keeping:
        raise refusal("policy", "no policy has cache = true, so nothing would be kept")
    return acks^


def _check_levels(policy: Section) raises:
    """`ack`, `writers` and `order` of a policy of a cache node."""
    var ack = policy.string("ack")
    if ack:
        var level = ack.value()
        if level != "page" and level != "disk" and level != "hot" and level != "cold":
            raise policy.wrong("ack", "one of `page`, `disk`, `hot`, `cold`")
    var writers = policy.string("writers")
    if writers and writers.value() != "node":
        raise refusal(policy.key("writers"), 'the one value is "node": the prefix is this node\'s alone')
    if ack and (ack.value() == "page" or ack.value() == "disk") and not writers:
        raise refusal(
            policy.key("ack"),
            String(
                quoted(ack.value()),
                " is answered before the upstream has the write, which only a prefix one node owns may be: it needs writers = \"node\"",
            ),
        )
    if writers:
        raise refusal(
            policy.key("writers"),
            "no prefix is open to write-behind in this release: every write is sent to the upstream before it is answered; leave it out",
        )
    var order = policy.string("order")
    if order and (order.value()).byte_length() == 0:
        raise refusal(policy.key("order"), "it names an order group: give a name")


# --- [local_cache] ----------------------------------------------------------


def _tuning() -> List[Tunable]:
    """The plain numbers of `[local_cache]`, in the Rust release's order."""
    var rows = List[Tunable]()
    rows.append(count("max_concurrent_fills", 8, 4, 1, 64))
    rows.append(count("max_concurrent_keeps", 8, 8, 1, 64))
    rows.append(count("read_buffers", 32, READ_BUFFERS, 2, 65536))
    return rows^


def _late_tuning() -> List[Tunable]:
    """`config_cache_tuning::apply`, in its order."""
    var rows = List[Tunable]()
    rows.append(dur("pass_interval", 10 * MS_PER_S, 1, MS_PER_H))
    rows.append(dur("lock_interval", MS_PER_S, 1, MS_PER_H))
    rows.append(dur("scrub_tick", SCRUB_TICK_MS, 1, MS_PER_H))
    rows.append(count("listing_calls", 32, 100, 1, 1_000_000))
    rows.append(count("forget_limit", 32, 65536, 1, 100_000_000))
    rows.append(size("fill_chunk", 8 * MIB, 4 * KIB, GIB))
    rows.append(size("keep_queue_bytes", 4 * MIB, 1, GIB))
    rows.append(count("fill_socket_concurrency", 32, 16, 1, 1024))
    rows.append(dur("fill_socket_wait", 60 * MS_PER_S, 1, MS_PER_H))
    return rows^


def _percent(cache: Section, name: String, default: UInt64, low: UInt64, high: UInt64) raises -> UInt64:
    var given = cache.unsigned(name, 8)
    var value = given.value() if given else default
    check_within(cache.key(name), value, low, high)
    return value


def _put_ingest(cache: Section, path: String, write_through: Bool, mut settings: Settings) raises:
    var root = cache.string("put_ingest")
    var listed = cache.strings("put_ingest_prefixes")
    var key = String("local_cache.put_ingest")
    var prefixes_key = String("local_cache.put_ingest_prefixes")
    if not root:
        if listed:
            raise refusal(prefixes_key, String("names the prefixes of a put ingest, and ", key, " names no root"))
        return
    if not root.value().startswith("/"):
        raise refusal(key, String(quoted(root.value()), " is not an absolute path"))
    if not write_through:
        raise refusal(
            key,
            "each object the ingest stores is a put to the upstream: it needs local_cache.write_through = true, and a key of the upstream that may write",
        )
    var cache_dir = normalised(path)
    if not cache_dir:
        raise refusal("local_cache.path", "must be an absolute path to be compared with local_cache.put_ingest")
    var at = normalised(root.value()).value()
    if holds(cache_dir.value(), at) or holds(at, cache_dir.value()):
        raise refusal(
            key,
            String(quoted(root.value()), " is the cache directory, inside it or around it: the jobs' files are not the cache's"),
        )
    var prefixes = List[String]()
    if listed:
        prefixes = listed.value().copy()
    else:
        prefixes.append(DEFAULT_INGEST_PREFIX)
    check_prefix_list(prefixes_key, prefixes)
    settings.put(key, root.value())
    settings.put_list(prefixes_key, prefixes)


def read_local_cache(cache: Section, acks: List[String], mut settings: Settings) raises:
    """`[local_cache]` of a cache node, in the order of the Rust release's
    `CachePart::new`; `acks` are the policies' `ack` levels."""
    var path = cache.string("path")
    if not path:
        raise needed("local_cache.path")
    var layout = cache.string("layout")
    if layout and layout.value() != "digest-v1":
        raise refusal("local_cache.layout", 'the only layout is "digest-v1"')
    var on = cache.boolean("cache")
    if on and not on.value():
        raise refusal(
            "local_cache.cache", "false turns the cache off; leave out [local_cache] to run without one"
        )
    var budget = cache.size("budget")
    if not budget:
        raise needed("local_cache.budget")
    check_within("local_cache.budget", budget.value(), 1, U64_MAX)
    var high = _percent(cache, "high_water", 90, 1, 100)
    var low = _percent(cache, "low_water", 75, 1, 100)
    var critical = _percent(cache, "critical", 95, 1, 100)
    var floor = _percent(cache, "free_floor", 10, 0, 99)
    if low >= high:
        raise refusal("local_cache.low_water", "must be below high_water")
    if high > critical:
        raise refusal("local_cache.high_water", "must not be above critical")
    apply(cache, _tuning(), "local_cache", settings)
    var keep_wait = cache.duration_ms("keep_wait")
    var wait_ms = keep_wait.value() if keep_wait else UInt64(0)
    var deadline = cache.duration_ms("keep_deadline")
    var deadline_ms = deadline.value() if deadline else KEEP_DEADLINE_MS
    if deadline_ms == 0:
        raise refusal("local_cache.keep_deadline", "must be above 0")
    if deadline_ms < wait_ms:
        raise refusal("local_cache.keep_deadline", "must not be below keep_wait (the default is 60s: set both)")
    var through = cache.boolean("write_through")
    var write_through = through.value() if through else False
    var level = cache.string("upstream_level")
    if level:
        var name = level.value()
        if name == "page" or name == "disk":
            raise refusal("local_cache.upstream_level", 'the upstream is a store: "hot" or "cold"')
        if name != "hot" and name != "cold":
            raise cache.wrong("upstream_level", "one of `page`, `disk`, `hot`, `cold`")
    var upstream = level.value() if level else String("hot")
    for i in range(len(acks)):
        if acks[i] == "cold" and upstream != "cold":
            raise refusal(
                String("policy[", i, "].ack"),
                String(
                    '"cold" is more than this node confirms: its writes are answered when its upstream has them, which counts as ',
                    quoted(upstream),
                ),
            )
    var revalidate = cache.duration_ms("revalidate_after")
    var head = cache.boolean("head_before_put")
    apply(cache, _late_tuning(), "local_cache", settings)
    var tick = settings.number("local_cache.scrub_tick")
    var round = cache.duration_ms("scrub_min_round")
    var round_ms = round.value() if round else SCRUB_MIN_ROUND_MS
    if round_ms != 0 and round_ms < tick:
        raise refusal(
            "local_cache.scrub_min_round",
            String("must be at least ", shown_ms(tick), " (scrub_tick: the scrub ticks that often), or 0s for no minimum"),
        )
    var whole = cache.size("whole_fill_limit")
    var whole_limit = whole.value() if whole else min(WHOLE_FILL_LIMIT, budget.value())
    check_within("local_cache.whole_fill_limit", whole_limit, 1, budget.value())
    var pin = cache.size("pin_limit")
    var pin_limit = pin.value() if pin else budget.value() // 2
    check_within("local_cache.pin_limit", pin_limit, 0, budget.value())
    var rate = cache.rate("scrub_rate")
    _put_ingest(cache, path.value(), write_through, settings)
    settings.put("local_cache.path", path.value())
    settings.put_number("local_cache.budget", budget.value())
    settings.put_number("local_cache.high_water", high)
    settings.put_number("local_cache.low_water", low)
    settings.put_number("local_cache.critical", critical)
    settings.put_number("local_cache.free_floor", floor)
    settings.put_number("local_cache.keep_wait", wait_ms)
    settings.put_number("local_cache.keep_deadline", deadline_ms)
    settings.put_flag("local_cache.write_through", write_through)
    settings.put("local_cache.upstream_level", upstream)
    settings.put_number("local_cache.scrub_min_round", round_ms)
    settings.put_number("local_cache.whole_fill_limit", whole_limit)
    settings.put_number("local_cache.pin_limit", pin_limit)
    settings.put_number("local_cache.scrub_rate", rate.value() if rate else SCRUB_RATE)
    if revalidate:
        settings.put_number("local_cache.revalidate_after", revalidate.value())
    if head:
        settings.put_flag("local_cache.head_before_put", head.value())


def check_outside_cache(settings: Settings, key: String) raises:
    """A socket of the node (`key`) is not inside the cache directory."""
    if not settings.has(key):
        return
    var cache_dir = normalised(settings.text("local_cache.path"))
    if not cache_dir:
        raise refusal("local_cache.path", String("must be an absolute path to be compared with ", key))
    var socket = normalised(settings.text(key))
    if socket and holds(cache_dir.value(), socket.value()):
        raise refusal("local_cache.path", String("must not hold ", key, ": it is not a place for the cache's files"))


# --- [content_addressed] and [trees] ----------------------------------


def read_content_addressed(doc: TomlValue, mut settings: Settings) raises:
    var prefix = String("cas/")
    var found = doc_table(doc, "content_addressed")
    if found:
        var table = found.value().copy()
        var hash = table.string("hash")
        if hash and hash.value() != "sha256":
            raise refusal("content_addressed.hash", String(HIDDEN, '"sha256"'))
        var given = table.string("prefix")
        if given:
            prefix = given.value()
    var key = String("content_addressed.prefix")
    if prefix.byte_length() == 0:
        raise refusal(key, 'the prefix is empty; give a folder such as "cas/"')
    if not prefix.endswith("/"):
        raise refusal(key, String("the prefix ", quoted(prefix), ' does not end in "/"'))
    if prefix.startswith("/") or "//" in prefix:
        raise refusal(key, String("the prefix ", quoted(prefix), ' has an empty name: it starts with "/" or has "//"'))
    var reserved = _reserved_of(prefix)
    if reserved:
        raise refusal(
            key,
            String("the prefix ", quoted(prefix), " is under ", quoted(reserved.value()), ", which tierstore keeps for itself"),
        )
    settings.put(key, prefix)
    settings.put("content_addressed.hash", "sha256")


def _trees_rows() -> List[Tunable]:
    """The numbers of `[trees]` after `ttl` and `ttl_max`, in the Rust
    release's order."""
    var rows = List[Tunable]()
    rows.append(count("max_depth", 32, 4096, 1, 4096))
    rows.append(count("max_entries", 64, 16_777_215, 1, 16_777_215))
    rows.append(count("max_dir_entries", 32, 1_000_000, 1, 1_000_000))
    rows.append(size("max_request_bytes", 256 * MIB, KIB, GIB))
    rows.append(size("max_bytes", 32 * GIB, MIB, TIB))
    rows.append(count("max_placements", 32, 1024, 1, 1_000_000))
    rows.append(count("fill_concurrency", 32, 8, 1, 1024))
    rows.append(count("prepare_concurrency", 32, 8, 1, 1024))
    rows.append(count("max_sources", 32, 16384, 1, 1_000_000))
    rows.append(dur("create_timeout", 120 * MS_PER_S, MS_PER_S, MS_PER_H))
    rows.append(count("max_failures", 32, 20, 1, 1000))
    return rows^


def read_trees(doc: TomlValue, mut settings: Settings) raises:
    """`[trees]`, the tree store of a cache node."""
    var found = doc_table(doc, "trees")
    var table = found.value().copy() if found else Section.empty("trees")
    var enabled = table.boolean("enabled")
    settings.put_flag("trees.enabled", enabled.value() if enabled else True)
    var ttls = List[Tunable]()
    ttls.append(dur("ttl", 4 * MS_PER_H, MS_PER_S, 7 * MS_PER_DAY))
    ttls.append(dur("ttl_max", 24 * MS_PER_H, MS_PER_S, 7 * MS_PER_DAY))
    apply(table, ttls, "trees", settings)
    if settings.number("trees.ttl") > settings.number("trees.ttl_max"):
        raise refusal("trees.ttl", "must not be above ttl_max")
    apply(table, _trees_rows(), "trees", settings)
    var prefetch = table.string("prefetch_default")
    if prefetch and prefetch.value() != "none" and prefetch.value() != "background" and prefetch.value() != "wait":
        raise table.wrong("prefetch_default", "one of `none`, `background`, `wait`")
    settings.put("trees.prefetch_default", prefetch.value() if prefetch else String("wait"))
    var prepare = table.string("prepare_prefetch")
    if prepare and prepare.value() != "background" and prepare.value() != "none":
        raise refusal("trees.prepare_prefetch", String(HIDDEN, '"background" or "none"'))
    settings.put("trees.prepare_prefetch", prepare.value() if prepare else String("background"))
