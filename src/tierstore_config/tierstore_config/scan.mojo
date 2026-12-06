# =============================================================================
# scan.mojo: the checks of the whole file that come before its settings.
#
# - The secret rule: a key whose name looks like a secret (`password`,
#   `token`, `secret_key`, ...) is refused wherever it is, known or not: a
#   secret is never in the file, only the path of the file that holds it.
# - The parts this release does not serve: each table, interface type or
#   tier kind of the Rust release that the first Mojo release does not serve
#   (docs/design/mojo-tierstore.md, sections 1.1 and 5.2) is refused by name,
#   so a node whose file asks for one stays on the release that serves it.
# - Unknown keys: a key that neither release knows is warned about, one line
#   each, sorted, and ignored, as the Rust release does, so a key a later
#   release adds is harmless. Every key of the Rust release is known here.
#
# Keys are visited in sorted order at each level, the order the Rust release
# finds them in, so both name the same key first.
# =============================================================================

from std.collections import Optional

from toml import TomlKind, TomlValue

from .errors import refusal
from .known import (
    contains,
    content_keys,
    local_cache_keys,
    policy_keys,
    server_keys,
    tier_keys,
    top_keys,
    trees_keys,
)

comptime SECRET_WHY = "a secret is never in the file; give the path of the file that holds it (a key whose name ends in _file)"
comptime _SECRET_WORDS = "secret password passphrase token credentials apikey psk"
comptime NOT_SERVED_TAIL = "; a node whose file has it stays on a release that serves it"


def not_served(key: String, what: String) -> Error:
    """The refusal of a part of the Rust release that this release does not
    serve."""
    return refusal(
        key, String("is not served by this release (", what, ")", NOT_SERVED_TAIL)
    )


def looks_secret(name: String) -> Bool:
    """Whether a key's name looks like a secret, by the Rust release's rule."""
    var key = name.lower()
    if key.endswith("_file") or key.endswith("_files"):
        return False
    for word in _SECRET_WORDS.split(" "):
        if word in key:
            return True
    return key == "key" or key.startswith("access_key") or key.endswith("_key")


def _sorted_keys(table: TomlValue) raises -> List[String]:
    var keys = table.keys()
    sort(keys)
    return keys^


def find_secret(path: String, table: TomlValue) raises:
    """Refuses the first key, in sorted order and depth first, that looks
    like a secret; `server.min_secret_bytes` is the one name allowed."""
    for name in _sorted_keys(table):
        var here = name if path.byte_length() == 0 else String(path, ".", name)
        if looks_secret(name) and here != "server.min_secret_bytes":
            raise refusal(here, SECRET_WHY)
        ref value = table.get(name)
        if value.kind() == TomlKind.TABLE:
            find_secret(here, value)
        elif value.kind() == TomlKind.ARRAY:
            for i in range(len(value)):
                ref item = value.at(i)
                if item.kind() == TomlKind.TABLE:
                    find_secret(here, item)


def refuse_parts_not_served(doc: TomlValue) raises:
    """Refuses, by name, a part of the Rust release this release does not
    serve."""
    if doc.has("hot_store"):
        raise not_served("hot_store", "the hot tier of a storage node")
    if doc.has("oci"):
        raise not_served("oci", "the OCI front")
    if doc.has("cache"):
        raise not_served("cache", "a read path of its own beside [local_cache]")
    if doc.has("interface"):
        ref list = doc.get("interface")
        if list.kind() == TomlKind.ARRAY:
            for i in range(len(list)):
                ref entry = list.at(i)
                if entry.kind() != TomlKind.TABLE or not entry.has("type"):
                    continue
                ref kind = entry.get("type")
                if kind.kind() == TomlKind.STRING and kind.as_string() == "oci":
                    raise not_served(
                        String("interface[", i, "].type"), "the OCI front"
                    )
    if doc.has("cold_store"):
        ref cold = doc.get("cold_store")
        if cold.kind() == TomlKind.TABLE and cold.has("kind"):
            ref kind = cold.get("kind")
            if kind.kind() == TomlKind.STRING:
                var name = kind.as_string()
                if name == "dir" or name == "memory":
                    raise not_served(
                        "cold_store.kind", String("a tier of kind ", '"', name, '"')
                    )
    if doc.has("local_cache"):
        ref cache = doc.get("local_cache")
        if cache.kind() == TomlKind.TABLE and cache.has("outbox"):
            raise not_served("local_cache.outbox", "write-behind")
    if doc.has("server"):
        ref server = doc.get("server")
        if server.kind() == TomlKind.TABLE:
            for name in String("tls_cert_file tls_key_file").split(" "):
                if server.has(String(name)):
                    raise not_served(
                        String("server.", name), "TLS on the S3 front"
                    )


def _known_of(table: String) -> List[String]:
    """The keys of a table a loaded file may have (the others of the Rust
    release, `[hot_store]`, `[oci]` and `[cache]`, are refused by name)."""
    if table == "server":
        return server_keys()
    if table == "cold_store":
        return tier_keys()
    if table == "local_cache":
        return local_cache_keys()
    if table == "trees":
        return trees_keys()
    if table == "content_addressed":
        return content_keys()
    return policy_keys()


def _unknown_in(
    place: String, table: TomlValue, known: List[String], mut found: List[String]
) raises:
    for name in table.keys():
        if not contains(known, name):
            found.append(String(place, ".", name))


def unknown_keys(doc: TomlValue) raises -> List[String]:
    """The keys of the file neither release knows, sorted, each once."""
    var found = List[String]()
    for name in doc.keys():
        if not contains(top_keys(), name):
            found.append(name)
            continue
        if name == "interface":
            # An interface entry refuses a key it does not know.
            continue
        ref value = doc.get(name)
        var known = _known_of(name)
        if value.kind() == TomlKind.TABLE:
            _unknown_in(name, value, known, found)
        elif value.kind() == TomlKind.ARRAY:
            for i in range(len(value)):
                ref item = value.at(i)
                if item.kind() == TomlKind.TABLE:
                    _unknown_in(name, item, known, found)
    sort(found)
    var out = List[String]()
    for key in found:
        if len(out) == 0 or out[len(out) - 1] != key:
            out.append(key)
    return out^


def unknown_key_line(key: String) -> String:
    """The warning of a key neither release knows, word for word."""
    return String(
        "tierstore: config key ", key, " is not known to this release and is ignored"
    )
