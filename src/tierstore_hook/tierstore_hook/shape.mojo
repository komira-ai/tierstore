# =============================================================================
# shape.mojo: what `prepare` reads of a node's configuration file to choose the
# way of an update: whether the node holds a mount (its `fs` interface and the
# three paths a successor must share with the instance that runs), whether it
# has a `mount-provider` interface, a cache, a named hand-over socket and a
# directory hot tier, and the image of its `[local_cache.volume]`.
#
# Ports `shape.rs` (`interface`, `has_provider`, `fs_interface`, `FsShape`),
# `systemd/prepare.rs` (`Shape` and `read_shape`, after the file was read) and
# the part of `config_volume.rs` (`volume_of`, `volume_in`) that finds the
# image of the volume, of the Rust release
# (crates/tierstore/src/server/).
#
# The file is read as TOML, not loaded: the hook does not resolve users or
# groups, nor look at the disk. A path a param leaves out is the default the
# loader gives it. A path param that is not a string is taken as it would read
# for the comparison: its own value, so two files that differ there differ.
# A value that is not a string is written as TOML writes it, except a float,
# which is written as Mojo writes a `Float64`.
# =============================================================================

from std.collections import Optional

from toml import TomlKind, TomlValue, parse_toml
from tierstore_config.units import holds, normalised, parse_size, quoted

from .plain import join_path
from .ports import DIR_TIER_KIND, HANDOFF_SOCKET_KEY, HOT_STORE_TABLE, LOCAL_CACHE_TABLE
from .report import Done, Reason

comptime FS_INTERFACE = "fs"
"""The `type` of the interface that serves the trees as a file system."""
comptime PROVIDER_INTERFACE = "mount-provider"
"""The `type` of the interface that answers a job agent's `Prepare` and `Mount`
with a directory under the mount."""
comptime DEFAULT_MOUNTPOINT = "/run/tierstore/fs"
"""The mount point of an `fs` interface that leaves `mountpoint` out."""
comptime DEFAULT_RUNTIME_DIR = "/run/tierstore-fs"
"""The runtime directory of an `fs` interface that leaves `runtime_dir` out."""
comptime DEFAULT_CONTROL_SOCKET = "control.sock"
"""The control socket, in the runtime directory, of an `fs` interface that
leaves `control_socket` out."""

comptime _IMAGE_BLOCK: UInt64 = 4096


@fieldwise_init
struct FsShape(Copyable, Equatable, Movable, Writable):
    """The paths of a file's `fs` interface that a successor shares with the
    instance it takes the mount from."""

    var mountpoint: String
    """`params.mountpoint`."""
    var control_socket: String
    """`params.control_socket`."""
    var runtime_dir: String
    """`params.runtime_dir`."""

    def moved(self, other: FsShape) -> List[String]:
        """The names of the paths that differ between `self` and `other`, in
        the order of the params. Paths are compared by component, as the Rust
        release's `PathBuf`s compare: `/run/x/`, `//run/x` and `/run/./x` are
        `/run/x`."""
        var moved = List[String]()
        if _path_key(self.mountpoint) != _path_key(other.mountpoint):
            moved.append("mountpoint")
        if _path_key(self.control_socket) != _path_key(other.control_socket):
            moved.append("control_socket")
        if _path_key(self.runtime_dir) != _path_key(other.runtime_dir):
            moved.append("runtime_dir")
        return moved^


@fieldwise_init
struct NodeShape(Copyable, Movable):
    """What `prepare` reads of the node's configuration to choose the way of
    an update."""

    var cache: Bool
    """The configuration has a `[local_cache]` table (a cache node, or a
    storage node with a cache)."""
    var socket_named: Bool
    """The configuration names `[server] handoff_socket`; if not, the
    release's default in the service's state directory is the socket."""
    var dir_hot: Bool
    """The hot tier is a directory (`[hot_store] kind = "dir"`), which two
    instances must not share: the update is a restart."""
    var fs: Bool
    """The configuration has an `fs` interface: the node holds a mount."""


def _parse(text: String) -> Optional[TomlValue]:
    """The document `text`, none when it is not TOML."""
    try:
        return Optional[TomlValue](parse_toml(text.as_bytes()))
    except:
        return None


def _get(table: TomlValue, key: String) -> Optional[TomlValue]:
    """The value of `key` of a table, none when the table has no such key."""
    if not table.has(key):
        return None
    try:
        return Optional[TomlValue](table.get(key).copy())
    except:
        return None


def _text_of(value: TomlValue) -> Optional[String]:
    """The text of a string value, none for any other kind."""
    if value.kind() != TomlKind.STRING:
        return None
    try:
        return Optional[String](value.as_string())
    except:
        return None


def _is_table(value: Optional[TomlValue]) -> Bool:
    """Whether `value` is there and is a table."""
    return Bool(value) and value.value().kind() == TomlKind.TABLE


def _display(value: TomlValue, nested: Bool) raises -> String:
    """A value as TOML writes it inline: a string as itself at the top, quoted
    inside an array or a table."""
    var kind = value.kind()
    if kind == TomlKind.STRING:
        var text = value.as_string()
        return quoted(text) if nested else text
    if kind == TomlKind.INTEGER:
        return String(value.as_int())
    if kind == TomlKind.FLOAT:
        return String(value.as_float())
    if kind == TomlKind.BOOLEAN:
        return String("true") if value.as_bool() else String("false")
    if kind.is_datetime():
        return String(value.as_datetime())
    var out = String()
    if kind == TomlKind.ARRAY:
        out += "["
        for i in range(len(value)):
            if i > 0:
                out += ", "
            out += _display(value.at(i), True)
        return out + "]"
    var keys = value.keys()
    if len(keys) == 0:
        return String("{}")
    out += "{ "
    for i in range(len(keys)):
        if i > 0:
            out += ", "
        out += String(keys[i], " = ", _display(value.get(keys[i]), True))
    return out + " }"


def _shown(value: TomlValue) -> String:
    """A value as the file reads for a path: a string as itself, anything else
    as TOML writes it."""
    try:
        return _display(value, False)
    except:
        return String()


def _interface(text: String, kind: String) -> Optional[TomlValue]:
    """The first interface of type `kind` of the file whose text is `text`:
    none for a file with none, and for a text that is not TOML."""
    var doc = _parse(text)
    if not doc:
        return None
    var interfaces = _get(doc.value(), "interface")
    if not interfaces or interfaces.value().kind() != TomlKind.ARRAY:
        return None
    ref items = interfaces.value()
    for i in range(len(items)):
        try:
            var entry = items.at(i).copy()
            if entry.kind() != TomlKind.TABLE:
                continue
            var named = _get(entry, "type")
            if named:
                var word = _text_of(named.value())
                if word and word.value() == kind:
                    return Optional[TomlValue](entry^)
        except:
            continue
    return None


def has_provider(text: String) -> Bool:
    """Whether the file whose text is `text` has a `mount-provider` interface.
    A text that is not TOML has none."""
    return Bool(_interface(text, PROVIDER_INTERFACE))


def fs_interface(text: String) -> Optional[FsShape]:
    """The `fs` interface of the file whose text is `text`: none for a file
    with none, and for a text that is not TOML (the release's check of the
    file refuses that)."""
    var entry = _interface(text, FS_INTERFACE)
    if not entry:
        return None
    var params = _get(entry.value(), "params")
    var runtime_dir = String(DEFAULT_RUNTIME_DIR)
    var mountpoint = String(DEFAULT_MOUNTPOINT)
    var control_socket = Optional[String](None)
    if _is_table(params):
        var given = _get(params.value(), "runtime_dir")
        if given:
            runtime_dir = _shown(given.value())
        given = _get(params.value(), "mountpoint")
        if given:
            mountpoint = _shown(given.value())
        given = _get(params.value(), "control_socket")
        if given:
            control_socket = _shown(given.value())
    var socket = control_socket.value() if control_socket else join_path(runtime_dir, DEFAULT_CONTROL_SOCKET)
    return FsShape(mountpoint=mountpoint, control_socket=socket, runtime_dir=runtime_dir)


def node_shape(path: String, text: String) raises Done -> NodeShape:
    """What `prepare` reads of the node's configuration, the text of the file
    at `path`. A text that is not TOML, and a `handoff_socket` that is an empty
    string or no string (when the hot tier is not a directory), are refused
    with `HANDOFF_NOT_CONFIGURED`; a `handoff_socket` that is left out is the
    release's default."""
    var doc: TomlValue
    try:
        doc = parse_toml(text.as_bytes())
    except e:
        raise Done.fail(Reason.HANDOFF_NOT_CONFIGURED, String(path, " is not TOML: ", String(e)))
    var dir_hot = False
    var hot = _get(doc, HOT_STORE_TABLE)
    if _is_table(hot):
        var kind = _get(hot.value(), "kind")
        if kind:
            var word = _text_of(kind.value())
            dir_hot = Bool(word) and word.value() == DIR_TIER_KIND
    var socket = Optional[TomlValue](None)
    var server = _get(doc, "server")
    if _is_table(server):
        socket = _get(server.value(), HANDOFF_SOCKET_KEY)
    if not dir_hot and socket:
        var named = _text_of(socket.value())
        if not named or named.value().byte_length() == 0:
            raise Done.fail(
                Reason.HANDOFF_NOT_CONFIGURED,
                String(
                    path,
                    " has an empty or non-string [server] ",
                    HANDOFF_SOCKET_KEY,
                    ": give the path of the socket, or leave the key out for the default in the service's state"
                    " directory",
                ),
            )
    return NodeShape(
        cache=doc.has(LOCAL_CACHE_TABLE),
        socket_named=Bool(socket),
        dir_hot=dir_hot,
        fs=Bool(fs_interface(text)),
    )


def _components(path: String) -> String:
    """The names of `path`: no empty name and no `.`, each after one `/`, and
    `/` when there is none. It does not say whether `path` is rooted;
    `_path_key` adds that."""
    var out = String()
    for part in path.split("/"):
        var name = String(part)
        if name.byte_length() == 0 or name == ".":
            continue
        out += "/" + name
    if out.byte_length() == 0:
        return String("/")
    return out


def _path_key(path: String) -> String:
    """`path` in a form two paths share when Rust's `Path` equality takes them
    for one: its components (`_components`), after `:` for a relative path and
    `.:` for one that starts with a `.` component, so that `/a`, `a` and `./a`
    stay three paths."""
    if path.startswith("/"):
        return _components(path)
    if path == "." or path.startswith("./"):
        return String(".:", _components(path))
    return String(":", _components(path))


def _plain(path: String) -> Optional[String]:
    """`path` when it is absolute, has no `.` or `..` and is not `/`."""
    var clean = normalised(path)
    if not clean:
        return None
    if clean.value() != _components(path) or clean.value() == "/":
        return None
    return clean


def _size_of(value: TomlValue) -> Optional[UInt64]:
    """A size of the file: a whole number of bytes, or a string such as
    `"500GiB"`."""
    try:
        if value.kind() == TomlKind.INTEGER:
            var bytes = value.as_int()
            if bytes < 0:
                return None
            return UInt64(bytes)
        if value.kind() == TomlKind.STRING:
            return parse_size(value.as_string())
    except:
        pass
    return None


def volume_image(text: String) -> Optional[String]:
    """The image path of `[local_cache.volume]` when the file is TOML and the
    table holds to the rules of the release's `volume_of`: `mount` needed,
    plain and not `/`; `local_cache.path` below it; `image` plain and not the
    mount, inside it or around it; `size` needed with `image`, above 0 and a
    whole number of 4096 bytes. None otherwise: no table, no image, not TOML,
    or a rule broken."""
    var doc = _parse(text)
    if not doc:
        return None
    var cache = _get(doc.value(), "local_cache")
    if not _is_table(cache):
        return None
    var table = _get(cache.value(), "volume")
    if not _is_table(table):
        return None
    var cache_path = _get(cache.value(), "path")
    var cache_text = _text_of(cache_path.value()) if cache_path else Optional[String](None)
    if not cache_text:
        return None
    var mount_value = _get(table.value(), "mount")
    var image_value = _get(table.value(), "image")
    var size_value = _get(table.value(), "size")
    var mount_text = _text_of(mount_value.value()) if mount_value else Optional[String](None)
    var image_text = _text_of(image_value.value()) if image_value else Optional[String](None)
    # A key of the wrong type is a table that does not read.
    if (Bool(mount_value) and not mount_text) or (Bool(image_value) and not image_text):
        return None
    var size = Optional[UInt64](None)
    if size_value:
        size = _size_of(size_value.value())
        if not size:
            return None
    if not mount_text:
        return None
    var mount = _plain(mount_text.value())
    if not mount:
        return None
    var below = normalised(cache_text.value())
    if not below or not holds(mount.value(), below.value()) or below.value() == mount.value():
        return None
    if not image_text:
        return None
    var image = _plain(image_text.value())
    if not image:
        return None
    if holds(mount.value(), image.value()) or holds(image.value(), mount.value()):
        return None
    if not size or size.value() == 0 or size.value() % _IMAGE_BLOCK != 0:
        return None
    return image
