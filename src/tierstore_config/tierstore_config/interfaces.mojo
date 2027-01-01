# =============================================================================
# interfaces.mojo: the `[[interface]]` entries of a cache node.
#
# A cache node serves three types: `s3` (the S3 front, on `port` or
# `addresses`), `mount-provider` (the mount provider, on a Unix `socket`) and
# `fs` (the trees as one file system; fs.mojo reads its params). The entries
# are numbered from 0 in the file's order, and the old form of the S3 front,
# `server.listen`, counts as one more `s3` entry after them; both forms load
# to the same settings (`interface.s3.addresses`).
#
# An entry takes `type` and `params` alone, and its params only the Rust
# release's names: anything else is refused, naming the keys it takes. Each
# type refuses the params of the others, in the Rust release's words and
# order. The OCI type is refused before this (scan.mojo).
# =============================================================================

from std.collections import Optional

from toml import TomlKind, TomlValue

from .errors import check_within, needed, refusal
from .known import contains, fs_params, oci_params, one_of, params_keys
from .reader import Section
from .settings import Settings
from .units import MS_PER_S, check_lock_path, check_socket_length, quoted

comptime DEFAULT_MOUNTPOINT = "/run/tierstore/fs"
comptime FETCH_TIMEOUT_MS: UInt64 = 60 * MS_PER_S
comptime TREES_REMOVED = "the trees interface was removed: delete this [[interface]] entry (the tree store, the mount provider and the fs interface are unchanged)"
comptime NO_FS = 'a mount-provider needs an [[interface]] with type = "fs" in the same file: the provider answers directories under that interface\'s mount, and no other process serves one (tierstore fs is no longer a process of its own)'


struct Interfaces(Copyable, Movable):
    """What the entries ask for: the S3 front's addresses, and the places of
    the mount provider and of the fs interface (`interface[{n}]`), whose
    params fs.mojo and the cache checks read."""

    var s3: List[String]
    var provider_at: String
    var provider: Optional[Section]
    var fs_at: String
    var fs: Optional[Section]

    def __init__(out self):
        self.s3 = List[String]()
        self.provider_at = String()
        self.provider = None
        self.fs_at = String()
        self.fs = None


def _octet(text: String) -> Optional[Int]:
    if text.byte_length() == 0 or text.byte_length() > 3 or (text.byte_length() > 1 and text.startswith("0")):
        return None
    var value = 0
    for b in text.as_bytes():
        if b < 48 or b > 57:
            return None
        value = value * 10 + Int(b - 48)
    if value > 255:
        return None
    return value


def _ipv4(text: String) -> Bool:
    var parts = text.split(".")
    if len(parts) != 4:
        return False
    for part in parts:
        if not _octet(String(part)):
            return False
    return True


def _ipv6_groups(text: String) -> Optional[List[String]]:
    """The eight groups of an IPv6 address, each in lower-case hex without
    leading zeros, or none when `text` is not one."""
    var halves = text.split("::")
    if len(halves) > 2:
        return None
    var head = List[String]()
    var tail = List[String]()
    for i in range(len(halves)):
        var half = String(halves[i])
        if half.byte_length() == 0:
            continue
        for group in half.split(":"):
            var g = String(group).lower()
            if g.byte_length() == 0 or g.byte_length() > 4:
                return None
            for b in g.as_bytes():
                var hexdigit = (b >= 48 and b <= 57) or (b >= 97 and b <= 102)
                if not hexdigit:
                    return None
            while g.byte_length() > 1 and g.startswith("0"):
                var next_g = String(g[byte=1:])
                g = next_g^
            if i == 0:
                head.append(g)
            else:
                tail.append(g)
    var given = len(head) + len(tail)
    if len(halves) == 1 and given != 8:
        return None
    if len(halves) == 2 and given > 7:
        return None
    var out = head.copy()
    for _ in range(8 - given):
        out.append(String("0"))
    out.extend(tail^)
    return out^


def socket_address(text: String) -> Optional[String]:
    """The canonical text of a socket address, `1.2.3.4:80` or `[::1]:80`
    (an IPv6 address written as its eight groups), or none."""
    var at = text.rfind(":").or_else(-1)
    if at < 0:
        return None
    var port_text = String(text[byte = at + 1 :])
    var host = String(text[byte=0:at])
    if port_text.byte_length() == 0 or port_text.byte_length() > 5:
        return None
    var port = 0
    for b in port_text.as_bytes():
        if b < 48 or b > 57:
            return None
        port = port * 10 + Int(b - 48)
    if port > 65535:
        return None
    if host.startswith("[") and host.endswith("]"):
        var groups = _ipv6_groups(String(host[byte = 1 : host.byte_length() - 1]))
        if not groups:
            return None
        return String("[", ":".join(groups.value()), "]:", port)
    if not _ipv4(host):
        return None
    return String(host, ":", port)


def _port_of(address: String) -> String:
    return String(address[byte = address.rfind(":").or_else(-1) + 1 :])


def addresses_of(section: Section, what: String) raises -> List[String]:
    """A socket address or a list of them, each in canonical form."""
    var key = section.key(what)
    var texts = List[String]()
    ref value = section.table.get(what)
    if value.kind() == TomlKind.STRING:
        texts.append(value.as_string())
    elif value.kind() == TomlKind.ARRAY:
        for i in range(len(value)):
            ref item = value.at(i)
            if item.kind() != TomlKind.STRING:
                raise section.wrong(what, "a socket address, or a list of them")
            texts.append(item.as_string())
    else:
        raise section.wrong(what, "a socket address, or a list of them")
    var out = List[String]()
    for text in texts:
        var address = socket_address(text)
        if not address:
            raise refusal(key, "invalid socket address syntax")
        out.append(address.value())
    return out^


def _refuse_given(place: Section, names: List[String], why: String) raises:
    """Refuses the first of `names` the params give."""
    for name in names:
        if place.has(name):
            raise refusal(place.key(name), why)


def _s3_listen(at: String, params: Section) raises -> List[String]:
    var has_port = params.has("port")
    var has_addresses = params.has("addresses")
    if has_port and has_addresses:
        raise refusal(params.place, "give port or addresses, not both")
    if not has_port and not has_addresses:
        raise refusal(params.place, "it needs port or addresses")
    if has_port:
        var port = params.unsigned("port", 16).value()
        check_within(params.key("port"), port, 1, 65535)
        var one = List[String]()
        one.append(String("0.0.0.0:", port))
        return one^
    var listed = addresses_of(params, "addresses")
    if len(listed) == 0:
        raise refusal(params.key("addresses"), "it needs at least one address")
    return listed^


def _check_s3(params: Section) raises:
    var tls = List[String]()
    tls.append("tls_cert_file")
    tls.append("tls_key_file")
    _refuse_given(params, tls, "an s3 interface has no TLS yet")
    var others = oci_params()
    var rest = List[String]()
    for i in range(4, len(others)):
        rest.append(others[i])
    _refuse_given(params, rest, 'not for type "s3"')
    var provider = List[String]()
    provider.append("socket")
    provider.append("mountpoint")
    provider.append("fetch_timeout")
    _refuse_given(params, provider, 'not for type "s3"')
    _refuse_given(params, fs_params(), 'not for type "s3"')


def _provider(params: Section, mut settings: Settings) raises -> String:
    """The mount provider's params; returns its own `mountpoint`, empty when
    left out."""
    _refuse_given(
        params, oci_params(), 'not for type "mount-provider": it listens on its socket alone'
    )
    _refuse_given(params, fs_params(), 'not for type "mount-provider"')
    var socket = params.string("socket")
    if not socket:
        raise needed(params.key("socket"))
    check_lock_path(params.key("socket"), socket.value())
    check_socket_length(params.key("socket"), socket.value())
    var given = params.string("mountpoint")
    var mountpoint = given.value() if given else String(DEFAULT_MOUNTPOINT)
    if not mountpoint.startswith("/"):
        raise refusal(
            params.key("mountpoint"), String(quoted(mountpoint), " must be an absolute path")
        )
    var timeout = params.duration_ms("fetch_timeout")
    var timeout_ms = timeout.value() if timeout else FETCH_TIMEOUT_MS
    if timeout_ms == 0:
        raise refusal(params.key("fetch_timeout"), "it must be longer than zero")
    settings.put("interface.mount_provider.socket", socket.value())
    settings.put("interface.mount_provider.mountpoint", mountpoint)
    settings.put_number("interface.mount_provider.fetch_timeout", timeout_ms)
    return given.value() if given else String()


def _fs(params: Section) raises:
    var others = oci_params()
    others.append("socket")
    _refuse_given(
        params, others, 'not for type "fs": the file system is served on its mount point alone'
    )
    if params.has("fill_socket"):
        raise refusal(
            params.key("fill_socket"),
            "not a param of an fs interface: the file system is served by the process that holds the cache, which it asks for fills itself",
        )
    if params.has("cache_path"):
        raise refusal(
            params.key("cache_path"),
            "not a param of an fs interface: the cache directory is local_cache.path of this file",
        )
    if params.has("handoff_socket"):
        raise refusal(
            params.key("handoff_socket"),
            "not a param of an fs interface: the process hands over on server.handoff_socket",
        )


def _entries(doc: TomlValue, server: Section) raises -> List[Tuple[String, Section]]:
    """Each entry's type and params, the file's first and `server.listen`
    after them."""
    var out = List[Tuple[String, Section]]()
    if doc.has("interface"):
        ref list = doc.get("interface")
        if list.kind() != TomlKind.ARRAY:
            raise refusal("interface", "not a value this key takes (it is not shown); expected a sequence")
        for i in range(len(list)):
            var at = String("interface[", i, "]")
            ref entry = list.at(i)
            if entry.kind() != TomlKind.TABLE:
                raise refusal(at, "not a value this key takes (it is not shown); expected struct InterfaceTable")
            for name in entry.keys():
                if name != "type" and name != "params":
                    raise refusal(at, String("unknown field `", name, "`, expected `type` or `params`"))
            var holder = Section(at, entry)
            var kind = holder.string("type")
            if not kind:
                raise needed(holder.key("type"))
            var params = holder.table_of("params")
            var section = params.value().copy() if params else Section.empty(holder.key("params"))
            for name in section.names():
                if not contains(params_keys(), name):
                    raise refusal(
                        section.place,
                        String("unknown field `", name, "`, expected one of ", one_of(params_keys())),
                    )
            out.append((kind.value(), section^))
    if server.has("listen"):
        # The entry `server.listen` stands for: its addresses are read from
        # the key itself (`read_interfaces`), and it has no other params.
        out.append((String("s3"), Section.empty(String("interface[", len(out), "].params"))))
    return out^


def read_interfaces(doc: TomlValue, server: Section, mut settings: Settings) raises -> Interfaces:
    """Reads the entries (and `server.listen`) of a cache node."""
    var found = Interfaces()
    var taken = List[Tuple[String, Int]]()
    var provider_given = String()
    var entries = _entries(doc, server)
    var file_entries = len(entries) - (1 if server.has("listen") else 0)
    for index in range(len(entries)):
        var kind = entries[index][0]
        ref params = entries[index][1]
        var at = String("interface[", index, "]")
        if kind == "trees":
            raise refusal(String(at, ".type"), TREES_REMOVED)
        if kind == "mount-provider":
            if found.provider:
                raise refusal(String(at, ".type"), "a second mount-provider interface: a node has one mount provider")
            provider_given = _provider(params, settings)
            found.provider_at = at
            found.provider = params.copy()
            continue
        if kind == "fs":
            if found.fs:
                raise refusal(String(at, ".type"), "a second fs interface: a node has one file system")
            _fs(params)
            found.fs_at = at
            found.fs = params.copy()
            continue
        if kind != "s3":
            raise refusal(
                String(at, ".type"),
                'not an interface type; the types are "s3", "oci", "mount-provider" and "fs"',
            )
        var listen: List[String]
        if index >= file_entries:
            listen = addresses_of(server, "listen")
            if len(listen) == 0:
                raise refusal(String(at, ".params.addresses"), "it needs at least one address")
        else:
            listen = _s3_listen(at, params)
        for address in listen:
            if _port_of(address) == "0":
                continue
            for seen in taken:
                if seen[0] == address:
                    if seen[1] == index:
                        raise refusal(String(at, ".params"), String("the address ", address, " is listed twice"))
                    raise refusal(
                        String(at, ".params"),
                        String("the address ", address, " is already used by interface[", seen[1], "]"),
                    )
            taken.append((address, index))
        _check_s3(params)
        found.s3.extend(listen^)
    if len(found.s3) == 0:
        raise refusal("interface", 'it needs at least one interface with type = "s3"')
    if found.provider and not found.fs:
        raise refusal(String(found.provider_at, ".type"), NO_FS)
    settings.put_list("interface.s3.addresses", found.s3)
    if found.provider:
        var fs_given = found.fs.value().string("mountpoint")
        var fs_mountpoint = fs_given.value() if fs_given else String(DEFAULT_MOUNTPOINT)
        if provider_given.byte_length() > 0 and provider_given != fs_mountpoint:
            raise refusal(
                String(found.provider_at, ".params.mountpoint"),
                String(
                    quoted(provider_given),
                    " is not the mountpoint of the fs interface, ",
                    found.fs_at,
                    ".params.mountpoint (",
                    quoted(fs_mountpoint),
                    "): the provider answers a source's directory under that mount; leave it out to take it",
                ),
            )
        settings.put("interface.mount_provider.mountpoint", fs_mountpoint)
    return found^
