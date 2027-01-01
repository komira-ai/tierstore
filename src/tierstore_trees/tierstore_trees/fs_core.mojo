# =============================================================================
# fs_core.mojo: the core of `tierstore fs`: the operations of a file system on
# inode numbers, answered from the trees of the node's placements, with no
# protocol in it (the Rust release's crates/tierstore/src/server/treefs/
# core.rs and core/placed.rs). The FUSE adapter (a later step) decodes the
# kernel's requests into these calls; a test makes them directly.
#
# The namespace is the mount's root (`ROOT`), `trees/` (`TREES`) and the
# directories above the fs locations of the node's placements; none of them
# can be listed (mode 0711), and each is answered with a time to keep of zero,
# so a placement that is released stops resolving at the next lookup. A name
# in the root, or in a directory above a location, is asked of the node's tree
# store (`mount_place`): a location is the root of its placement's tree, which
# the core reads whole (an image, or a tree of records flattened by the
# store), numbers under the key of the placement and the location
# (fs_placed.mojo) in the table of tree numbers (fs_table.mojo), and keeps in
# memory. Below a tree's root every answer is kept by the kernel for
# `TREE_TTL_S`: a tree is immutable.
#
# A file of a placed tree is a span of a cached pack: an open asks the node for
# the span (`PackSpans`), which gives the file of the cache that holds the
# bytes and their offset in it, and a read reads that file at the offset into
# the caller's buffer (a pooled one, in the adapter). An empty file is read
# from nothing. An open is also had in its two halves, for a caller that asks
# the cache itself, elsewhere: the span a file is read from (`span_of`), and
# the open of a span the cache gave (`open_held`, `open_empty`).
#
# What this step ports, and what it leaves to later steps (the order of
# docs/design/mojo-tierstore.md, section 6):
#
#   - Ported: lookup, getattr, readlink, opendir, readdir, open, read and
#     release on the namespace and on the trees of placements, with the Rust
#     answers and errnos; and, for the NFS front (step T15), `parent` (NFS's
#     `..`) and `readdir_after` (a listing resumed after the last inode the
#     client saw).
#   - Later: the trees of folder records of `trees/<digest>`, read lazily
#     through the read path, and the attachments of runs, which read them (a
#     name in `trees/` is `ENOENT` here, as it is in the Rust release on a
#     node with no read path); the holds of the mount on its placements; the
#     counted lookups and forgets, the sweep of idle trees and the caps of
#     memory; the retries of a fill that fails, which come with the fill; the
#     hand-over; the lines said on stderr and the reports of the metrics.
#
# A tree stays in memory while its placement is alive. When a tree is read,
# the trees in memory whose placement has ended are dropped, so the trees in
# memory are at most those of the live placements' fs locations (bounded by
# the tree store's `max_locations`) and one more.
# =============================================================================

from std.collections import Dict
from std.io import RawFileDescriptor

from tierstore_cache import (
    FlatKind,
    Location,
    MountErrorKind,
    MountTree,
    PlacementId,
    SharedTrees as NodeTrees,
    image_path,
)
from tierstore_cache.tree_state import path_exists, read_file
from tstr_codec import TreeDigest

from .fs_ino import ROOT, TREES, index_of_ino, ino_of, is_namespace, is_placed_dir, tree_of_ino
from .fs_placed import dir_ino, key_of, path_hash, placement_of
from .fs_table import TreeTable
from .fs_tree import FsEntry, FsTree, tree_of_flat, tree_of_image
from .seams import Ticks

comptime TREE_TTL_S: UInt64 = 32_000_000
"""How long, in seconds, the kernel may keep what it was told below a tree's
root: the longest it keeps, about a year. Everything there is immutable."""

comptime NAMESPACE_MODE: UInt16 = 0o711
"""The mode of a directory of the namespace: anyone may pass through, nobody
lists."""

comptime MOST_KNOWN_DIRS = 65536
"""The most paths of directories above the locations the core keeps by inode
number; at the bound the map is cleared before the next is kept (it is a
cache: a path not kept is asked of the tree store)."""


# ---- answers ---------------------------------------------------------------------


@fieldwise_init
struct FsErrno(Equatable, ImplicitlyCopyable, Movable, Writable):
    """Why a request was not done, as the errno the kernel is told (its Linux
    value)."""

    var code: Int32

    comptime NOENT = FsErrno(2)
    comptime IO = FsErrno(5)
    comptime ACCES = FsErrno(13)
    comptime NOTDIR = FsErrno(20)
    comptime ISDIR = FsErrno(21)
    comptime INVAL = FsErrno(22)
    comptime ROFS = FsErrno(30)

    def __eq__(self, other: FsErrno) -> Bool:
        return self.code == other.code

    def __ne__(self, other: FsErrno) -> Bool:
        return self.code != other.code

    def write_to[W: Writer](self, mut writer: W):
        """The errno's name, `EIO`."""
        if self.code == 2:
            writer.write("ENOENT")
        elif self.code == 5:
            writer.write("EIO")
        elif self.code == 13:
            writer.write("EACCES")
        elif self.code == 20:
            writer.write("ENOTDIR")
        elif self.code == 21:
            writer.write("EISDIR")
        elif self.code == 22:
            writer.write("EINVAL")
        elif self.code == 30:
            writer.write("EROFS")
        else:
            writer.write("errno ", self.code)


@fieldwise_init
struct Attr(Copyable, Equatable, Movable, Writable):
    """The attributes of an inode."""

    var ino: UInt64
    var kind: FlatKind
    var size: UInt64
    # The permission bits, set-id and sticky bits included.
    var perm: UInt16
    var nlink: UInt32
    var uid: UInt32
    var gid: UInt32

    def __eq__(self, other: Attr) -> Bool:
        return (
            self.ino == other.ino
            and self.kind == other.kind
            and self.size == other.size
            and self.perm == other.perm
            and self.nlink == other.nlink
            and self.uid == other.uid
            and self.gid == other.gid
        )

    def __ne__(self, other: Attr) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(
            self.kind, " ", self.ino, " mode ", self.perm, " size ", self.size, " nlink ", self.nlink, " owner ",
            self.uid, ":", self.gid,
        )


@fieldwise_init
struct Entry(Copyable, Equatable, Movable, Writable):
    """An inode, and how long the kernel may keep the answer, in seconds."""

    var attr: Attr
    var ttl_s: UInt64

    def __eq__(self, other: Entry) -> Bool:
        return self.attr == other.attr and self.ttl_s == other.ttl_s

    def __ne__(self, other: Entry) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.attr, " ttl ", self.ttl_s)


struct Looked(Copyable, Movable):
    """The answer to a lookup: the inode the name leads to (`found`), or none
    and how long, in seconds, the kernel may keep that the name is absent."""

    var found: Optional[Entry]
    var absent_ttl_s: UInt64

    def __init__(out self, var found: Optional[Entry], absent_ttl_s: UInt64):
        self.found = found^
        self.absent_ttl_s = absent_ttl_s


@fieldwise_init
struct DirItem(Copyable, Movable):
    """An entry of a directory, as a listing gives it."""

    var name: String
    var entry: Entry


trait DirSink:
    """Where a listing puts its entries."""

    def add(mut self, next: UInt64, var item: DirItem) -> Bool:
        """Takes `item`, with the position of the entry after it (where a
        listing resumes); false when it takes no more."""
        ...


@fieldwise_init
struct HeldSpan(Copyable, Movable):
    """Where the bytes of a file are held: the file of the cache, and the
    offset of the first byte in it."""

    var path: String
    var offset: UInt64


trait PackSpans(Deinitable, Movable):
    """What the core asks the node's cache for the bytes of a file of a
    placed tree (the Rust `InProcess::span`): the cache fills the span first
    if it does not hold it, and gives it only once its bytes hash to the
    file's digest. The cache's fill conforms in a later step; a test gives a
    fake."""

    def span(mut self, sha256: TreeDigest, size: UInt64, pack: String, offset: UInt64) raises -> HeldSpan:
        """The file and the offset of the `size` bytes at `offset` of the pack
        `pack`, which hash to `sha256`. Raises with the words of the failure."""
        ...


@fieldwise_init
struct FileSpan(Copyable, Movable):
    """Where the bytes of a file of a placed tree are: `size` bytes at
    `offset` of the pack `pack`, which hash to `sha256`."""

    var sha256: TreeDigest
    var size: UInt64
    var pack: String
    var offset: UInt64


@fieldwise_init
struct CoreSettings(Copyable, Movable):
    """The settings of a core."""

    # The owner of every entry of a tree.
    var uid: UInt32
    var gid: UInt32
    # The runtime directory, where the table of tree numbers is made.
    var runtime_dir: String


struct _Handle(Copyable, Movable):
    """An open file: none to read (empty), or `size` bytes of `path` from
    `base`."""

    var empty: Bool
    var path: String
    var base: UInt64
    var size: UInt64

    def __init__(out self, empty: Bool, var path: String, base: UInt64, size: UInt64):
        self.empty = empty
        self.path = path^
        self.base = base
        self.size = size


struct _Loaded(Movable):
    """A tree in memory: its number, the placement it is of, and the tree."""

    var number: UInt64
    var id: PlacementId
    var tree: FsTree

    def __init__(out self, number: UInt64, var id: PlacementId, var tree: FsTree):
        self.number = number
        self.id = id^
        self.tree = tree^


# ---- the core --------------------------------------------------------------------


struct TreeCore[P: PackSpans, T: Ticks](Movable):
    """The operations of the mount on inode numbers, over the node's tree
    store."""

    var _settings: CoreSettings
    var _trees: NodeTrees
    var _spans: Self.P
    var _ticks: Self.T
    var _table: TreeTable
    var _loaded: List[_Loaded]
    var _dirs: Dict[UInt64, String]
    var _handles: Dict[UInt64, _Handle]
    var _next_handle: UInt64

    def __init__(out self, var settings: CoreSettings, var trees: NodeTrees, var spans: Self.P, var ticks: Self.T) raises:
        """A core over the node's tree store `trees`, reading the bytes of
        files through `spans`, with its table of tree numbers made afresh in
        the runtime directory (the start of a FUSE mount). Raises the table's
        words if it cannot be made."""
        try:
            self._table = TreeTable.create(settings.runtime_dir)
        except e:
            raise Error(e.message)
        self._settings = settings^
        self._trees = trees^
        self._spans = spans^
        self._ticks = ticks^
        self._loaded = List[_Loaded]()
        self._dirs = Dict[UInt64, String]()
        self._handles = Dict[UInt64, _Handle]()
        self._next_handle = 1

    def trees(ref self) -> ref [self._trees] NodeTrees:
        """The node's tree store."""
        return self._trees

    def ticks(ref self) -> ref [self._ticks] Self.T:
        """The clock the core reads the placements' leases by."""
        return self._ticks

    def spans(ref self) -> ref [self._spans] Self.P:
        """What the core asks for the bytes of files."""
        return self._spans

    def table(ref self) -> ref [self._table] TreeTable:
        """The table of tree numbers."""
        return self._table

    def trees_in_memory(self) -> Int:
        """How many trees the core keeps in memory."""
        return len(self._loaded)

    def open_files(self) -> Int:
        """How many files are open."""
        return len(self._handles)

    # ---- the namespace ----------------------------------------------------------

    def _namespace(self, ino: UInt64) -> Entry:
        """The attributes of `ino`, a directory of the namespace."""
        var nlink = UInt32(3) if ino == ROOT else UInt32(2)
        return Entry(Attr(ino, FlatKind.DIR, 0, NAMESPACE_MODE, nlink, 0, 0), 0)

    def _attr_of(self, number: UInt64, tree: FsTree, index: UInt32) -> Attr:
        """The entry `index` of the tree `number`, as the kernel is told it:
        its mode as stored, a directory's link count, a link's length."""
        var entry = tree.entry(index)
        var size = UInt64(0)
        var nlink = UInt32(1)
        if entry.kind == FlatKind.DIR:
            nlink = tree.links(index)
        elif entry.kind == FlatKind.FILE:
            size = entry.size
        else:
            size = UInt64(entry.target.byte_length())
        return Attr(ino_of(number, index), entry.kind, size, entry.mode, nlink, self._settings.uid, self._settings.gid)

    # ---- the trees in memory --------------------------------------------------

    def _at(self, number: UInt64) -> Int:
        """The place of the tree `number` among the trees in memory, or -1."""
        for i in range(len(self._loaded)):
            if self._loaded[i].number == number:
                return i
        return -1

    def _read(mut self, id: PlacementId, hash: UInt64) raises FsErrno -> FsTree:
        """Reads the tree of the placement `id` at its fs location whose path
        hashes to `hash` (the Rust `read_tree` of a placement): `ENOENT` for a
        placement that has ended or has no such location (`Unread::Gone`),
        `EIO` for one whose tree does not read (`Unread::Failed`)."""
        var now = self._ticks.now_ms()
        var mounted: MountTree
        try:
            mounted = self._trees.mount_tree(id, now)
        except e:
            if e.kind == MountErrorKind.NO_PLACEMENT:
                raise FsErrno.NOENT
            raise FsErrno.IO
        var path = String()
        var found = False
        for i in range(len(mounted.paths)):
            if path_hash(mounted.paths[i]) == hash:
                path = mounted.paths[i].copy()
                found = True
                break
        if not found:
            raise FsErrno.NOENT
        if not mounted.image:
            try:
                return tree_of_flat(mounted.flat.value(), path)
            except:
                raise FsErrno.IO
        var file = image_path(self._trees.root(), mounted.image.value())
        if not path_exists(file):
            # The tree's directory goes with the last placement of the tree:
            # a file that is not there is a placement that has ended.
            raise FsErrno.NOENT
        var bytes: List[UInt8]
        try:
            bytes = read_file(file)
        except:
            raise FsErrno.IO
        try:
            return tree_of_image(bytes, path)
        except:
            raise FsErrno.IO

    def _keep(mut self, number: UInt64, var id: PlacementId, var tree: FsTree):
        """Keeps the tree `number` in memory, first dropping the trees whose
        placement has ended."""
        var now = self._ticks.now_ms()
        var i = 0
        while i < len(self._loaded):
            if not self._trees.placement(self._loaded[i].id, now):
                _ = self._loaded.pop(i)
            else:
                i += 1
        self._loaded.append(_Loaded(number, id^, tree^))

    def _tree(mut self, number: UInt64) raises FsErrno -> Int:
        """The place among the trees in memory of the tree `number`, read if
        it is not there: `ENOENT` for a number the table does not know, or a
        tree that is gone; `EIO` for a table that cannot be read or a tree
        that does not read."""
        var at = self._at(number)
        if at >= 0:
            return at
        var digest: Optional[TreeDigest]
        try:
            digest = self._table.digest_of(number)
        except:
            raise FsErrno.IO
        if not digest:
            raise FsErrno.NOENT
        var placed = placement_of(digest.value())
        if not placed:
            raise FsErrno.NOENT
        var key = placed.take()
        var tree = self._read(key.id, key.hash)
        self._keep(number, key.id.copy(), tree^)
        return len(self._loaded) - 1

    # ---- the operations -------------------------------------------------------

    def lookup(mut self, parent: UInt64, name: String) raises FsErrno -> Looked:
        """Looks up `name` in the directory `parent`. A name in the root or
        in a directory above the fs locations is asked of the node's tree
        store (`_lookup_placed`); `trees` in the root is `trees/`; a name in
        `trees/` is `ENOENT`, for the trees of folder records it holds are
        read through the read path of a later step. Below a tree's root a
        name that is not there is an absence the kernel may keep for
        `TREE_TTL_S`. Raises `ENOENT` for a parent no tree has, `ENOTDIR` for
        a parent that is not a directory, and `EIO` for a tree that does not
        read."""
        if is_namespace(parent):
            if parent == ROOT and name == "trees":
                return Looked(Optional(self._namespace(TREES)), 0)
            if parent == ROOT or is_placed_dir(parent):
                return self._lookup_placed(parent, name)
            raise FsErrno.NOENT
        var number = tree_of_ino(parent)
        var index = index_of_ino(parent)
        var at = self._tree(number)
        if not self._loaded[at].tree.has(index):
            raise FsErrno.NOENT
        if self._loaded[at].tree.kind(index) != FlatKind.DIR:
            raise FsErrno.NOTDIR
        var child = self._loaded[at].tree.child(index, name)
        if not child:
            return Looked(None, TREE_TTL_S)
        var attr = self._attr_of(number, self._loaded[at].tree, child.value())
        return Looked(Optional(Entry(attr^, TREE_TTL_S)), 0)

    def _lookup_placed(mut self, parent: UInt64, name: String) raises FsErrno -> Looked:
        """Looks up `name` in the root or in a directory above the fs
        locations: the root of a placement's tree, with a time to keep of
        zero; a directory above a location; or `ENOENT` (for a name that can
        be no location too: a newline in it, `trees`, `views` or `put`
        first)."""
        var path: String
        if parent == ROOT:
            path = name
        else:
            path = String(self._dir_path(parent), "/", name)
        if "\n" in path:
            raise FsErrno.NOENT
        try:
            _ = Location.fs(path)
        except:
            raise FsErrno.NOENT
        var place = self._trees.mount_place(path, self._ticks.now_ms())
        if place.id:
            var id = place.id.value().copy()
            var key = key_of(id, path)
            var known = self._table.find(key)
            var number: UInt64
            if known and self._at(known.value()) >= 0:
                number = known.value()
            else:
                # Read before it is numbered: a tree that does not read takes
                # no number.
                var tree = self._read(id, path_hash(path))
                try:
                    number = self._table.number_of(key)
                except:
                    raise FsErrno.IO
                self._keep(number, id^, tree^)
            var at = self._at(number)
            var attr = self._attr_of(number, self._loaded[at].tree, 0)
            return Looked(Optional(Entry(attr^, 0)), 0)
        if place.above:
            var ino = dir_ino(path)
            self._note(ino, path)
            return Looked(Optional(self._namespace(ino)), 0)
        raise FsErrno.NOENT

    def _note(mut self, ino: UInt64, path: String):
        """Keeps the path of the directory `ino` above the locations; at
        `MOST_KNOWN_DIRS` the map is cleared first."""
        if ino in self._dirs:
            return
        if len(self._dirs) >= MOST_KNOWN_DIRS:
            self._dirs.clear()
        self._dirs[ino] = path

    def _dir_path(mut self, dir: UInt64) raises FsErrno -> String:
        """The path of the directory `dir` above the fs locations: from the
        paths the core has looked up, else from the locations there are now
        (a process that took the mount over knows none). `ENOENT` for a
        number that is no such directory now."""
        var known = self._dirs.get(dir)
        if known:
            return known.value().copy()
        var paths = self._trees.fs_paths(self._ticks.now_ms())
        var found = String()
        var hit = False
        for i in range(len(paths)):
            var bytes = paths[i].as_bytes()
            for j in range(len(bytes)):
                if bytes[j] != 47:
                    continue
                var above = String(paths[i][byte=0:j])
                var ino = dir_ino(above)
                if ino == dir:
                    found = above.copy()
                    hit = True
                self._note(ino, above)
        if not hit:
            raise FsErrno.NOENT
        return found^

    def _root_parent(mut self, location: String) -> UInt64:
        """The inode of the directory that holds the root of the tree shown
        at `location`: the directory above it, or the mount's root."""
        var bytes = location.as_bytes()
        var slash = -1
        for j in range(len(bytes)):
            if bytes[j] == 47:
                slash = j
        if slash < 0:
            return ROOT
        var above = String(location[byte=0:slash])
        var ino = dir_ino(above)
        self._note(ino, above)
        return ino

    def getattr(mut self, ino: UInt64) raises FsErrno -> Entry:
        """The attributes of `ino`. Every number of the range of the
        directories above the fs locations is such a directory: they are all
        alike, so none is looked up. `ENOENT` for an inode no tree and no
        namespace has."""
        if is_namespace(ino):
            if ino == ROOT or ino == TREES or is_placed_dir(ino):
                return self._namespace(ino)
            raise FsErrno.NOENT
        var number = tree_of_ino(ino)
        var index = index_of_ino(ino)
        var at = self._tree(number)
        if not self._loaded[at].tree.has(index):
            raise FsErrno.NOENT
        return Entry(self._attr_of(number, self._loaded[at].tree, index), TREE_TTL_S)

    def readlink(mut self, ino: UInt64) raises FsErrno -> String:
        """What the symbolic link `ino` says: `EINVAL` for an inode that is
        not a link, `ENOENT` for one that is not there."""
        if is_namespace(ino):
            raise FsErrno.INVAL
        var at = self._tree(tree_of_ino(ino))
        var index = index_of_ino(ino)
        if not self._loaded[at].tree.has(index):
            raise FsErrno.NOENT
        if self._loaded[at].tree.kind(index) != FlatKind.SYMLINK:
            raise FsErrno.INVAL
        var entry = self._loaded[at].tree.entry(index)
        return entry.target.copy()

    def opendir(mut self, ino: UInt64) raises FsErrno:
        """Opens the directory `ino` for listing: `EACCES` for the mount's
        root, `trees/` and the directories above the fs locations, which
        nobody lists; `ENOTDIR` for a file or a link."""
        if is_namespace(ino):
            raise FsErrno.ACCES
        var at = self._tree(tree_of_ino(ino))
        var index = index_of_ino(ino)
        if not self._loaded[at].tree.has(index):
            raise FsErrno.NOENT
        if self._loaded[at].tree.kind(index) != FlatKind.DIR:
            raise FsErrno.NOTDIR

    def readdir[S: DirSink](mut self, ino: UInt64, offset: UInt64, mut sink: S) raises FsErrno:
        """Gives the entries of the directory `ino` from the position `offset`
        (0 is the start) to `sink`, each with the position after it, until
        it takes no more: `.` and `..` at the positions 0 and 1, then the
        children in name order. The `..` of a tree's root is the directory
        above its location, or the mount's root. Refused as `opendir` is."""
        self.opendir(ino)
        var number = tree_of_ino(ino)
        var index = index_of_ino(ino)
        var at = self._tree(number)
        var location = self._loaded[at].tree.location()
        var parent = self._loaded[at].tree.entry(index).parent
        var up: Entry
        if parent:
            up = Entry(self._attr_of(number, self._loaded[at].tree, parent.value()), TREE_TTL_S)
        else:
            up = self._namespace(self._root_parent(location))
        var here = Entry(self._attr_of(number, self._loaded[at].tree, index), TREE_TTL_S)
        if offset == 0:
            if not sink.add(1, DirItem(".", here^)):
                return
        if offset <= 1:
            if not sink.add(2, DirItem("..", up^)):
                return
        var count = self._loaded[at].tree.child_count(index)
        var skip = offset - 2 if offset > 2 else UInt64(0)
        if skip >= UInt64(count):
            return
        for k in range(Int(skip), count):
            var kid = self._loaded[at].tree.kid(index, k)
            var entry = self._loaded[at].tree.entry(kid)
            var item = DirItem(entry.name.copy(), Entry(self._attr_of(number, self._loaded[at].tree, kid), TREE_TTL_S))
            if not sink.add(UInt64(k + 3), item^):
                return

    def parent(mut self, ino: UInt64) raises FsErrno -> UInt64:
        """The directory that holds `ino` (NFS's `..`): the directory above a
        tree's root or above a directory above the locations (`_root_parent`
        of its path), the parent of an entry of a tree, and the mount's root
        for the root and `trees/`. `ENOENT` for another number of the
        namespace, a directory above no location, or an inode no tree has."""
        if is_placed_dir(ino):
            return self._root_parent(self._dir_path(ino))
        var number = tree_of_ino(ino)
        if number == 0:
            if ino == ROOT or ino == TREES:
                return ROOT
            raise FsErrno.NOENT
        var at = self._tree(number)
        var index = index_of_ino(ino)
        if not self._loaded[at].tree.has(index):
            raise FsErrno.NOENT
        var parent = self._loaded[at].tree.entry(index).parent
        if parent:
            return ino_of(number, parent.value())
        return self._root_parent(self._loaded[at].tree.location())

    def readdir_after[S: DirSink](mut self, ino: UInt64, after: UInt64, mut sink: S) raises FsErrno:
        """Gives the children of the directory `ino` whose inode is above
        `after` (0 for all), in ascending order of inode, each with its inode
        as the position after it, to `sink` until it takes no more; no `.`
        and no `..` (NFS's READDIRPLUS, whose cookie is the last inode the
        client saw). The children of a directory are numbered in their
        order, so that inode is the client's place in the listing. Refused
        as `opendir` is."""
        self.opendir(ino)
        var number = tree_of_ino(ino)
        var index = index_of_ino(ino)
        var at = self._tree(number)
        var count = self._loaded[at].tree.child_count(index)
        var lo = 0
        var hi = count
        while lo < hi:
            var mid = (lo + hi) // 2
            if ino_of(number, self._loaded[at].tree.kid(index, mid)) <= after:
                lo = mid + 1
            else:
                hi = mid
        for k in range(lo, count):
            var kid = self._loaded[at].tree.kid(index, k)
            var entry = self._loaded[at].tree.entry(kid)
            var item = DirItem(entry.name.copy(), Entry(self._attr_of(number, self._loaded[at].tree, kid), TREE_TTL_S))
            if not sink.add(ino_of(number, kid), item^):
                return

    def span_of(mut self, ino: UInt64) raises FsErrno -> Optional[FileSpan]:
        """The span of a pack the file `ino` is read from, without asking the
        cache for it; none for a file of no bytes. Refuses what `open`
        refuses (but an open for writing): `EISDIR` for a directory (and the
        namespace), `EINVAL` for a link, `ENOENT` for an inode that is not
        there, `EIO` for a file of bytes with no pack."""
        if is_namespace(ino):
            raise FsErrno.ISDIR
        var at = self._tree(tree_of_ino(ino))
        var index = index_of_ino(ino)
        if not self._loaded[at].tree.has(index):
            raise FsErrno.NOENT
        var entry = self._loaded[at].tree.entry(index)
        if entry.kind == FlatKind.DIR:
            raise FsErrno.ISDIR
        if entry.kind == FlatKind.SYMLINK:
            raise FsErrno.INVAL
        if entry.size == 0:
            return None
        if not entry.has_source:
            raise FsErrno.IO
        return FileSpan(entry.sha256, entry.size, entry.pack.copy(), entry.offset)

    def _opened(mut self, var handle: _Handle) -> UInt64:
        var fh = self._next_handle
        self._next_handle += 1
        self._handles[fh] = handle^
        return fh

    def open_held(mut self, span: FileSpan, held: HeldSpan) -> UInt64:
        """Opens the file of `span` (`span_of`) from where the cache holds
        it, `held` (its `PackSpans.span` of `span`), and gives its handle."""
        return self._opened(_Handle(False, held.path.copy(), held.offset, span.size))

    def open_empty(mut self) -> UInt64:
        """Opens a file of no bytes (`span_of` gave none), and gives its
        handle."""
        return self._opened(_Handle(True, String(), 0, 0))

    def open(mut self, ino: UInt64, writing: Bool) raises FsErrno -> UInt64:
        """Opens the file `ino` for reading, and gives its handle: the span of
        the pack the file is in the cache, which the node fills first if it
        does not hold it; a file of no bytes reads nothing. `EROFS` for an
        open for writing, `EISDIR` for a directory (and the namespace),
        `EINVAL` for a link, `ENOENT` for an inode that is not there, `EIO`
        for a file of bytes with no pack, or whose span the cache does
        not give."""
        if writing:
            raise FsErrno.ROFS
        var span = self.span_of(ino)
        if not span:
            return self.open_empty()
        var held: HeldSpan
        try:
            held = self._spans.span(span.value().sha256, span.value().size, span.value().pack, span.value().offset)
        except:
            raise FsErrno.IO
        return self.open_held(span.value(), held)

    def read[o: Origin[mut=True]](mut self, fh: UInt64, offset: UInt64, dst: Span[UInt8, o]) raises FsErrno -> Int:
        """Reads the bytes at `offset` of the open file `fh` into the start of
        `dst`, as many as `dst` holds and fewer at the end of the file, and
        gives how many: none at or past the end. `EINVAL` for a handle that
        is not open, `EIO` for a cache file that cannot be read or ends
        before the file's bytes do."""
        var found = self._handles.get(fh)
        if not found:
            raise FsErrno.INVAL
        ref handle = found.value()
        if handle.empty or offset >= handle.size:
            return 0
        var left = handle.size - offset
        var want = Int(left) if left < UInt64(len(dst)) else len(dst)
        var got = 0
        try:
            with open(handle.path, "r") as file:
                _ = file.seek(Int(handle.base + offset), 0)
                var reader = RawFileDescriptor(file)
                while got < want:
                    var n = Int(reader.read_bytes(dst[got:want]))
                    if n == 0:
                        break
                    got += n
        except:
            raise FsErrno.IO
        if got < want:
            raise FsErrno.IO
        return want

    def release(mut self, fh: UInt64):
        """Closes the open file `fh`; a handle that is not open is let be."""
        _ = self._handles.pop(fh, _Handle(True, String(), 0, 0))
