# =============================================================================
# server.mojo: `[server]` of a cache node, and the facts file.
#
# Every key of the Rust release's `[server]` is read here with its default and
# range (`tunable.mojo` rows for the plain numbers), and the keys with rules
# of their own:
#
# - the node's id: `proxy_id`, or `proxy_id_from_facts = { path, prefix }`,
#   whose id is the prefix and the `host_id` of hostkeeper's facts file;
# - `bucket` and `access_key_file`, which a file must give;
# - `domains`, each a domain name, kept in lower case;
# - `drain_lb_wait` and `drain_deadline`, which a file or the flags of the
#   release before (`--drain-lb-wait`, `--drain-deadline`) give, never both;
# - `handoff_socket` (default `<state dir>/handoff.sock`) and `handoff_wait`;
# - `backend_check_wait`, which a cache node does not take;
# - `io_lane_threads`, this release's count of the threads of the I/O lane
#   (docs/design/mojo-tierstore.md, section 3.2): 16 unless the file gives
#   one, from 1 to 4096;
# - `memory_limit`, this release's limit of the memory pools (memory.mojo).
#
# The key files and the bucket's name are checked by `--check-config` after
# the file loads (keys.mojo), as the Rust release checks them.
# =============================================================================

from std.collections import Optional
from std.os.path import exists
from std.pathlib import Path

from json import JsonValue, parse_json_value

from .errors import check_ms_within, check_within, needed, refusal
from .reader import Section
from .settings import Settings
from .tunable import Tunable, apply, count, dur, int32, size
from .units import (
    GIB,
    KIB,
    MIB,
    MS_PER_H,
    MS_PER_M,
    MS_PER_S,
    U32_MAX,
    U64_MAX,
    check_lock_path,
    check_socket_length,
    quoted,
)

comptime DEFAULT_REGION = "us-east-1"
comptime DRAIN_LB_WAIT_MS: UInt64 = 10 * MS_PER_S
comptime DRAIN_DEADLINE_MS: UInt64 = 15 * MS_PER_M
comptime HANDOFF_WAIT_MS: UInt64 = 10 * MS_PER_S
comptime DOOR_LOOK_MS: UInt64 = 10


@fieldwise_init
struct RunFlags(Copyable, Movable):
    """The flags of a run that stand beside the file's keys: the drain flags
    of the release before, which units of that release still pass."""

    var drain_lb_wait_ms: Optional[UInt64]
    var drain_deadline_ms: Optional[UInt64]

    @staticmethod
    def none() -> RunFlags:
        return RunFlags(None, None)


def facts_path(doc_server: Section) raises -> Optional[String]:
    """The facts file to read the host id from: given when the file names the
    id by `proxy_id_from_facts` with an absolute path, and not by
    `proxy_id`."""
    if doc_server.has("proxy_id"):
        return None
    var facts = doc_server.table_of("proxy_id_from_facts")
    if not facts:
        return None
    var path = facts.value().string("path")
    if not path or not path.value().startswith("/"):
        return None
    return path.value()


def read_host_id(path: String) raises -> String:
    """The `host_id` of hostkeeper's facts file at `path`; no value of the
    file is ever shown."""
    var key = String("server.proxy_id_from_facts")
    var place = String("the facts file ", path, ": ")
    if not exists(path):
        raise refusal(key, String(place, "cannot be read: entity not found"))
    var text: String
    try:
        text = Path(path).read_text()
    except e:
        raise refusal(key, String(place, "cannot be read: ", e))
    var doc = _json_or_none(text)
    if not doc:
        raise refusal(key, String(place, "is not JSON"))
    ref facts = doc.value()
    if not facts.is_object():
        raise refusal(key, String(place, "is not a JSON object"))
    if not facts.has("schema") or not _is_one(facts.get("schema")):
        raise refusal(key, String(place, "schema is not the integer 1"))
    if not facts.has("host_id") or not facts.get("host_id").is_string():
        raise refusal(key, String(place, "host_id is not a string"))
    var id = facts.get("host_id").as_string()
    if id.byte_length() == 0:
        raise refusal(key, String(place, "host_id is empty"))
    return id


def _json_or_none(text: String) -> Optional[JsonValue]:
    try:
        return parse_json_value(text)
    except:
        return None


def _is_one(value: JsonValue) raises -> Bool:
    if not value.is_number() or not value.is_integral_number():
        return False
    try:
        return value.as_uint64() == 1
    except:
        return False


def _proxy_id(server: Section, host_id: Optional[String]) raises -> String:
    var given = server.string("proxy_id")
    var facts = server.table_of("proxy_id_from_facts")
    var key = String("server.proxy_id_from_facts")
    if given and facts:
        raise refusal(key, "give proxy_id or proxy_id_from_facts, not both")
    if given:
        return given.value()
    if not facts:
        raise refusal(
            "server.proxy_id", "it is needed; give proxy_id or proxy_id_from_facts"
        )
    ref table = facts.value()
    for name in table.names():
        if name != "path" and name != "prefix":
            raise refusal(
                key, String("unknown field `", name, "`, expected `path` or `prefix`")
            )
    var path = table.string("path")
    if not path:
        raise needed(table.key("path"))
    var prefix = table.string("prefix")
    if not prefix:
        raise needed(table.key("prefix"))
    if not path.value().startswith("/"):
        raise refusal(key, "path is not an absolute path")
    var id = prefix.value() + host_id.value() if host_id else prefix.value()
    if "/" in id:
        raise refusal(
            key, String("the proxy id ", quoted(id), ' has a "/", which an id may not')
        )
    return id


def valid_domain(text: String) -> Bool:
    """Labels of letters, digits and hyphens, separated by dots; a label is
    not empty and neither starts nor ends with a hyphen."""
    for label in text.lower().split("."):
        var name = String(label)
        if name.byte_length() == 0 or name.startswith("-") or name.endswith("-"):
            return False
        for b in name.as_bytes():
            var ok = (b >= 97 and b <= 122) or (b >= 48 and b <= 57) or b == 45
            if not ok:
                return False
    return True


def _tuning() -> List[Tunable]:
    """The plain numbers of `[server]`, in the order the Rust release reads
    them (its S3 client, then its listeners and bounds)."""
    var rows = List[Tunable]()
    rows.append(dur("s3_connect_timeout", 5 * MS_PER_S, 1, 600 * MS_PER_S))
    rows.append(dur("s3_pool_idle_timeout", 15 * MS_PER_S, 1, MS_PER_H))
    rows.append(count("s3_read_retries", 32, 2, 0, 8))
    rows.append(dur("s3_read_retry_wait", 50, 1, 10 * MS_PER_S))
    rows.append(count("s3_endpoint_attempts", 32, 3, 1, 8))
    rows.append(size("s3_single_put_max", 5 * GIB, MIB, 5 * GIB))
    rows.append(size("s3_part_bytes", 16 * MIB, 5 * MIB, GIB))
    rows.append(dur("header_timeout", 60 * MS_PER_S, 1, MS_PER_H))
    rows.append(int32("listen_backlog", 1024, 1, 65535))
    rows.append(dur("accept_pause", 100, 1, 60 * MS_PER_S))
    rows.append(dur("door_grace", 3 * MS_PER_S, 1, 60 * MS_PER_S))
    rows.append(dur("oci_handshake_timeout", 10 * MS_PER_S, 1, MS_PER_H))
    rows.append(size("dir_copy_chunk", MIB, 1, GIB))
    rows.append(size("dir_read_chunk", 64 * KIB, 1, GIB))
    rows.append(count("s3_chunks_waiting", 32, 1, 1, 1024))
    rows.append(count("max_blocking_threads", 32, 64, 16, 4096))
    # This release's own, beside the blocking threads of the Rust release.
    rows.append(count("io_lane_threads", 32, 16, 1, 4096))
    rows.append(count("put_pieces_queued", 32, 4, 1, 4096))
    rows.append(count("max_connections", 32, 8192, 1, 1_000_000))
    rows.append(count("max_concurrent_reads", 32, 512, 1, 1_000_000))
    rows.append(count("max_request_bytes", 64, 256 * MIB, 1, U64_MAX))
    rows.append(count("max_concurrent_puts", 32, 32, 1, U32_MAX))
    rows.append(count("delete_concurrency", 32, 16, 1, U32_MAX))
    rows.append(dur("put_permit_wait", 15 * MS_PER_S, 0, U64_MAX))
    rows.append(count("put_min_bytes_per_sec", 64, 1024, 0, U64_MAX))
    rows.append(dur("put_rate_grace", 30 * MS_PER_S, 0, U64_MAX))
    rows.append(dur("body_idle_timeout", 30 * MS_PER_S, 0, U64_MAX))
    rows.append(count("aws_chunked_max_line_bytes", 64, 1024, 0, U64_MAX))
    rows.append(count("min_secret_bytes", 32, 16, 0, U32_MAX))
    rows.append(dur("s3_request_timeout", 60 * MS_PER_S, 0, U64_MAX))
    rows.append(dur("presign_max_expires", 15 * MS_PER_M, 0, U64_MAX))
    rows.append(count("s3_min_bytes_per_sec", 64, MIB, 0, U64_MAX))
    return rows^


def _drain(
    server: Section,
    name: String,
    flag: String,
    from_flag: Optional[UInt64],
    default: UInt64,
    mut settings: Settings,
) raises:
    var given = server.duration_ms(name)
    if given and from_flag:
        raise refusal(
            server.key(name),
            String("is set in the file and by ", flag, " too; give it once, in the file"),
        )
    var value = default
    if given:
        value = given.value()
    elif from_flag:
        value = from_flag.value()
    settings.put_number(server.key(name), value)


def _handoff(server: Section, state_dir: String, mut settings: Settings) raises:
    var socket = server.string("handoff_socket")
    if not socket and state_dir.byte_length() > 0:
        socket = String(state_dir, "/handoff.sock")
    var wait = server.duration_ms("handoff_wait")
    if not socket:
        if wait:
            raise refusal(
                "server.handoff_wait",
                "it is the wait for the running instance of server.handoff_socket, which is not given",
            )
        return
    var key = String("server.handoff_socket")
    check_lock_path(key, socket.value())
    check_socket_length(key, socket.value())
    var ms = wait.value() if wait else HANDOFF_WAIT_MS
    check_ms_within("server.handoff_wait", ms, 1, MS_PER_H)
    settings.put(key, socket.value())
    settings.put_number("server.handoff_wait", ms)


def read_server(
    server: Section,
    host_id: Optional[String],
    state_dir: String,
    flags: RunFlags,
    mut settings: Settings,
) raises:
    """Reads `[server]` of a cache node into `settings`."""
    settings.put("server.proxy_id", _proxy_id(server, host_id))
    var slot = server.unsigned("slot", 16)
    if slot:
        check_within("server.slot", slot.value(), 1, 65535)
        settings.put_number("server.slot", slot.value())
    var bucket = server.string("bucket")
    if not bucket:
        raise needed("server.bucket")
    settings.put("server.bucket", bucket.value())
    var region = server.string("region")
    settings.put("server.region", region.value() if region else String(DEFAULT_REGION))
    var access = server.string("access_key_file")
    if not access:
        raise needed("server.access_key_file")
    settings.put("server.access_key_file", access.value())
    for name in String(
        "read_only_key_files presign_key_files gc_key_files scoped_key_files grant_key_files"
    ).split(" "):
        var files = server.strings(String(name))
        settings.put_list(
            server.key(String(name)), files.value().copy() if files else List[String]()
        )
    var grant_wait = server.duration_ms("grant_max_lifetime")
    if grant_wait:
        settings.put_number("server.grant_max_lifetime", grant_wait.value())
    apply(server, _tuning(), "server", settings)
    var grace = settings.number("server.door_grace")
    var look = server.duration_ms("door_look")
    var look_ms = look.value() if look else min(DOOR_LOOK_MS, grace)
    check_ms_within("server.door_look", look_ms, 1, 10 * MS_PER_S)
    if look_ms > grace:
        raise refusal(
            "server.door_look",
            "it must not be longer than server.door_grace: the door would close at the grace before it looked twice",
        )
    settings.put_number("server.door_look", look_ms)
    var domains = server.strings("domains")
    var lowered = List[String]()
    if domains:
        for i in range(len(domains.value())):
            if not valid_domain(domains.value()[i]):
                raise refusal(
                    "server.domains",
                    String(
                        "entry ",
                        i + 1,
                        " is not a domain name such as s3.example.com (labels of letters, digits and hyphens, separated by dots; no scheme, port or path)",
                    ),
                )
            lowered.append(domains.value()[i].lower())
    settings.put_list("server.domains", lowered)
    _drain(server, "drain_lb_wait", "--drain-lb-wait", flags.drain_lb_wait_ms, DRAIN_LB_WAIT_MS, settings)
    _drain(server, "drain_deadline", "--drain-deadline", flags.drain_deadline_ms, DRAIN_DEADLINE_MS, settings)
    if server.duration_ms("backend_check_wait"):
        raise refusal("server.backend_check_wait", "not used by a cache node")
    _handoff(server, state_dir, settings)
    var limit = server.size("memory_limit")
    if limit:
        check_within("server.memory_limit", limit.value(), 1, U64_MAX)
        settings.put_number("server.memory_limit", limit.value())
