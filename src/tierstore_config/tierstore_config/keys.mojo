# =============================================================================
# keys.mojo: the key files of `[server]`, read and checked as the Rust
# release's `--check-config` reads them, after the file has loaded.
#
# Each file must be the file itself (not a link), owned by the user the
# process runs as, and readable by that user alone. Its text is a key:
#
# - `access_key_file`, `read_only_key_files`: JSON of exactly
#   `access_key_id` and `secret_access_key`, or the id on the first line and
#   the secret on the second;
# - `presign_key_files`: JSON with a `ceiling` (prefix, max_expires_secs,
#   max_object_bytes);
# - `gc_key_files`: JSON with the `prefix` the key collects under;
# - `scoped_key_files`: JSON with the three lists of prefixes it may read,
#   write and delete under.
#
# Then no two keys share an id, and each secret has `min_secret_bytes` bytes
# at least. A refusal names the key and the file, and never the secret.
# =============================================================================

from std.collections import Optional
from std.os import lstat
from std.os.path import exists, islink

from json import JsonValue, parse_json_value

from .host import HostFacts
from .settings import Settings
from .units import quoted

comptime JSON_FORM = "not JSON of exactly access_key_id and secret_access_key, both non-empty strings"
comptime LINES_FORM = "the id is on the first line and the secret on the second"
comptime INVALID_KEY = "invalid presigning key: "
comptime ODD_ID = "the id or the secret is empty, or the id is odd"
comptime RESERVED = "_journal/ _tiering/ _entries/"
comptime MAX_EXPIRES_SECS: UInt64 = 604800
comptime MAX_OBJECT_BYTES: UInt64 = 5368709120
comptime PROBE_NAMES = "healthz readyz usagez metricz"
comptime GRANT_IGNORED = "is ignored: the read grant was removed; use a presigned GET URL"


@fieldwise_init
struct Key(Copyable, Movable):
    """A key of a file: which list it is from (the setting's name), its id
    and its secret."""

    var flag: String
    var id: String
    var secret: String


def _fail(flag: String, path: String, why: String) -> Error:
    return Error(String(flag, " ", path, ": ", why))


def read_private_text(flag: String, path: String, host: HostFacts) raises -> String:
    """The text of a key file that its owner alone may read."""
    if islink(path):
        raise _fail(flag, path, "is a symbolic link; name the file itself")
    if not exists(path):
        raise _fail(flag, path, "No such file or directory (os error 2)")
    var meta = lstat(path)
    if UInt32(Int(meta.st_uid)) != host.euid:
        raise _fail(flag, path, "is not owned by the user the server runs as")
    if Int(meta.st_mode) & 0o077 != 0:
        raise _fail(flag, path, "others can read it; make it mode 0600")
    try:
        with open(path, "r") as f:
            return f.read()
    except e:
        raise _fail(flag, path, String(e))


def _json_or_none(text: String) -> Optional[JsonValue]:
    try:
        return parse_json_value(text)
    except:
        return None


def _exactly(value: JsonValue, names: String) raises -> Bool:
    """Whether `value` is an object of exactly the members `names`."""
    if not value.is_object():
        return False
    var wanted = names.split(" ")
    if value.num_members() != len(wanted):
        return False
    for name in wanted:
        if not value.has(String(name)):
            return False
    return True


def _string(value: JsonValue, name: String) raises -> Optional[String]:
    ref member = value.get(name)
    if not member.is_string():
        return None
    return member.as_string()


def _strings(value: JsonValue, name: String) raises -> Optional[List[String]]:
    ref member = value.get(name)
    if not member.is_array():
        return None
    var out = List[String]()
    for i in range(member.array_len()):
        ref item = member.element_at(i)
        if not item.is_string():
            return None
        out.append(item.as_string())
    return out^


def _unsigned(value: JsonValue, name: String) raises -> Optional[UInt64]:
    ref member = value.get(name)
    if not member.is_number() or not member.is_integral_number():
        return None
    try:
        return member.as_uint64()
    except:
        return None


def _credentials(flag: String, path: String, host: HostFacts) raises -> Key:
    """The id and the secret of an access or read-only key file, in either
    form."""
    var text = read_private_text(flag, path, host)
    if text.lstrip().startswith("{"):
        var value = _json_or_none(text)
        if not value or not _exactly(value.value(), "access_key_id secret_access_key"):
            raise _fail(flag, path, JSON_FORM)
        var id = _string(value.value(), "access_key_id")
        var secret = _string(value.value(), "secret_access_key")
        if not id or not secret or (id.value()).byte_length() == 0 or (secret.value()).byte_length() == 0:
            raise _fail(flag, path, JSON_FORM)
        return Key(flag, id.value(), secret.value())
    var lines = text.splitlines()
    var id = String(lines[0].strip()) if len(lines) > 0 else String()
    var secret = String(lines[1].strip()) if len(lines) > 1 else String()
    if id.byte_length() == 0 or secret.byte_length() == 0:
        raise _fail(flag, path, LINES_FORM)
    return Key(flag, id^, secret^)


def read_access_key(flag: String, path: String, host: HostFacts) raises -> Key:
    """The id and the secret of the key file at `path`, which the setting or
    flag `flag` names, to sign requests with: an access key in either form,
    else a scoped key; for a file that is neither, the access key's
    refusal."""
    try:
        return _credentials(flag, path, host)
    except plain:
        try:
            return _scoped(flag, path, host)
        except:
            raise plain^


def _check_credentials(flag: String, path: String, id: String, secret: String) raises:
    var plain = id.byte_length() > 0 and secret.byte_length() > 0
    for b in id.as_bytes():
        if b < 33 or b > 126 or b == 47 or b == 44 or b == 61:
            plain = False
    if not plain:
        raise _fail(flag, path, String(INVALID_KEY, ODD_ID))


def _is_name(text: String) -> Bool:
    """A key or a prefix a key may cover: at most 1024 bytes, no character
    XML 1.0 forbids, and no `.` or `..` segment."""
    if text.byte_length() > 1024:
        return False
    for b in text.as_bytes():
        if (b <= 8) or b == 11 or b == 12 or (b >= 14 and b <= 31):
            return False
    if "￾" in text or "￿" in text:
        return False
    for segment in text.split("/"):
        if segment == "." or segment == "..":
            return False
    return True


def _valid_prefix(prefix: String) -> Bool:
    """A prefix a presigning or GC key may have: a name, not empty, not
    starting with `/`, and neither under a prefix of the store nor a prefix
    of one."""
    if prefix.byte_length() == 0 or prefix.startswith("/") or not _is_name(prefix):
        return False
    for reserved in String(RESERVED).split(" "):
        var r = String(reserved)
        if prefix.startswith(r) or r.startswith(prefix):
            return False
    return True


def _presign(flag: String, path: String, host: HostFacts) raises -> Key:
    var text = read_private_text(flag, path, host)
    var value = _json_or_none(text)
    var form = String("not JSON of exactly access_key_id, secret_access_key and a ceiling")
    if not value or not _exactly(value.value(), "access_key_id secret_access_key ceiling"):
        raise _fail(flag, path, form)
    ref key = value.value()
    var id = _string(key, "access_key_id")
    var secret = _string(key, "secret_access_key")
    ref ceiling = key.get("ceiling")
    if not id or not secret or not _exactly(ceiling, "prefix max_expires_secs max_object_bytes"):
        raise _fail(flag, path, form)
    var prefix = _string(ceiling, "prefix")
    var expires = _unsigned(ceiling, "max_expires_secs")
    var bytes = _unsigned(ceiling, "max_object_bytes")
    if not prefix or not expires or not bytes:
        raise _fail(flag, path, form)
    _check_credentials(flag, path, id.value(), secret.value())
    if not _valid_prefix(prefix.value()):
        raise _fail(flag, path, String(INVALID_KEY, "the ceiling prefix is not a valid prefix"))
    if not prefix.value().endswith("/"):
        raise _fail(flag, path, String(INVALID_KEY, "the ceiling prefix does not end in /"))
    if expires.value() < 1 or expires.value() > MAX_EXPIRES_SECS:
        raise _fail(flag, path, String(INVALID_KEY, "max_expires_secs is from 1 to 604800"))
    if bytes.value() < 1 or bytes.value() > MAX_OBJECT_BYTES:
        raise _fail(flag, path, String(INVALID_KEY, "max_object_bytes is from 1 to 5368709120"))
    return Key(flag, id.value(), secret.value())


def _gc(flag: String, path: String, host: HostFacts) raises -> Key:
    var text = read_private_text(flag, path, host)
    var value = _json_or_none(text)
    var form = String("not JSON of exactly access_key_id, secret_access_key and prefix")
    if not value or not _exactly(value.value(), "access_key_id secret_access_key prefix"):
        raise _fail(flag, path, form)
    var id = _string(value.value(), "access_key_id")
    var secret = _string(value.value(), "secret_access_key")
    var prefix = _string(value.value(), "prefix")
    if not id or not secret or not prefix:
        raise _fail(flag, path, form)
    _check_credentials(flag, path, id.value(), secret.value())
    if not _valid_prefix(prefix.value()) or not prefix.value().endswith("/"):
        raise _fail(flag, path, String(INVALID_KEY, "the prefix is not a valid prefix ending in /"))
    return Key(flag, id.value(), secret.value())


def _scoped(flag: String, path: String, host: HostFacts) raises -> Key:
    var text = read_private_text(flag, path, host)
    var value = _json_or_none(text)
    var form = String(
        "not JSON of exactly access_key_id, secret_access_key, read_prefixes, write_prefixes and delete_prefixes (the last three lists of strings)"
    )
    var names = String("access_key_id secret_access_key read_prefixes write_prefixes delete_prefixes")
    if not value or not _exactly(value.value(), names):
        raise _fail(flag, path, form)
    var id = _string(value.value(), "access_key_id")
    var secret = _string(value.value(), "secret_access_key")
    var lists = List[List[String]]()
    for name in String("read_prefixes write_prefixes delete_prefixes").split(" "):
        var list = _strings(value.value(), String(name))
        if not list:
            raise _fail(flag, path, form)
        lists.append(list.value().copy())
    if not id or not secret:
        raise _fail(flag, path, form)
    _check_credentials(flag, path, id.value(), secret.value())
    if len(lists[0]) == 0 and len(lists[1]) == 0 and len(lists[2]) == 0:
        raise _fail(flag, path, String(INVALID_KEY, "the three prefix lists are all empty"))
    for list in lists:
        for prefix in list:
            if not _valid_prefix(prefix) or not prefix.endswith("/"):
                raise _fail(flag, path, String(INVALID_KEY, "a prefix is not a valid prefix ending in /"))
            for segment in prefix.split("/"):
                for reserved in String("_journal _tiering _entries").split(" "):
                    if segment == reserved:
                        raise _fail(
                            flag, path, String(INVALID_KEY, "a prefix is, or contains, _journal/, _tiering/ or _entries/")
                        )
    return Key(flag, id.value(), secret.value())


def _distinct(mut seen: List[String], keys: List[Key]) raises:
    for key in keys:
        for id in seen:
            if id == key.id:
                raise Error(String("the access key id ", quoted(key.id), " is used twice among the key flags"))
        seen.append(key.id)


def check_server(settings: Settings, host: HostFacts) raises -> List[String]:
    """The checks of `--check-config` after the file loads: the bucket's
    name, the zero waits, and the key files. Returns the warnings of the
    read grant's settings, which are ignored."""
    var notes = List[String]()
    if settings.number("server.s3_request_timeout") == 0:
        raise Error("server.s3_request_timeout must be longer than zero")
    var bucket = settings.text("server.bucket")
    for name in String(PROBE_NAMES).split(" "):
        if bucket == String(name):
            raise Error(String("server.bucket ", quoted(bucket), " is the name of a probe path"))
    if settings.text("server.grant_key_files") != "[]":
        notes.append(String("tierstore: server.grant_key_files ", GRANT_IGNORED))
    if settings.has("server.grant_max_lifetime"):
        notes.append(String("tierstore: server.grant_max_lifetime ", GRANT_IGNORED))
    if settings.number("server.body_idle_timeout") == 0:
        raise Error("server.body_idle_timeout must be longer than zero")
    var full = _credentials("server.access_key_file", settings.text("server.access_key_file"), host)
    var read_only = List[Key]()
    for path in settings.list("server.read_only_key_files"):
        read_only.append(_credentials("server.read_only_key_files", path, host))
    var seen = List[String]()
    seen.append(full.id)
    for key in read_only:
        for id in seen:
            if id == key.id:
                raise Error(
                    String(
                        "the access key id ", quoted(key.id),
                        " is used twice among server.access_key_file and server.read_only_key_files",
                    )
                )
        seen.append(key.id)
    var presign = List[Key]()
    for path in settings.list("server.presign_key_files"):
        presign.append(_presign("server.presign_key_files", path, host))
    var gc = List[Key]()
    for path in settings.list("server.gc_key_files"):
        gc.append(_gc("server.gc_key_files", path, host))
    var scoped = List[Key]()
    for path in settings.list("server.scoped_key_files"):
        scoped.append(_scoped("server.scoped_key_files", path, host))
    _distinct(seen, gc)
    _distinct(seen, scoped)
    _distinct(seen, presign)
    var least = settings.number("server.min_secret_bytes")
    var all = List[Key]()
    all.append(full.copy())
    all.extend(read_only^)
    all.extend(presign^)
    all.extend(gc^)
    all.extend(scoped^)
    for key in all:
        if UInt64(key.secret.byte_length()) < least:
            raise Error(
                String(
                    key.flag, ": the secret of the access key ", quoted(key.id), " has ",
                    key.secret.byte_length(), " bytes; at least ", least, " are required (server.min_secret_bytes)",
                )
            )
    return notes^
