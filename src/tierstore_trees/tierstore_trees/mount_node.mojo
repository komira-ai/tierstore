# =============================================================================
# mount_node.mojo: what `tierstore mount` and `tierstore unmount` know before
# they ask the service anything (the Rust release's crates/tierstore/src/
# server/verbs/mount.rs: `Node`, `absolute`, `source_of`, `refusal`, `unfit`).
#
#   - `MountNode` (the Rust release's `Node`) is what the verbs read of the node file: the socket of its
#     `mount-provider` interface, `trees.ttl_max` (in milliseconds) and the
#     private folder of `[content_addressed]`. A file with no `mount-provider`
#     interface is refused (`no mount service: <file> has no mount-provider
#     interface, which a cache node that serves trees has`); one that cannot
#     be read is `<file>: cannot read: <why>`; the rest is the loader's
#     (src/tierstore_config) refusal, naming the key.
#   - `absolute` makes a path absolute without a look at the path itself,
#     which may be a mount whose file system does not answer: its parent with
#     its links resolved, then its name. `<path> names no directory` for a
#     path with no name (`/`, or one that ends in `..`).
#   - `source_of` is the source of an absolute path: the agent
#     `tierstore-mount`, the run `path.` and the first 32 hex digits of the
#     SHA-256 of the path's bytes, index 0, attempt 0. So `unmount` finds the
#     source of a path again with nothing kept on disk.
#   - `refusal` is what a person is told of a refusal of `Mount`: no tree
#     list is `no tree <id> in this store`, an expired tree is the provider's
#     words, any other `tree <id> is refused: <reason>`.
#   - `unfit` says why a path cannot be where a tree is shown in a way: a
#     bind needs a directory (not a link to one), a link a path where nothing
#     is, or a link, which the verb takes as a mount.
#
# Where it differs from the Rust release: the parent of a path is resolved by
# `lstat` and `readlink` one component at a time (at most 40 links, as the
# system allows), not by `canonicalize`; the system errors are komira's,
# written in the Rust release's words by `os_words` (`No such file or
# directory (os error 2)`) for the errors the verbs name; and an unreadable
# node file's `<why>` is Mojo's.
# =============================================================================

from std.collections import Optional
from std.pathlib import cwd

from libc.path_calls import FileKind, FileStat, lstat, readlink
from tierstore_config import HostFacts, RunFlags, Settings, load_config
from tstr_codec import TreeDigest

from .mount_system import Way
from .provider_error import NO_TREE_LIST
from .provider_wire import Source

comptime MOUNT = "mount"
"""The name of the verb that mounts a tree."""

comptime UNMOUNT = "unmount"
"""The name of the verb that unmounts it."""

comptime AGENT = "tierstore-mount"
"""The agent every source of the verbs names."""

comptime RUN_DIGITS = 32
"""The hex digits of the path's SHA-256 a source's run takes."""

comptime MAX_LINKS = 40
"""The links followed in resolving a path, as the system follows."""


struct MountNode(Copyable, Movable):
    """What the verbs read of the node file."""

    var socket: String
    """The socket of the `mount-provider` interface."""
    var ttl_max_ms: UInt64
    """`trees.ttl_max`, in milliseconds."""
    var folder: String
    """The private folder, `[content_addressed]`'s prefix (`cas/`)."""

    def __init__(out self, var socket: String, ttl_max_ms: UInt64, var folder: String):
        self.socket = socket^
        self.ttl_max_ms = ttl_max_ms
        self.folder = folder^

    def reference(self, id: String) -> String:
        """The ref of the tree `id`: `<folder>l/<id>`."""
        return String(self.folder, "l/", id)

    def digest_of(self, key: String) -> Optional[String]:
        """The id a ref `<folder>l/<id>` names, none for any other text."""
        var lists = String(self.folder, "l/")
        if not key.startswith(lists):
            return None
        try:
            return TreeDigest.from_hex(String(key[byte = lists.byte_length() :])).hex()
        except:
            return None


def no_provider(path: String) -> String:
    """The refusal of the node file at `path`, which has no mount service."""
    return String(
        "no mount service: ", path, " has no mount-provider interface, which a cache node that serves trees has"
    )


def node_of(path: String, settings: Settings) raises -> MountNode:
    """What the settings of the node file at `path` say; raises
    `no_provider` for a file with no `mount-provider` interface."""
    if not settings.has("interface.mount_provider.socket") or not settings.has("trees.ttl_max"):
        raise Error(no_provider(path))
    return MountNode(
        settings.text("interface.mount_provider.socket"),
        settings.number("trees.ttl_max"),
        settings.text("content_addressed.prefix"),
    )


def read_node(path: String, host: HostFacts) raises -> MountNode:
    """What the node file at `path` says, as `host` reads it."""
    try:
        with open(path, "r") as f:
            _ = f.read()
    except e:
        raise Error(String(path, ": cannot read: ", e))
    var loaded = load_config(path, host, RunFlags.none())
    return node_of(path, loaded.settings)


# ---- system errors in the Rust release's words ------------------------------


def _words_of(name: String, number: String) -> String:
    var words: String
    if name == "ENOENT":
        words = "No such file or directory"
    elif name == "EACCES":
        words = "Permission denied"
    elif name == "ENOTDIR":
        words = "Not a directory"
    elif name == "EEXIST":
        words = "File exists"
    elif name == "EIO":
        words = "Input/output error"
    elif name == "EPERM":
        words = "Operation not permitted"
    elif name == "EBUSY":
        words = "Device or resource busy"
    elif name == "EINVAL":
        words = "Invalid argument"
    elif name == "ELOOP":
        words = "Too many levels of symbolic links"
    elif name == "ENAMETOOLONG":
        words = "File name too long"
    elif name == "EROFS":
        words = "Read-only file system"
    else:
        words = name.copy()
    return String(words, " (os error ", number, ")")


def os_words(error: String) -> String:
    """A komira system error, `<call>: <NAME> (errno <N>)`, as the Rust
    release writes the same error, `<words> (os error <N>)`; any other text
    as it is."""
    var parts = error.split(": ")
    var last = String(parts[len(parts) - 1])
    var marker = last.find(" (errno ").or_else(-1)
    if marker <= 0 or not last.endswith(")"):
        return error
    var name = String(last[byte=0:marker])
    var number = String(last[byte = marker + 8 : last.byte_length() - 1])
    return _words_of(name, number)


# ---- paths and sources ------------------------------------------------------


def _components(path: String) -> List[String]:
    """The names of `path` in order, without the empty ones and the `.`."""
    var names = List[String]()
    for part in path.split("/"):
        if part.byte_length() != 0 and String(part) != ".":
            names.append(String(part))
    return names^


def _joined(names: List[String]) -> String:
    return String("/").join(names)


def _resolve(path: String) raises -> String:
    """The absolute `path` with its links resolved and its `..` applied; it
    must be there. Raises the system's words for the first fault."""
    var todo = List[String]()
    var names = _components(path)
    for i in range(len(names)):
        todo.append(names[len(names) - 1 - i])
    var done = List[String]()
    var links = 0
    while len(todo) > 0:
        var name = todo.pop()
        if name == "..":
            if len(done) > 0:
                _ = done.pop()
            continue
        var candidate = String("/", name) if len(done) == 0 else String("/", _joined(done), "/", name)
        var found = Optional[FileStat]()
        try:
            found = lstat(candidate)
        except e:
            raise Error(os_words(String(e)))
        if not found:
            raise Error(_words_of("ENOENT", "2"))
        var kind = found.value().kind
        if kind == FileKind.SYMLINK:
            links += 1
            if links > MAX_LINKS:
                raise Error(_words_of("ELOOP", "40"))
            var target: String
            try:
                target = readlink(candidate)
            except e:
                raise Error(os_words(String(e)))
            if target.startswith("/"):
                done = List[String]()
            var more = _components(target)
            for i in range(len(more)):
                todo.append(more[len(more) - 1 - i])
        elif kind == FileKind.DIRECTORY or len(todo) == 0:
            # Only the last name may be something else than a directory, as
            # `canonicalize` takes any file that is there.
            done.append(name)
        else:
            raise Error(_words_of("ENOTDIR", "20"))
    return String("/", _joined(done))


def absolute(path: String) raises -> String:
    """`path` made absolute without a look at the path itself: its parent
    with its links resolved, then its name; raises `<path> names no
    directory` for a path with no name, or `<path>: <why>` for a parent that
    cannot be resolved."""
    var names = _components(path)
    if len(names) == 0 or names[len(names) - 1] == "..":
        raise Error(String(path, " names no directory"))
    var name = names.pop()
    var parent = String("/") if path.startswith("/") else String(cwd())
    if len(names) > 0:
        parent = String(parent.copy(), "/", _joined(names))
    var resolved: String
    try:
        resolved = _resolve(parent)
    except e:
        raise Error(String(path, ": ", e))
    if resolved == "/":
        return String("/", name)
    return String(resolved, "/", name)


def source_of(path: String) -> Source:
    """The source of the absolute path `path`: the agent `AGENT`, the run
    `path.` and the first 32 hex digits of the SHA-256 of the path's bytes,
    index 0, attempt 0."""
    var digest = TreeDigest.of(path.as_bytes()).hex()
    return Source(String(AGENT), String("path.", digest[byte=0:RUN_DIGITS]), 0, 0)


def refusal(id: String, why: String) -> String:
    """What a person is told of the refusal `why` of the tree `id` by
    `Mount`."""
    if why.startswith(NO_TREE_LIST):
        return String("no tree ", id, " in this store")
    if why == String("tree ", id, " has expired"):
        return why.copy()
    return String("tree ", id, " is refused: ", why)


def unfit(way: Way, path: String) -> Optional[String]:
    """Why the absolute path `path` cannot be where a tree is shown in the
    way `way`, asking the service nothing: a bind needs a directory (not a
    link to one), a link a path where nothing is, or a link, which the verb
    takes as a mount and checks as one."""
    var found = Optional[FileStat]()
    try:
        found = lstat(path)
    except e:
        return Optional[String](String(path, ": ", os_words(String(e))))
    if way == Way.BIND:
        if not found:
            return Optional[String](String(path, " does not exist"))
        var kind = found.value().kind
        if kind == FileKind.DIRECTORY:
            return None
        if kind == FileKind.SYMLINK:
            return Optional[String](String(path, " is a link; name the directory it links to"))
        return Optional[String](String(path, " is not a directory"))
    if not found:
        return None
    if found.value().kind == FileKind.SYMLINK:
        return None
    return Optional[String](
        String(path, " exists; name a path where nothing is, which is made a link to the tree")
    )
