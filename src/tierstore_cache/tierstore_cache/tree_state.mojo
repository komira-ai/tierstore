# =============================================================================
# tree_state.mojo: what the tree store holds in memory, and the file
# operations it does on the cache directory (the Rust release's
# crates/tierstore/src/server/local_cache/trees/{config,state}.rs).
#
# The state is the trees the directory holds, the placements, and the table of
# their locations (tree_location.mojo). It is shared by the module that reads
# the directory back (tree_start.mojo) and the one that makes trees
# (tree_store.mojo), which is why it is a module of its own.
#
# Where the Mojo shape differs from the Rust state:
#
#   - There is no clock: every call that depends on the time is given it.
#   - A placement is held by its lease alone: attachments, reads, releases and
#     the account of the placements in a resource manager are later steps.
#   - A tree keeps what a later read of it needs (its closure, whether it is
#     an image, whether it is ready), not its records or sources: the files of
#     a tree are read from its directory when something asks for them.
#   - The table of locations has a fixed capacity (`TreesConfig.max_locations`),
#     where the Rust table grows without bound.
# =============================================================================

from std.os import makedirs

from libc.at_calls import at_cwd, unlinkat
from libc.dir_walk import list_dir
from libc.path_calls import FileKind, lstat
from libc.posix_io import RawWriteFd
from tstr_codec import TreeDigest

from .tree_location import Location, LocationTable, PlacementId

comptime HOUR_MS: UInt64 = 3_600_000
"""One hour, in milliseconds."""


struct TreesConfig(Copyable, Movable):
    """The settings of a `TreeStore` (the keys of `[trees]` the store itself
    holds a request to, with their defaults in the Rust release)."""

    # Whether the node makes trees. Off, nothing is read and nothing placed.
    var enabled: Bool
    # How long a placement lasts after its last create when the request gives
    # no ttl, in milliseconds.
    var ttl_ms: UInt64
    # The longest ttl taken, in milliseconds: a longer one is taken as this.
    var ttl_max_ms: UInt64
    # The most bytes of files of one tree.
    var max_bytes: UInt64
    # The most placements alive at once.
    var max_placements: Int
    # The key prefix of a whole object of the content-addressed folder: a file
    # of a tree with no source of its own is fetched from
    # `<objects_prefix><sha256 hex>` (the `<prefix>l/` of `cas/`).
    var objects_prefix: String
    # The most locations the table holds in all (its capacity is fixed when the
    # store opens).
    var max_locations: Int

    def __init__(
        out self,
        enabled: Bool = True,
        ttl_ms: UInt64 = 4 * HOUR_MS,
        ttl_max_ms: UInt64 = 24 * HOUR_MS,
        max_bytes: UInt64 = UInt64(32) << 30,
        max_placements: Int = 1024,
        objects_prefix: String = "cas/l/",
        max_locations: Int = 16384,
    ):
        self.enabled = enabled
        self.ttl_ms = ttl_ms
        self.ttl_max_ms = ttl_max_ms
        self.max_bytes = max_bytes
        self.max_placements = max_placements
        self.objects_prefix = objects_prefix
        self.max_locations = max_locations


trait SpanCheck:
    """What a start asks of the cache about a tree that was marked ready: does
    it still hold a range of an object. The cache that serves spans comes with
    a later step; a test gives a fake."""

    def holds_span(self, key: String, offset: UInt64, size: UInt64) -> Bool:
        """Whether the cache holds the `size` bytes of the object `key` from
        `offset`."""
        ...


@fieldwise_init
struct Dropped(Copyable, Movable, Writable):
    """Something a read of the directory dropped, and why. A caller logs it
    as `write_to` words it, which is the Rust release's warning."""

    # The name of the tree's directory, or of the placement's file.
    var name: String
    # The reason, word for word the Rust release's.
    var why: String
    # Whether `name` is a placement's (else a tree's).
    var placement: Bool

    def write_to[W: Writer](self, mut writer: W):
        """`tierstore: trees: <name> is dropped: <why>` (`placement <name>`
        for a placement)."""
        if self.placement:
            writer.write("tierstore: trees: placement ", self.name, " is dropped: ", self.why)
        else:
            writer.write("tierstore: trees: ", self.name, " is dropped: ", self.why)


@fieldwise_init
struct TreeInfo(Copyable, Movable):
    """A tree the node holds."""

    # The digest of the tree: its root record's, or for an image the SHA-256
    # of the image.
    var root: TreeDigest
    # This tree and every tree below it by digest, this one first.
    var closure: List[TreeDigest]
    # Whether the tree is an image (a version 2 tree list), which has no
    # records and holds no tree by digest.
    var is_image: Bool
    # Whether every range of the tree was in the cache when it was last said.
    var ready: Bool


struct Placement(Copyable, Movable):
    """A tree at a set of locations."""

    var id: PlacementId
    var tree: TreeDigest
    var locations: List[Location]
    # When the placement was first made, in milliseconds since the Unix epoch.
    var created_ms: UInt64
    # When the lease ends.
    var expires_ms: UInt64

    def __init__(
        out self,
        var id: PlacementId,
        tree: TreeDigest,
        var locations: List[Location],
        created_ms: UInt64,
        expires_ms: UInt64,
    ):
        self.id = id^
        self.tree = tree
        self.locations = locations^
        self.created_ms = created_ms
        self.expires_ms = expires_ms


struct State(Movable):
    """The trees, the placements and the table of their locations."""

    # Whether the files of the directory are this store's to change.
    var owned: Bool
    var trees: List[TreeInfo]
    var placements: List[Placement]
    var table: LocationTable
    # What the read of the directory dropped.
    var dropped: List[Dropped]

    def __init__(out self, owned: Bool, max_locations: Int) raises:
        self.owned = owned
        self.trees = List[TreeInfo]()
        self.placements = List[Placement]()
        self.table = LocationTable(max_locations)
        self.dropped = List[Dropped]()

    def tree_at(self, hex: String) -> Int:
        """The position of the tree named `hex`, or -1."""
        for i in range(len(self.trees)):
            if self.trees[i].root.hex() == hex:
                return i
        return -1

    def placement_at(self, id: PlacementId) -> Int:
        """The position of the placement `id`, or -1."""
        for i in range(len(self.placements)):
            if self.placements[i].id == id:
                return i
        return -1


def digest_of_hex(text: String) -> Optional[TreeDigest]:
    """The digest `text` spells (exactly 64 lower-case hex digits), or none."""
    try:
        return TreeDigest.from_hex(text)
    except:
        return None


def sort_strings(mut items: List[String]):
    """Sorts `items` ascending, bytewise (insertion sort: the lists are the
    children of one tree)."""
    for i in range(1, len(items)):
        var j = i
        while j > 0 and items[j] < items[j - 1]:
            var a = items[j].copy()
            var b = items[j - 1].copy()
            items[j] = b^
            items[j - 1] = a^
            j -= 1


# ---- the file operations ----------------------------------------------------


def path_exists(path: String) -> Bool:
    """Whether `path` is there (a symbolic link is not followed)."""
    try:
        return Bool(lstat(path))
    except:
        return False


def is_directory(path: String) -> Bool:
    """Whether `path` is a directory."""
    try:
        var found = lstat(path)
        if not found:
            return False
        return found.value().kind == FileKind.DIRECTORY
    except:
        return False


def read_file(path: String) raises -> List[UInt8]:
    """The whole content of `path`; raises with the system's text when it
    cannot be read (a missing file included)."""
    var bytes = List[UInt8]()
    with open(path, "r") as file:
        bytes = file.read_bytes()
    return bytes^


def write_file(path: String, bytes: Span[UInt8, _]) raises:
    """Writes `bytes` to `path`, making it or replacing its content."""
    var fd = RawWriteFd.open_truncate(path)
    fd.write_bytes(bytes)
    fd.close()


def make_directory(path: String) raises:
    """Makes `path` and the directories above it that are not there."""
    makedirs(path, exist_ok=True)


def names_in(dir: String) raises -> List[String]:
    """The names in the directory `dir`, ascending bytewise: none if it is not
    there or is not a directory. Raises `TreeStoreError: ...` when it is a
    directory that cannot be listed whole (komira's `list_dir` refuses a
    directory with a name that is not UTF-8), so that a start drops nothing
    it did not read."""
    var out = List[String]()
    var found = lstat(dir)
    if not found or found.value().kind != FileKind.DIRECTORY:
        return out^
    try:
        var entries = list_dir(dir)
        for i in range(len(entries)):
            out.append(entries[i].path.copy())
    except e:
        raise Error(String("TreeStoreError: ", dir, ": ", String(e)))
    return out^


def _unlink(path: String, directory: Bool) raises:
    try:
        unlinkat(at_cwd(), path, directory)
    except e:
        raise Error(String(e))


def _remove_below(path: String) raises:
    var found = lstat(path)
    if not found:
        raise Error(String(path, ": it is not there"))
    if found.value().kind == FileKind.DIRECTORY:
        var entries = list_dir(path)
        for i in range(len(entries)):
            _remove_below(String(path, "/", entries[i].path))
        _unlink(path, True)
    else:
        _unlink(path, False)


def remove_path(path: String) -> Optional[String]:
    """Removes the file or the directory (with all it holds) at `path`; the
    reason if it could not be, none if it was."""
    try:
        _remove_below(path)
    except e:
        return String(e)
    return None
