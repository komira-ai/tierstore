# =============================================================================
# tree_mount.mojo: what the tree store answers the mount of the node (the
# Rust release's crates/tierstore/src/server/local_cache/trees/flat.rs and the
# part of read.rs the mount reads through): where a path under the mount is
# among the placements (`MountPlace`), and the tree of a placement whole
# (`MountTree`): an image is named by its digest, and the mount reads the
# image file itself; a tree of records is flattened here.
#
# The mount numbers the entries of a tree by their place in the tree as it is
# given, the root being 0, so the number of an entry is a function of the tree
# alone. A tree of records is flattened depth first, in name order: a
# directory's entry is followed at once by everything below it, before its
# next sibling, and a directory a tree holds twice by one digest is listed at
# each place. Each file says where its bytes are: a pack, by its place in the
# list of packs (each key once, in the order first met), and the offset of the
# file in it; an empty file names no pack.
#
# The records and sources are read from the tree's directory when the tree is
# flattened, as the Rust store reads each record from its records file: a file
# damaged since the start makes the flatten fail, and a file put right makes it
# work again.
#
# Where the Mojo shape differs from the Rust one: a placement is held by its
# lease alone (the holds of the mount's lookups and of runs are later steps),
# so "alive" is "its lease has not ended" for both the place of a path and the
# tree of a placement.
# =============================================================================

from std.collections import Dict

from tstr_codec import ChildKind, FolderChild, FolderRecord, TreeDigest

from .tree_files import RECORDS, SOURCES, Placed, Sources, parse_records, tree_dir
from .tree_location import PlacementId
from .tree_state import read_file

comptime MAX_FLAT_ENTRIES = 1 << 24
"""The most entries a flattened tree may have, its root included: what the
24 bits of the index of an inode number count."""

comptime LINK_MODE: UInt16 = 0o777
"""The mode of every symbolic link of a tree."""


# ---- where a path of the mount is --------------------------------------------


struct MountPlace(Copyable, Movable, Writable):
    """Where a path under the mount is among the placements of the node: the
    fs location of a placement (`id`), a directory above one (`above`), or
    nothing (neither)."""

    # The placement whose fs location the path is, if it is one.
    var id: Optional[PlacementId]
    # Whether the path is a directory above the fs location of a placement.
    var above: Bool

    def __init__(out self, var id: Optional[PlacementId], above: Bool):
        self.id = id^
        self.above = above

    @staticmethod
    def placement(var id: PlacementId) -> MountPlace:
        """The fs location of the placement `id`."""
        return MountPlace(Optional(id^), False)

    @staticmethod
    def dir() -> MountPlace:
        """A directory above a location."""
        return MountPlace(None, True)

    @staticmethod
    def nothing() -> MountPlace:
        """Nothing is there."""
        return MountPlace(None, False)

    def write_to[W: Writer](self, mut writer: W):
        """`placement <id>`, `above` or `nothing`."""
        if self.id:
            writer.write("placement ", self.id.value())
        elif self.above:
            writer.write("above")
        else:
            writer.write("nothing")


# ---- why a tree was not given ------------------------------------------------


@fieldwise_init
struct MountErrorKind(Equatable, ImplicitlyCopyable, Movable, Writable):
    """Which refusal a `MountError` is."""

    var _value: Int

    comptime NO_PLACEMENT = MountErrorKind(0)
    """The placement is not alive, or has no fs location."""
    comptime DAMAGED = MountErrorKind(1)
    """The tree's files do not read."""
    comptime TOO_LARGE = MountErrorKind(2)
    """The tree has more entries than the mount numbers."""

    def __eq__(self, other: MountErrorKind) -> Bool:
        return self._value == other._value

    def __ne__(self, other: MountErrorKind) -> Bool:
        return self._value != other._value

    def write_to[W: Writer](self, mut writer: W):
        """The word the mount is told (the Rust `unread`): `none`, `damaged`
        or `too large`."""
        if self._value == 0:
            writer.write("none")
        elif self._value == 1:
            writer.write("damaged")
        else:
            writer.write("too large")


struct MountError(Copyable, Movable, Writable):
    """Why the tree of a placement was not given: its kind, and the Rust
    release's text (`no such placement`, `the tree's files are damaged:
    <why>`, `the tree has more than 16777216 entries`), which it writes."""

    var kind: MountErrorKind
    var message: String

    def __init__(out self, kind: MountErrorKind, var message: String):
        self.kind = kind
        self.message = message^

    @staticmethod
    def no_placement() -> MountError:
        return MountError(MountErrorKind.NO_PLACEMENT, "no such placement")

    @staticmethod
    def damaged(why: String) -> MountError:
        return MountError(MountErrorKind.DAMAGED, String("the tree's files are damaged: ", why))

    @staticmethod
    def too_large(most: Int = MAX_FLAT_ENTRIES) -> MountError:
        return MountError(MountErrorKind.TOO_LARGE, String("the tree has more than ", most, " entries"))

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.message)


# ---- a flattened tree --------------------------------------------------------


@fieldwise_init
struct FlatKind(Equatable, ImplicitlyCopyable, Movable, Writable):
    """What an entry of a flattened tree is."""

    var _value: UInt8

    comptime DIR = FlatKind(0)
    comptime FILE = FlatKind(1)
    comptime SYMLINK = FlatKind(2)

    def __eq__(self, other: FlatKind) -> Bool:
        return self._value == other._value

    def __ne__(self, other: FlatKind) -> Bool:
        return self._value != other._value

    def write_to[W: Writer](self, mut writer: W):
        if self._value == 0:
            writer.write("dir")
        elif self._value == 1:
            writer.write("file")
        else:
            writer.write("symlink")


struct FlatEntry(Copyable, Movable):
    """One entry of a `FlatTree` (the Rust `FlatEntry`)."""

    # The index of the directory that holds it; none for the root.
    var parent: Optional[UInt32]
    # Its name in that directory; empty for the root.
    var name: String
    # Its mode as stored: a file keeps its set-id bits, a link is 0o777.
    var mode: UInt16
    var kind: FlatKind
    # A file's length; 0 for a directory or a link.
    var size: UInt64
    # A file's SHA-256, sixty-four lower-case hex digits; empty otherwise.
    var sha256: String
    # The place in `FlatTree.packs` of the pack a file's bytes are in; none
    # for an empty file, a directory or a link.
    var pack: Optional[UInt32]
    # The offset of a file's bytes in its pack.
    var offset: UInt64
    # What a link says; empty otherwise.
    var target: String

    def __init__(
        out self,
        parent: Optional[UInt32],
        var name: String,
        mode: UInt16,
        kind: FlatKind,
        size: UInt64 = 0,
        var sha256: String = String(),
        pack: Optional[UInt32] = None,
        offset: UInt64 = 0,
        var target: String = String(),
    ):
        self.parent = parent
        self.name = name^
        self.mode = mode
        self.kind = kind
        self.size = size
        self.sha256 = sha256^
        self.pack = pack
        self.offset = offset
        self.target = target^


struct FlatTree(Copyable, Movable):
    """A placement's tree of records, flattened for the mount (the Rust
    `FlatTree`)."""

    # The fs locations of the placement, in the order of the placement: names
    # joined by `/`.
    var paths: List[String]
    # The keys of the packs the files are in: a file names its pack by its
    # place here.
    var packs: List[String]
    # Every entry: the root first, a directory before what it holds, the
    # children of a directory in name order.
    var entries: List[FlatEntry]

    def __init__(out self, var paths: List[String], var packs: List[String], var entries: List[FlatEntry]):
        self.paths = paths^
        self.packs = packs^
        self.entries = entries^


struct MountTree(Movable):
    """Where the mount reads the tree of a placement from: the image of a
    tree, whose file `image_path(root, image)` the mount reads, or a tree of
    records flattened (`flat`). `paths` are the placement's fs locations
    either way."""

    var paths: List[String]
    # The digest of the tree, if it is an image.
    var image: Optional[TreeDigest]
    # The flattened tree, if it is a tree of records.
    var flat: Optional[FlatTree]

    def __init__(out self, var paths: List[String], image: Optional[TreeDigest], var flat: Optional[FlatTree]):
        self.paths = paths^
        self.image = image
        self.flat = flat^


# ---- flattening ----------------------------------------------------------------


struct _TreeFiles(Movable):
    """The records and sources of one tree of a closure, read when first
    asked for."""

    var tree: TreeDigest
    var records_read: Bool
    var records: List[UInt8]
    var index: List[Placed]
    # The place in `index` of each record, by the hex of its digest.
    var at: Dict[String, Int]
    var records_failed: String
    var sources_read: Bool
    var sources: Sources
    var sources_failed: String

    def __init__(out self, tree: TreeDigest):
        self.tree = tree
        self.records_read = False
        self.records = List[UInt8]()
        self.index = List[Placed]()
        self.at = Dict[String, Int]()
        self.records_failed = String()
        self.sources_read = False
        self.sources = Sources()
        self.sources_failed = String()


struct _Packs(Movable):
    """The packs met so far, each once, in the order first met."""

    var keys: List[String]
    var _places: Dict[String, UInt32]

    def __init__(out self):
        self.keys = List[String]()
        self._places = Dict[String, UInt32]()

    def place(mut self, key: String) -> UInt32:
        """The place of `key` among the packs, added if it is new."""
        var known = self._places.get(key)
        if known:
            return known.value()
        var place = UInt32(len(self.keys))
        self.keys.append(key)
        self._places[key] = place
        return place


struct _Frame(Copyable, Movable):
    """A directory being listed: its children, the next to list, and its
    index."""

    var children: List[FolderChild]
    var next: Int
    var dir: UInt32

    def __init__(out self, var children: List[FolderChild], dir: UInt32):
        self.children = children^
        self.next = 0
        self.dir = dir


def _read_records(root: String, mut files: _TreeFiles):
    """Reads the records file of `files.tree` once; a failure is kept, with
    its words."""
    if files.records_read:
        return
    files.records_read = True
    try:
        files.records = read_file(String(tree_dir(root, files.tree), "/", RECORDS))
    except e:
        files.records_failed = String(e)
        return
    try:
        files.index = parse_records(Span(files.records))
    except e:
        files.records_failed = e.reason
        return
    for i in range(len(files.index)):
        # The first line of a digest is its record, as a scan in order finds it.
        var hex = files.index[i].digest.hex()
        if hex not in files.at:
            files.at[hex] = i


def _read_sources(root: String, mut files: _TreeFiles):
    """Reads the sources file of `files.tree` once; a failure is kept, with
    its words."""
    if files.sources_read:
        return
    files.sources_read = True
    var bytes: List[UInt8]
    try:
        bytes = read_file(String(tree_dir(root, files.tree), "/", SOURCES))
    except e:
        files.sources_failed = String(e)
        return
    try:
        files.sources = Sources.parse(Span(bytes))
    except e:
        files.sources_failed = e.reason


def _record(root: String, mut closure: List[_TreeFiles], digest: TreeDigest) raises MountError -> FolderRecord:
    """The record `digest`, from the first tree of the closure that holds it
    (the Rust `record`): `record <digest> is missing` if none does, `record
    <digest>: <why>` if it does not read."""
    for i in range(len(closure)):
        _read_records(root, closure[i])
        if closure[i].records_failed:
            raise MountError.damaged(String("record ", digest.hex(), ": ", closure[i].records_failed))
        var found = closure[i].at.get(digest.hex())
        if found:
            var place = closure[i].index[found.value()].place
            var start = Int(place.offset)
            var end = start + Int(place.len)
            try:
                return FolderRecord.decode(Span(closure[i].records)[start:end])
            except e:
                raise MountError.damaged(String("record ", digest.hex(), ": ", e.message))
    raise MountError.damaged(String("record ", digest.hex(), " is missing"))


def _span(root: String, mut closure: List[_TreeFiles], sha256: TreeDigest) raises MountError -> Tuple[String, UInt64]:
    """The pack and offset of the file `sha256`, from the first tree of the
    closure whose sources have it: `no source for <sha256>` if none does."""
    for i in range(len(closure)):
        _read_sources(root, closure[i])
        if closure[i].sources_failed:
            raise MountError.damaged(
                String("the sources of ", closure[i].tree.hex(), ": ", closure[i].sources_failed)
            )
        var found = closure[i].sources.get(sha256)
        if found:
            var source = found.value()
            var pack = Int(source.pack)
            if pack >= len(closure[i].sources.packs):
                raise MountError.damaged(String("no source for ", sha256.hex()))
            return (closure[i].sources.packs[pack].copy(), source.offset)
    raise MountError.damaged(String("no source for ", sha256.hex()))


def flatten(
    root: String, tree: TreeDigest, closure: List[TreeDigest], var paths: List[String], most: Int = MAX_FLAT_ENTRIES
) raises MountError -> FlatTree:
    """The tree of records `tree`, whose closure (this tree first) is
    `closure`, flattened for the mount at `paths`: depth first, in name
    order, with the packs of its files (the Rust `flatten`). Raises `DAMAGED`
    for a record or source that is missing or does not read, and `TOO_LARGE`
    past `most` entries (`MAX_FLAT_ENTRIES` but in a test)."""
    var trees = List[_TreeFiles]()
    for i in range(len(closure)):
        trees.append(_TreeFiles(closure[i]))
    var packs = _Packs()
    var entries = List[FlatEntry]()
    var top = _record(root, trees, tree)
    entries.append(FlatEntry(None, String(), top.mode(), FlatKind.DIR))
    var stack = List[_Frame]()
    stack.append(_Frame(top.children(), 0))
    while len(stack) > 0:
        var at = len(stack) - 1
        if stack[at].next >= len(stack[at].children):
            _ = stack.pop()
            continue
        var child = stack[at].children[stack[at].next].copy()
        stack[at].next += 1
        if len(entries) >= most:
            raise MountError.too_large(most)
        var parent = Optional(stack[at].dir)
        if child.kind == ChildKind.DIR:
            var record = _record(root, trees, child.digest)
            var index = UInt32(len(entries))
            entries.append(FlatEntry(parent, child.name.copy(), record.mode(), FlatKind.DIR))
            stack.append(_Frame(record.children(), index))
        elif child.kind == ChildKind.FILE:
            var pack = Optional[UInt32](None)
            var offset = UInt64(0)
            if child.size > 0:
                var span = _span(root, trees, child.digest)
                pack = Optional(packs.place(span[0]))
                offset = span[1]
            entries.append(
                FlatEntry(
                    parent,
                    child.name.copy(),
                    child.mode,
                    FlatKind.FILE,
                    size=child.size,
                    sha256=child.digest.hex(),
                    pack=pack,
                    offset=offset,
                )
            )
        else:
            entries.append(
                FlatEntry(parent, child.name.copy(), LINK_MODE, FlatKind.SYMLINK, target=child.target.copy())
            )
    return FlatTree(paths^, packs.keys.copy(), entries^)
