# =============================================================================
# fs.mojo: the params of the fs interface of a cache node, and the checks of
# them against the rest of the file.
#
# In the Rust release's order (`fs_settings`, `FsSettings::of_interface`):
# an owner given as `{ subids_of, id }` is resolved first (from the host's
# subordinate id files), then `local_cache.path` must be absolute, then each
# param is read with its default and range, the names of `client_group` and
# `owner` are found in the host's account files, `nfs` and `put` are read,
# and the runtime directory, the control socket and the put stage directory
# are checked against the cache directory and the node's other sockets.
#
# The host (its accounts, its subordinate id files, whether it is Linux) is
# `HostFacts`, which a test makes for itself.
# =============================================================================

from std.collections import Optional
from std.os import stat
from std.os.path import exists

from toml import TomlKind

from .errors import check_ms_within, check_within, needed, refusal
from .host import HostFacts
from .known import contains, nfs_keys, one_of, put_keys
from .reader import Section
from .settings import Settings
from .tunable import Tunable, apply, count, dur, size
from .units import (
    GIB,
    MIB,
    MS_PER_H,
    MS_PER_M,
    MS_PER_S,
    U32_MAX,
    U64_MAX,
    holds,
    normalised,
    quoted,
)
from .interfaces import DEFAULT_MOUNTPOINT, socket_address

comptime DEFAULT_RUNTIME_DIR = "/run/tierstore-fs"
comptime MOST_SOCKET_PATH = 103
comptime SUBIDS_AT_LEAST: UInt64 = 65536
comptime LARGEST_ID: UInt64 = 4_294_967_294
comptime RESERVED = "_journal/ _tiering/ _entries/"
comptime NFS_LISTEN = "127.0.0.1:12049"
comptime MOST_UNMOUNT_WAIT_MS: UInt64 = 25 * MS_PER_S
comptime THREADS: UInt64 = 16
comptime FS_READ_BUFFERS: UInt64 = 2 * THREADS
comptime TREE_LIST_RAM_BYTES: UInt64 = 512 * MIB
comptime FETCH_TIMEOUT_MS: UInt64 = 60 * MS_PER_S
comptime DRAIN_WAIT_MS: UInt64 = 10 * MS_PER_S


# --- accounts ---------------------------------------------------------------


def _all_digits(text: String) -> Bool:
    if text.byte_length() == 0:
        return False
    for b in text.as_bytes():
        if b < 48 or b > 57:
            return False
    return True


def id_of(key: String, noun: String, text: String, host: HostFacts) raises -> UInt32:
    """The id `text` names: a number as it is (never looked up), or the name
    of a user or group (`noun`) in the host's account files."""
    if _all_digits(text):
        var value: UInt64 = 0
        for b in text.as_bytes():
            value = value * 10 + UInt64(b - 48)
            if value > U32_MAX:
                raise refusal(key, String("the ", noun, " id ", text, " is too large"))
        return UInt32(value)
    var found = host.users.id_of(text) if noun == "user" else host.groups.id_of(text)
    if not found:
        raise refusal(
            key, String(quoted(text), " is neither a ", noun, " id nor the name of a ", noun, " of this system")
        )
    return found.value()


def _owner_of(key: String, text: String, host: HostFacts) raises -> String:
    """`user:group`, each side a number or a name, as the `uid:gid` it is."""
    var parts = text.split(":")
    if len(parts) != 2 or parts[0].byte_length() == 0 or parts[1].byte_length() == 0:
        raise refusal(
            key,
            String(
                "must be user:group, two parts joined by one colon, each a number or a name of this system, not ",
                quoted(text),
            ),
        )
    var uid = id_of(key, "user", String(parts[0]), host)
    var gid = id_of(key, "group", String(parts[1]), host)
    return String(uid, ":", gid)


def _number(text: String) -> Optional[UInt64]:
    if not _all_digits(text) or text.byte_length() > 20:
        return None
    var value: UInt64 = 0
    for b in text.as_bytes():
        var digit = UInt64(b - 48)
        if value > (U64_MAX - digit) // 10:
            return None
        value = value * 10 + digit
    return value


def _subid(key: String, user: String, uid: UInt32, id: UInt64, file: String) raises -> UInt64:
    """The id `id` of the user's first range of at least 65536 ids in
    `file`."""
    var text: String
    try:
        with open(file, "r") as f:
            text = f.read()
    except e:
        raise refusal(key, String(file, " could not be read: ", e))
    for line in text.split("\n"):
        var fields = String(line).split(":")
        if len(fields) != 3:
            continue
        var name = String(fields[0])
        if name != user and name != String(uid):
            continue
        var start = _number(String(fields[1]))
        var count = _number(String(fields[2]))
        if not start or not count or count.value() < SUBIDS_AT_LEAST:
            continue
        if id >= count.value():
            raise refusal(
                key,
                String(
                    "id ", id, " is outside the range of ", count.value(), " ids of the user ", quoted(user),
                    " in ", file, ", which starts at ", start.value(),
                ),
            )
        var room = U64_MAX - start.value()
        if id > room or start.value() + id > LARGEST_ID:
            var sum = String(start.value() + id) if id <= room else String(
                "more than 18446744073709551615"
            )
            raise refusal(
                key,
                String(start.value(), " + ", id, " in ", file, " is ", sum, ", past 4294967294, the largest id of a user or a group"),
            )
        return start.value() + id
    raise refusal(
        key,
        String("the user ", quoted(user), " (uid ", uid, ") has no range of at least 65536 ids in ", file),
    )


def _subids_owner(key: String, table: Section, host: HostFacts) raises -> String:
    for name in table.names():
        if name != "subids_of" and name != "id":
            raise refusal(key, String("unknown field `", name, "`"))
    var user = table.string("subids_of")
    if not user:
        raise refusal(key, "missing field `subids_of`")
    var id = table.unsigned("id", 64)
    if not id:
        raise refusal(key, "missing field `id`")
    var uid = id_of(key, "user", user.value(), host)
    var first = _subid(key, user.value(), uid, id.value(), host.subuid_file)
    var group = _subid(key, user.value(), uid, id.value(), host.subgid_file)
    return String(first, ":", group)


# --- nfs and put ------------------------------------------------------------


def _strict(table: Section, known: List[String]) raises:
    for name in table.names():
        if not contains(known, name):
            raise refusal(table.place, String("unknown field `", name, "`, expected one of ", one_of(known)))


def _nfs(fs: Section, fetch_ms: UInt64, mut settings: Settings) raises:
    var place = fs.key("nfs")
    var given = fs.table_of("nfs")
    var table = given.value().copy() if given else Section.empty(place)
    _strict(table, nfs_keys())
    var rows = List[Tunable]()
    rows.append(count("fd_cache_shards", 32, 64, 1, 4096))
    rows.append(count("fd_cache_per_shard", 32, 64, 1, 65536))
    rows.append(dur("drain_wait", DRAIN_WAIT_MS, 1, MS_PER_H))
    apply(table, rows, "fs.nfs", settings)
    var drain = settings.number("fs.nfs.drain_wait")
    var dead = table.duration_ms("dead_timeout")
    var fetch_key = fs.key("fetch_timeout")
    var dead_ms: UInt64
    if dead:
        dead_ms = dead.value()
    else:
        dead_ms = ((fetch_ms + drain + MS_PER_S - 1) // MS_PER_S) * MS_PER_S + 20 * MS_PER_S
    if dead_ms <= fetch_ms:
        raise refusal(
            table.key("dead_timeout"),
            String(dead_ms, "ms is not more than ", fetch_key, " (", fetch_ms, "ms): a fill that the server still waits for would end the mount"),
        )
    if dead_ms > 2 * MS_PER_H:
        raise refusal(table.key("dead_timeout"), String(dead_ms, "ms is more than 7200000ms"))
    if dead_ms <= drain + fetch_ms:
        raise refusal(
            table.key("dead_timeout"),
            String(
                dead_ms, "ms is not more than ", table.key("drain_wait"), " and ", fetch_key, " together (",
                drain + fetch_ms, "ms): a hand-over to the next image may leave the mount unanswered that long, and the kernel would end the mount",
            ),
        )
    settings.put_number("fs.nfs.dead_timeout", dead_ms)
    var listen_text = table.string("listen")
    var listen = socket_address(listen_text.value() if listen_text else String(NFS_LISTEN))
    if not listen:
        raise refusal(table.key("listen"), "must be an address and a port, as 127.0.0.1:12049")
    if not listen.value().startswith("127."):
        raise refusal(
            table.key("listen"),
            "must be an IPv4 loopback address: the protocol has no authentication a network could rely on",
        )
    settings.put("fs.nfs.listen", listen.value())
    var mount = table.boolean("mount")
    settings.put_flag("fs.nfs.mount", mount.value() if mount else True)
    var user = table.string("mount_user")
    if user:
        var name = user.value()
        var good = name.byte_length() > 0 and name.byte_length() <= 64 and not name.startswith("-")
        for b in name.as_bytes():
            var letter = (b >= 65 and b <= 90) or (b >= 97 and b <= 122) or (b >= 48 and b <= 57)
            if not letter and b != 95 and b != 46 and b != 45:
                good = False
        if not good:
            raise refusal(
                table.key("mount_user"),
                "must be a user name of letters, digits, `_`, `.` and `-`, not starting with `-`",
            )
        settings.put("fs.nfs.mount_user", name)
    var waits = List[Tunable]()
    waits.append(dur("mount_wait", 30 * MS_PER_S, MS_PER_S, MS_PER_H))
    waits.append(dur("mount_retry", 500, 1, MS_PER_M))
    waits.append(dur("jukebox_after", 20 * MS_PER_S, 1, 10 * MS_PER_M))
    waits.append(dur("unmount_wait", 20 * MS_PER_S, MS_PER_S, MOST_UNMOUNT_WAIT_MS))
    apply(table, waits, "fs.nfs", settings)


def _put_prefix_ok(prefix: String) -> Bool:
    if not prefix.endswith("/"):
        return False
    var names = String(prefix[byte = 0 : prefix.byte_length() - 1]).split("/")
    if len(names) > 32:
        return False
    for name in names:
        var part = String(name)
        if part.byte_length() == 0 or part.byte_length() > 255 or part == "." or part == "..":
            return False
        for b in part.as_bytes():
            if b <= 32 or b == 127:
                return False
    return True


def check_prefix_list(key: String, prefixes: List[String]) raises:
    """The key prefixes a job may write under, the value of `key`: of the put
    directory (`fs.put.prefixes`) and of the put ingest
    (`local_cache.put_ingest_prefixes`) alike. Refuses an empty list, a prefix
    that is not names joined by `/` and ending in `/`, and one under a prefix
    the proxy keeps for itself."""
    if len(prefixes) == 0:
        raise refusal(key, "is empty: no key could be written")
    for prefix in prefixes:
        if not _put_prefix_ok(prefix):
            raise refusal(key, String(quoted(prefix), " is not a key prefix of names joined by `/` and ending in `/`"))
    for prefix in prefixes:
        for reserved in String(RESERVED).split(" "):
            if prefix.startswith(String(reserved)):
                raise refusal(key, String(quoted(prefix), " is under a prefix the proxy keeps for itself"))


def _put(fs: Section, linux: Bool, mut settings: Settings) raises -> Bool:
    """`put`, the put directory; returns whether it is served."""
    var given = fs.table_of("put")
    if not given:
        return False
    var table = given.value().copy()
    _strict(table, put_keys())
    for name in String("max_object_bytes max_dir_bytes max_dir_files").split(" "):
        var limit = table.unsigned(String(name), 64)
        if limit and limit.value() == 0:
            raise refusal(table.key(String(name)), "must be at least 1")
    var rows = List[Tunable]()
    rows.append(count("commit_deadline_secs", 64, 30, 1, 3600))
    rows.append(count("stage_ttl_secs", 64, 43200, 901, 604800))
    rows.append(count("committed_ttl_secs", 64, 600, 1, 604800))
    var scratch = Settings()
    apply(table, rows, "fs.put", scratch)
    var enabled = table.boolean("enabled")
    if not enabled or not enabled.value():
        return False
    var prefixes = table.strings("prefixes")
    if not prefixes:
        raise needed(table.key("prefixes"))
    check_prefix_list(table.key("prefixes"), prefixes.value())
    var stage = table.string("stage_dir")
    if not stage:
        raise needed(table.key("stage_dir"))
    if not stage.value().startswith("/"):
        raise refusal(table.key("stage_dir"), "must be an absolute path")
    if not linux:
        raise refusal(
            table.key("enabled"), "the put directory is served by the FUSE frontend (Linux) alone in this release"
        )
    for key in scratch.keys():
        settings.put(key, scratch.text(key))
    settings.put_list("fs.put.prefixes", prefixes.value())
    settings.put("fs.put.stage_dir", stage.value())
    return True


# --- the volume of a path ---------------------------------------------------


def _volume(key: String, path: String) raises -> UInt64:
    """The device of `path`, or of its nearest ancestor that is there."""
    var at = path
    while not exists(at) and at != "/":
        var cut = at.rfind("/").or_else(-1)
        at = String(at[byte=0:cut]) if cut > 0 else String("/")
    try:
        return UInt64(stat(at).st_dev)
    except e:
        raise refusal(key, String(quoted(path), " could not be looked at: ", e))


# --- the fs interface -------------------------------------------------------


def read_fs(at: String, params: Section, host: HostFacts, mut settings: Settings) raises:
    """The fs interface at `at` (`interface[n]`) of a cache node, after
    `[local_cache]` (whose path it reads) and the sockets of `[server]` and
    the mount provider."""
    var place = params.place
    var owner_text = Optional[String](None)
    if params.has("owner"):
        var kind = params.kind_of("owner")
        if kind == TomlKind.TABLE:
            owner_text = _subids_owner(params.key("owner"), params.table_of("owner").value(), host)
        elif kind == TomlKind.STRING:
            owner_text = params.string("owner")
        else:
            raise refusal(params.key("owner"), 'expected "user:group" or a table { subids_of, id }')
    var cache_dir = normalised(settings.text("local_cache.path"))
    if not cache_dir:
        raise refusal(
            "local_cache.path",
            "must be an absolute path in a file with an fs interface: the file system reads the cache's files by it",
        )
    var given_mount = params.string("mountpoint")
    var mountpoint = given_mount.value() if given_mount else String(DEFAULT_MOUNTPOINT)
    var given_runtime = params.string("runtime_dir")
    var runtime_dir = given_runtime.value() if given_runtime else String(DEFAULT_RUNTIME_DIR)
    var given_control = params.string("control_socket")
    var control = given_control.value() if given_control else String(runtime_dir, "/control.sock")
    if control.byte_length() > MOST_SOCKET_PATH:
        raise refusal(
            params.key("control_socket"),
            String("is ", control.byte_length(), " bytes; the path of a Unix socket is at most 103"),
        )
    var waits = List[Tunable]()
    waits.append(dur("handoff_wait", 120 * MS_PER_S, MS_PER_S, MS_PER_H))
    waits.append(dur("recover_wait", 30 * MS_PER_S, MS_PER_S, MS_PER_H))
    waits.append(dur("fetch_timeout", FETCH_TIMEOUT_MS, 1, MS_PER_H))
    waits.append(count("threads", 32, THREADS, 1, 252))
    waits.append(count("reattach_concurrency", 32, 16, 1, 1024))
    waits.append(count("tree_idle_secs", 64, 900, 1, 604800))
    waits.append(count("tree_list_ram_bytes", 64, TREE_LIST_RAM_BYTES, 4096, U64_MAX))
    waits.append(count("read_buffers", 32, FS_READ_BUFFERS, 1, 4096))
    apply(params, waits, "fs", settings)
    var group = params.string("client_group")
    if not group:
        raise needed(params.key("client_group"))
    if not owner_text:
        raise needed(params.key("owner"))
    var paths = List[Tuple[String, String]]()
    paths.append(("mountpoint", mountpoint))
    paths.append(("runtime_dir", runtime_dir))
    paths.append(("control_socket", control))
    for named in paths:
        if not named[1].startswith("/"):
            raise refusal(params.key(named[0]), "must be an absolute path")
    var gid = id_of(params.key("client_group"), "group", group.value(), host)
    var owner = _owner_of(params.key("owner"), owner_text.value(), host)
    _nfs(params, settings.number("fs.fetch_timeout"), settings)
    var put = _put(params, host.linux, settings)
    var runtime = normalised(runtime_dir).value()
    if holds(cache_dir.value(), runtime):
        raise refusal(
            params.key("runtime_dir"),
            String(quoted(runtime_dir), " is inside local_cache.path: it is not a place for the cache's files"),
        )
    var sockets = List[Tuple[String, String]]()
    sockets.append(("server.handoff_socket", "server.handoff_socket"))
    sockets.append(("mount-provider interface params.socket", "interface.mount_provider.socket"))
    for socket in sockets:
        if settings.has(socket[1]) and settings.text(socket[1]) == control:
            raise refusal(
                params.key("control_socket"),
                String(quoted(control), " is ", socket[0], " too; the two sockets are two files"),
            )
    if put:
        var stage = settings.text("fs.put.stage_dir")
        var stage_key = String(place, ".put.stage_dir")
        var stage_volume = _volume(stage_key, stage)
        var cache_volume = _volume("local_cache.path", settings.text("local_cache.path"))
        if stage_volume != cache_volume:
            raise refusal(
                stage_key,
                String(quoted(stage), " is not on the file system of local_cache.path: a staged file becomes a file of the cache by a rename"),
            )
    settings.put("fs.mountpoint", mountpoint)
    settings.put("fs.runtime_dir", runtime_dir)
    settings.put("fs.control_socket", control)
    settings.put_number("fs.client_group", UInt64(gid))
    settings.put("fs.owner", owner)
    settings.put_flag("fs.put", put)


def check_provider_socket(settings: Settings) raises:
    """The mount provider's socket is neither in the cache directory nor the
    hand-over socket."""
    if not settings.has("interface.mount_provider.socket"):
        return
    var key = String("mount-provider interface params.socket")
    var socket = settings.text("interface.mount_provider.socket")
    var cache_dir = normalised(settings.text("local_cache.path"))
    var at = normalised(socket)
    if cache_dir and at and holds(cache_dir.value(), at.value()):
        raise refusal(key, String(quoted(socket), " is inside local_cache.path: it is not a place for the cache's files"))
    if settings.has("server.handoff_socket") and settings.text("server.handoff_socket") == socket:
        raise refusal(key, String(quoted(socket), " is server.handoff_socket too; the two sockets are two files"))
