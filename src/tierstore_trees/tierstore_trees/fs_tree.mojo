# =============================================================================
# fs_tree.mojo: a tree of the mount, for lookups (the Rust release's
# crates/tierstore/src/server/treefs/tree.rs, and `tree_of` and `image_of` of
# core/placed.rs).
#
# A tree is its entries in the order of their indices, the root being 0, and,
# for each directory, the indices of its children in name order. It is made
# from what the node's tree store gives the mount (tierstore_cache
# tree_mount.mojo): a tree of records flattened by the store, which is checked
# here (`tree_of_flat`), or the image of a version 2 tree list, read from the
# tree's `image` file and checked by komira's `ListImage` (`tree_of_image`),
# whose entries are numbered by their place in the list. Either way the tree
# keeps the mode of each entry as stored and the fs location it is shown at.
#
# Where the Mojo shape differs from the Rust one: an image is read into the
# entries of the tree once, where the Rust mount keeps the list mapped and
# reads it in place; the budget of the lists kept mapped
# (`fs.tree_list_ram_bytes`) is a later step.
# =============================================================================

from tierstore_cache import FlatKind, FlatTree
from tstr_codec import TreeDigest, TreeLimits
from tstree_codec import ImageKind, ListImage, NoSpans, TstreeError

comptime MOST_ENTRIES = 1 << 24
"""The most entries a tree of the mount may have: what the index of an inode
number counts."""


struct FsEntry(Copyable, Movable):
    """One entry of a tree of the mount."""

    var index: UInt32
    # The index of the directory that holds it; none for the root.
    var parent: Optional[UInt32]
    # Its name; empty for the root.
    var name: String
    var kind: FlatKind
    # The mode as stored.
    var mode: UInt16
    # A file's length; 0 otherwise.
    var size: UInt64
    # A file's SHA-256; zero otherwise.
    var sha256: TreeDigest
    # Whether a file's bytes are in a pack (`pack`, at `offset`); an empty
    # file has none.
    var has_source: Bool
    var pack: String
    var offset: UInt64
    # What a link says.
    var target: String

    def __init__(
        out self,
        index: UInt32,
        parent: Optional[UInt32],
        var name: String,
        kind: FlatKind,
        mode: UInt16,
        size: UInt64,
        sha256: TreeDigest,
        has_source: Bool,
        var pack: String,
        offset: UInt64,
        var target: String,
    ):
        self.index = index
        self.parent = parent
        self.name = name^
        self.kind = kind
        self.mode = mode
        self.size = size
        self.sha256 = sha256
        self.has_source = has_source
        self.pack = pack^
        self.offset = offset
        self.target = target^


struct FsTree(Movable):
    """The entries of one tree of the mount, and where it is shown."""

    var _entries: List[FsEntry]
    # `_starts[i] ..< _starts[i + 1]` is where the children of entry `i` are
    # in `_kids`.
    var _starts: List[UInt32]
    # The indices of the children of every entry, grouped by parent, each
    # group in the order of the tree (by name).
    var _kids: List[UInt32]
    # The fs location the tree is shown at: names joined by `/`.
    var _location: String

    def __init__(out self, var entries: List[FsEntry], var location: String):
        """The tree of `entries`, the root first and each entry after the
        directory that holds it, shown at `location`."""
        var count = len(entries)
        var starts = List[UInt32](length=count + 1, fill=UInt32(0))
        for i in range(count):
            if entries[i].parent:
                starts[Int(entries[i].parent.value()) + 1] += 1
        for i in range(1, count + 1):
            starts[i] += starts[i - 1]
        var next = starts.copy()
        var kids = List[UInt32](length=count - 1 if count > 0 else 0, fill=UInt32(0))
        for i in range(count):
            if entries[i].parent:
                var parent = Int(entries[i].parent.value())
                kids[Int(next[parent])] = entries[i].index
                next[parent] += 1
        self._entries = entries^
        self._starts = starts^
        self._kids = kids^
        self._location = location^

    def len(self) -> Int:
        """How many entries the tree has, the root included."""
        return len(self._entries)

    def location(self) -> String:
        """The fs location the tree is shown at."""
        return self._location.copy()

    def has(self, index: UInt32) -> Bool:
        """Whether the tree has an entry `index`."""
        return Int(index) < len(self._entries)

    def entry(self, index: UInt32) -> FsEntry:
        """The entry `index`, which the caller knows the tree has (`has`)."""
        return self._entries[Int(index)].copy()

    def kind(self, index: UInt32) -> FlatKind:
        """What the entry `index` is, which the tree has."""
        return self._entries[Int(index)].kind

    def child_count(self, dir: UInt32) -> Int:
        """How many children the entry `dir` has (none for a file or a
        link)."""
        return Int(self._starts[Int(dir) + 1] - self._starts[Int(dir)])

    def kid(self, dir: UInt32, at: Int) -> UInt32:
        """The index of the `at`-th child of `dir`, by name."""
        return self._kids[Int(self._starts[Int(dir)]) + at]

    def child(self, dir: UInt32, name: String) -> Optional[UInt32]:
        """The index of the child of `dir` called `name`: a binary search of
        its children, which are in name order."""
        var lo = Int(self._starts[Int(dir)])
        var hi = Int(self._starts[Int(dir) + 1])
        while lo < hi:
            var mid = (lo + hi) // 2
            var kid = self._kids[mid]
            ref here = self._entries[Int(kid)].name
            if here == name:
                return kid
            if here < name:
                lo = mid + 1
            else:
                hi = mid
        return None

    def links(self, dir: UInt32) -> UInt32:
        """The link count of the directory `dir`: 2 and its
        subdirectories."""
        var dirs = UInt32(0)
        for at in range(self.child_count(dir)):
            if self._entries[Int(self.kid(dir, at))].kind == FlatKind.DIR:
                dirs += 1
        return 2 + dirs


def _damaged(path: String, why: String) -> String:
    return String("the flattened tree at ", path, " is damaged: ", why)


def tree_of_flat(flat: FlatTree, path: String, most: Int = MOST_ENTRIES) raises -> FsTree:
    """The tree of the mount that `flat` is at its location `path`, with the
    stored modes (the Rust `tree_of`). Refused, `the flattened tree at <path>
    is damaged: <why>`, unless it has a root, at most `most` entries
    (`MOST_ENTRIES` but in a test), the root first, every other entry after
    the directory that holds it, and every file a pack of the list and a
    digest of sixty-four lower-case hex digits."""
    var count = len(flat.entries)
    if count > most:
        raise Error(_damaged(path, "too many entries"))
    if count == 0:
        raise Error(_damaged(path, "no root"))
    var entries = List[FsEntry](capacity=count)
    for i in range(count):
        var parent = flat.entries[i].parent
        var placed: Bool
        if i == 0:
            placed = not parent and flat.entries[i].kind == FlatKind.DIR
        elif parent and Int(parent.value()) < i:
            placed = entries[Int(parent.value())].kind == FlatKind.DIR
        else:
            placed = False
        if not placed:
            raise Error(_damaged(path, "an entry is not below a directory before it"))
        var kind = flat.entries[i].kind
        var sha256 = TreeDigest()
        var has_source = False
        var pack = String()
        var offset = UInt64(0)
        var size = UInt64(0)
        if kind == FlatKind.FILE:
            size = flat.entries[i].size
            if flat.entries[i].pack:
                var at = Int(flat.entries[i].pack.value())
                if at >= len(flat.packs):
                    raise Error(_damaged(path, "a pack"))
                has_source = True
                pack = flat.packs[at].copy()
                offset = flat.entries[i].offset
            try:
                sha256 = TreeDigest.from_hex(flat.entries[i].sha256)
            except:
                raise Error(_damaged(path, "a digest"))
        entries.append(
            FsEntry(
                UInt32(i),
                parent,
                flat.entries[i].name.copy(),
                kind,
                flat.entries[i].mode,
                size,
                sha256,
                has_source,
                pack^,
                offset,
                flat.entries[i].target.copy(),
            )
        )
    return FsTree(entries^, path)


def _image_entries(bytes: List[UInt8]) raises TstreeError -> List[FsEntry]:
    """The entries of the version 2 tree list `bytes`, by their place in the
    list, as `ListImage` reads them under the default limits (which bound
    their count below `MOST_ENTRIES`)."""
    var sink = NoSpans()
    var image = ListImage.open(Span(bytes), TreeLimits(), sink)
    var entries = List[FsEntry](capacity=image.len())
    for i in range(image.len()):
        var entry = image.entry(UInt32(i)).value().copy()
        var kind = FlatKind.DIR
        if entry.kind == ImageKind.FILE:
            kind = FlatKind.FILE
        elif entry.kind == ImageKind.SYMLINK:
            kind = FlatKind.SYMLINK
        var has_source = False
        var pack = String()
        var offset = UInt64(0)
        if entry.source:
            has_source = True
            pack = entry.source.value().key.copy()
            offset = entry.source.value().offset
        entries.append(
            FsEntry(
                UInt32(i),
                entry.parent,
                entry.name.copy(),
                kind,
                entry.mode,
                entry.size,
                entry.sha256,
                has_source,
                pack^,
                offset,
                entry.target.copy(),
            )
        )
    return entries^


def tree_of_image(bytes: List[UInt8], path: String) raises -> FsTree:
    """The tree of the mount that the version 2 tree list `bytes` is at its
    location `path`, each entry numbered by its place in the list. The list's
    shape is checked by `ListImage` (its digest was checked by the tree store
    when it took the image); a list that does not read is refused, `the image
    at <path>: <the reader's words>`."""
    try:
        return FsTree(_image_entries(bytes), path)
    except e:
        raise Error(String("the image at ", path, ": ", e.message))
