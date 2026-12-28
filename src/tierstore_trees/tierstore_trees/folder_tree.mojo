# =============================================================================
# folder_tree.mojo: the tree of a folder on disk, as `tierstore tree put`
# sends it (the Rust release's crates/tierstore/src/folder_tree.rs;
# docs/design/trees-for-users.md, sections 3.1 to 3.3). Nothing is sent and
# nothing is written: the folder is only read.
#
# What the tree records of each entry (3.1):
#
#   - a folder is a directory of mode 0755, an empty one included;
#   - a file is a file of mode 0755 if its owner may run it, else 0644, with
#     its size and SHA-256; a file of size 0 names no object (its SHA-256 is
#     that of no bytes);
#   - a symbolic link is a link with its target as written, never followed;
#   - anything else (a FIFO, a socket, a device), a name or link target that
#     is not UTF-8, a name over 255 bytes, a path or link target over 4096
#     bytes and an entry that cannot be read are refused, naming the path,
#     and nothing is returned.
#
# Where the bytes go (3.2): a file of 4 MiB or more is an object of its own,
# `<folder>l/<sha256 of the file>`. Smaller files are packed in the order of
# their paths (bytewise), end to end, each distinct content once; a pack ends
# after a file whose path's SHA-256, its first 8 bytes read as a big-endian
# number, is below 2^64 x size / 8 MiB, and before a file that would take it
# over 32 MiB. A pack is the object `<folder>l/<sha256 of the pack>`. A file
# whose bytes are already in a pack of the tree (a copy, a hard link) points
# at them, adds nothing to the open pack and does not end it. These numbers
# decide the keys, so the id; they are constants, not settings.
#
# Each file is read with no more than READ_BYTES of it in memory at a time. A
# small file whose bytes are not yet in a pack is read twice: once for its
# SHA-256, which says whether it is a copy, then into its pack, checked
# against that SHA-256.
#
# Where the Mojo walk differs from the Rust one: komira's `list_dir` refuses
# a whole folder that holds a name that is not UTF-8 and does not say which
# name, so that refusal names the folder (`<folder>: the name of an entry is
# not UTF-8`), where the Rust release names the entry.
# =============================================================================

from std.collections import Dict, Optional
from std.builtin.swap import swap
from std.io import FileDescriptor
from std.os import lstat, stat

from crypto import Sha256, sha256
from libc.dir_walk import DirEntry, list_dir
from libc.path_calls import FileKind, readlink
from tstr_codec import BlobSource, TreeDigest
from tstree_codec import (
    MAX_NAME_BYTES,
    MAX_PATH_BYTES,
    MAX_TARGET_BYTES,
    MAX_TREE_LIST_BYTES,
    CellHasher,
    ListEntry,
    PackCells,
    PackInfo,
    PackSource,
    TreeList,
    encode_v2,
    sidecar_from_v2,
)

comptime WHOLE_FILE_BYTES: UInt64 = 4 << 20
"""A file of at least this many bytes is an object of its own; a smaller one
is packed."""

comptime PACK_MEAN_BYTES: UInt64 = 8 << 20
"""The mean size of a pack: a file of size `s` ends its pack with the chance
`s` / 8 MiB."""

comptime PACK_MAX_BYTES: UInt64 = 32 << 20
"""The largest pack."""

comptime READ_BYTES: Int = 1 << 20
"""The most bytes of a file held at once while it is read."""

comptime FILE_MODE: UInt16 = 0o644
"""The mode of a file its owner may not run."""

comptime DIR_MODE: UInt16 = 0o755
"""The mode of a folder, and of a file its owner may run."""

comptime _TYPE_BITS = 0o170000
comptime _TYPE_DIRECTORY = 0o040000
comptime _TYPE_FIFO = 0o010000
comptime _TYPE_SOCKET = 0o140000


struct ObjectKind(Equatable, ImplicitlyCopyable, Movable, Writable):
    """What an object of a tree is: the bytes of one file of 4 MiB or more
    (`WHOLE`), or of one or more smaller files end to end (`PACK`)."""

    var _value: Int

    comptime WHOLE = ObjectKind(0)
    comptime PACK = ObjectKind(1)

    def __init__(out self, value: Int):
        self._value = value

    def __eq__(self, other: Self) -> Bool:
        return self._value == other._value

    def write_to[W: Writer](self, mut writer: W):
        """`whole` or `pack`."""
        if self._value == 0:
            writer.write("whole")
        else:
            writer.write("pack")


@fieldwise_init
struct PlannedFile(Copyable, Equatable, Movable):
    """A file whose bytes are part of an object: its path in the tree
    (`/`-separated names from the folder), its size, and the SHA-256 of its
    bytes when it was read."""

    var path: String
    var size: UInt64
    var sha256: TreeDigest

    def __eq__(self, other: Self) -> Bool:
        return self.path == other.path and self.size == other.size and self.sha256 == other.sha256


@fieldwise_init
struct PlannedObject(Copyable, Equatable, Movable):
    """One object of a tree, a pack or a whole file: its key
    (`<folder>l/<sha256>`), the SHA-256 of its bytes, its size (above 0), its
    kind, and the files whose bytes it is, end to end from offset 0 (one for
    a whole file)."""

    var key: String
    var sha256: TreeDigest
    var size: UInt64
    var kind: ObjectKind
    var files: List[PlannedFile]

    def __eq__(self, other: Self) -> Bool:
        if self.key != other.key or self.size != other.size or not (self.kind == other.kind):
            return False
        if not (self.sha256 == other.sha256) or len(self.files) != len(other.files):
            return False
        for i in range(len(self.files)):
            if not (self.files[i] == other.files[i]):
                return False
        return True


struct FolderTree(Copyable, Movable):
    """The tree of a folder: what `tree_from_folder` gives."""

    var list: List[UInt8]
    """The tree's version 2 list (`TSTREE`), stored at `<folder>l/<id>`."""
    var id: TreeDigest
    """The tree's id: the SHA-256 of `list`."""
    var manifest: List[UInt8]
    """The tree's manifest, its L2 list (`TSL2TREE`): the list and the SHA-256
    of every 1 MiB of every object, stored at `<folder>l2/<id>`."""
    var objects: List[PlannedObject]
    """The objects the list names, each once, in the order of the first file
    of each by path."""
    var files: Int
    """The files of the tree, empty ones and copies included."""
    var folders: Int
    """The folders of the tree below its root."""
    var bytes: UInt64
    """The bytes of its files, a copy counted again."""

    def __init__(
        out self,
        var list: List[UInt8],
        id: TreeDigest,
        var manifest: List[UInt8],
        var objects: List[PlannedObject],
        files: Int,
        folders: Int,
        bytes: UInt64,
    ):
        self.list = list^
        self.id = id
        self.manifest = manifest^
        self.objects = objects^
        self.files = files
        self.folders = folders
        self.bytes = bytes


def object_key(prefix: String, hex: String) -> String:
    """The key of the object named `hex` in the folder `prefix`:
    `<prefix>l/<hex>`."""
    return String(prefix, "l/", hex)


def tree_from_folder(root: String, prefix: String) raises -> FolderTree:
    """The tree of the folder `root`, whose objects are named under the folder
    `prefix` of the store (`[content_addressed] prefix`, as `.tierstore/`):
    its version 2 list, its id, its manifest and the objects that hold its
    files' bytes. `root` itself is followed if it is a link; nothing below it
    is.

    The same folder gives the same bytes on every machine and at every path:
    entries are named by their paths from `root`, modes are 0755 or 0644, and
    nothing else of the disk (owners, times, the order of a folder's entries)
    is recorded.

    Raises the first entry, in the order of the walk, that a tree cannot hold
    or that cannot be read, naming it; and a tree whose list or manifest would
    be over 256 MiB."""
    return tree_within(root, prefix, MAX_TREE_LIST_BYTES)


def tree_within(root: String, prefix: String, max: Int) raises -> FolderTree:
    """`tree_from_folder` with the bound `max` on the list and the
    manifest."""
    var walked = walk(root)
    var packer = _Packer(prefix)
    var places = List[_Place]()
    for i in range(len(walked.files)):
        places.append(packer.add(walked.files[i]))
    packer.finish()
    var entries = List[ListEntry]()
    for i in range(len(walked.dirs)):
        entries.append(ListEntry.dir(walked.dirs[i].copy(), DIR_MODE))
    for i in range(len(walked.files)):
        ref file = walked.files[i]
        ref place = places[i]
        if place.empty:
            entries.append(ListEntry.file(file.path.copy(), file.mode, 0, None, Optional[TreeDigest](place.sha256)))
        else:
            var source = BlobSource(packer.key_of(place), place.offset)
            entries.append(
                ListEntry.file(
                    file.path.copy(),
                    file.mode,
                    file.size,
                    Optional[BlobSource](source^),
                    Optional[TreeDigest](place.sha256),
                )
            )
    for i in range(len(walked.links)):
        entries.append(ListEntry.symlink(walked.links[i].path.copy(), walked.links[i].target.copy()))
    var list: List[UInt8]
    try:
        list = encode_v2(TreeList(entries^))
    except e:
        raise Error(String("the tree's list: ", e))
    _within("list", len(list), max)
    var id = TreeDigest.of(Span(list))
    var cells = _Cells(packer.cells.copy())
    var manifest: List[UInt8]
    try:
        manifest = sidecar_from_v2(Span(list), cells)
    except e:
        raise Error(String("the tree's manifest: ", e))
    _within("manifest", len(manifest), max)
    var bytes = UInt64(0)
    for i in range(len(walked.files)):
        bytes += walked.files[i].size
    var objects = List[PlannedObject]()
    swap(objects, packer.objects)
    return FolderTree(list^, id, manifest^, objects^, len(walked.files), len(walked.dirs), bytes)


def _within(what: String, size: Int, max: Int) raises:
    """Refuses a `what` of `size` bytes over `max`."""
    if size > max:
        raise Error(String("the tree's ", what, " would be ", size, " bytes, over ", max))


# ---- the walk ---------------------------------------------------------------


@fieldwise_init
struct FoundFile(Copyable, Movable):
    """A file found by the walk: its path in the tree, its path on disk, its
    mode (0755 or 0644) and its size when its metadata was read."""

    var path: String
    var disk: String
    var mode: UInt16
    var size: UInt64


@fieldwise_init
struct FoundLink(Copyable, Movable):
    """A link found by the walk: its path in the tree and its target."""

    var path: String
    var target: String


struct Walked(Movable):
    """What the walk found below the root: the folders' paths in the tree,
    the files sorted by path (bytewise), and the links."""

    var dirs: List[String]
    var files: List[FoundFile]
    var links: List[FoundLink]

    def __init__(out self):
        self.dirs = List[String]()
        self.files = List[FoundFile]()
        self.links = List[FoundLink]()


def mode_of(bits: Int) -> UInt16:
    """The mode of a file whose permission bits are `bits`: 0755 if its owner
    may run it, else 0644."""
    if bits & 0o100 == 0:
        return FILE_MODE
    return DIR_MODE


def special_kind(mode: Int) -> String:
    """What an entry that is not a folder, a file or a link is, in words, from
    its `st_mode`: `a FIFO`, `a socket` or `a device`."""
    var kind = mode & _TYPE_BITS
    if kind == _TYPE_FIFO:
        return String("a FIFO")
    if kind == _TYPE_SOCKET:
        return String("a socket")
    return String("a device")


def bounded(disk: String, what: String, length: Int, max: Int) raises:
    """Refuses the `what` of the entry at `disk`, `length` bytes long, over
    `max`."""
    if length > max:
        raise Error(String(disk, ": the ", what, " is ", length, " bytes, over ", max))


def join_path(dir: String, name: String) -> String:
    """`name` in the folder `dir` on disk."""
    if dir.endswith("/"):
        return String(dir, name)
    return String(dir, "/", name)


def bytes_before(a: String, b: String) -> Bool:
    """Whether `a` sorts before `b`, bytewise."""
    var x = a.as_bytes()
    var y = b.as_bytes()
    var n = min(len(x), len(y))
    for i in range(n):
        if x[i] != y[i]:
            return x[i] < y[i]
    return len(x) < len(y)


def _not_utf8(said: String) -> Bool:
    return said.find("not UTF-8") >= 0


def _entries(disk_dir: String) raises -> List[DirEntry]:
    """The entries of the folder `disk_dir`, sorted by name, bytewise."""
    try:
        return list_dir(disk_dir)
    except e:
        var said = String(e)
        if _not_utf8(said):
            raise Error(String(disk_dir, ": the name of an entry is not UTF-8"))
        raise Error(String(disk_dir, ": cannot read: ", said))


def _target(disk: String) raises -> String:
    """The target of the link at `disk`: UTF-8 and at most 4096 bytes."""
    var target: String
    try:
        target = readlink(disk)
    except e:
        var said = String(e)
        if _not_utf8(said):
            raise Error(String(disk, ": the link target is not UTF-8"))
        raise Error(String(disk, ": cannot read: ", said))
    bounded(disk, "link target", target.byte_length(), MAX_TARGET_BYTES)
    return target^


def _special(disk: String) -> String:
    """What the entry at `disk`, not followed, is in words."""
    try:
        return special_kind(Int(lstat(disk).st_mode))
    except:
        return String("a device")


def stable_order(keys: List[String]) -> List[Int]:
    """The positions of `keys` in the order of the keys, bytewise, equal keys
    in their order in `keys` (a stable merge sort)."""
    var n = len(keys)
    var order = List[Int](capacity=n)
    for i in range(n):
        order.append(i)
    var scratch = List[Int](length=n, fill=0)
    var width = 1
    while width < n:
        var start = 0
        while start < n:
            var mid = min(start + width, n)
            var end = min(start + 2 * width, n)
            var i = start
            var j = mid
            var k = start
            while i < mid and j < end:
                if bytes_before(keys[order[j]], keys[order[i]]):
                    scratch[k] = order[j]
                    j += 1
                else:
                    scratch[k] = order[i]
                    i += 1
                k += 1
            while i < mid:
                scratch[k] = order[i]
                i += 1
                k += 1
            while j < end:
                scratch[k] = order[j]
                j += 1
                k += 1
            start += 2 * width
        for x in range(n):
            order[x] = scratch[x]
        width *= 2
    return order^


def _sort_files(mut files: List[FoundFile]):
    """Sorts `files` by path, bytewise."""
    var keys = List[String](capacity=len(files))
    for i in range(len(files)):
        keys.append(files[i].path.copy())
    var order = stable_order(keys)
    var sorted = List[FoundFile](capacity=len(files))
    for i in range(len(order)):
        sorted.append(files[order[i]].copy())
    files = sorted^


def walk(root: String) raises -> Walked:
    """Walks the folder `root` without following a link below it. Each
    folder's entries are taken in the order of their names, and the folders
    in the order of a stack, as the Rust release does, so the first entry
    refused is the same on every run."""
    var mode: Int
    try:
        mode = Int(stat(root).st_mode)
    except e:
        raise Error(String(root, ": cannot read: ", e))
    if mode & _TYPE_BITS != _TYPE_DIRECTORY:
        raise Error(String(root, ": not a folder"))
    var walked = Walked()
    var pending = List[String]()
    var pending_disk = List[String]()
    pending.append(String())
    pending_disk.append(root.copy())
    while len(pending) > 0:
        var dir = pending.pop()
        var disk_dir = pending_disk.pop()
        var entries = _entries(disk_dir)
        for i in range(len(entries)):
            ref entry = entries[i]
            var disk = join_path(disk_dir, entry.path)
            bounded(disk, "name", entry.path.byte_length(), MAX_NAME_BYTES)
            var path: String
            if dir.byte_length() == 0:
                path = entry.path.copy()
            else:
                path = String(dir, "/", entry.path)
            bounded(disk, "path", path.byte_length(), MAX_PATH_BYTES)
            var kind = entry.stat.kind
            if kind == FileKind.DIRECTORY:
                walked.dirs.append(path.copy())
                pending.append(path^)
                pending_disk.append(disk^)
            elif kind == FileKind.REGULAR:
                walked.files.append(FoundFile(path^, disk^, mode_of(entry.stat.mode), UInt64(entry.stat.size)))
            elif kind == FileKind.SYMLINK:
                var target = _target(disk)
                walked.links.append(FoundLink(path^, target^))
            else:
                raise Error(String(disk, ": ", _special(disk), ", which a tree cannot hold"))
    _sort_files(walked.files)
    return walked^


# ---- reading a file ---------------------------------------------------------


trait Taker:
    """What a read of a file hands its bytes to, in order."""

    def take(mut self, bytes: Span[UInt8, _]):
        """The next bytes of the file."""
        ...


def read_file[T: Taker](disk: String, size: UInt64, mut buffer: List[UInt8], mut taker: T) raises:
    """Reads the file at `disk`, which must be `size` bytes, handing `taker`
    its bytes in order, at most `buffer`'s length at a time. A file that ends
    before or goes on after `size` bytes has changed since its size was
    read."""
    var read = UInt64(0)
    try:
        with open(disk, "r") as file:
            var reader = FileDescriptor(file)
            while True:
                var got = Int(reader.read_bytes(Span(buffer)))
                if got == 0:
                    break
                read += UInt64(got)
                if read > size:
                    break
                taker.take(Span(buffer)[0:got])
    except e:
        raise Error(String(disk, ": cannot read: ", e))
    if read != size:
        raise Error(String(disk, ": changed while it was being read"))


def digest_of(mut hasher: Sha256) -> TreeDigest:
    """The SHA-256 a hasher has taken."""
    var out = List[UInt8](length=32, fill=0)
    hasher.finalize_into(Span(out))
    return TreeDigest.from_bytes(Span(out)).value()


struct _Hash(Movable, Taker):
    var sha256: Sha256

    def __init__(out self):
        self.sha256 = Sha256()

    def take(mut self, bytes: Span[UInt8, _]):
        self.sha256.update(bytes)


struct _HashCells(Movable, Taker):
    var sha256: Sha256
    var cells: CellHasher

    def __init__(out self):
        self.sha256 = Sha256()
        self.cells = CellHasher()

    def take(mut self, bytes: Span[UInt8, _]):
        self.sha256.update(bytes)
        self.cells.update(bytes)


struct _OpenPack(Movable, Taker):
    """The pack being filled: its SHA-256 and its cells so far, the files in
    it, and the SHA-256 of the file being read into it."""

    var sha256: Sha256
    var cells: CellHasher
    var files: List[PlannedFile]
    var again: Sha256

    def __init__(out self):
        self.sha256 = Sha256()
        self.cells = CellHasher()
        self.files = List[PlannedFile]()
        self.again = Sha256()

    def take(mut self, bytes: Span[UInt8, _]):
        self.again.update(bytes)
        self.sha256.update(bytes)
        self.cells.update(bytes)


def ends_pack(path: String, size: UInt64) -> Bool:
    """Whether a file at `path` of `size` bytes ends its pack: whether the
    first 8 bytes of the SHA-256 of its path, read as a big-endian number, are
    below 2^64 x `size` / 8 MiB. A packed file is under 4 MiB, so the bound
    is `size` x 2^41 and fits 64 bits."""
    var digest = sha256(path.as_bytes())
    var first = UInt64(0)
    for i in range(8):
        first = (first << 8) | UInt64(digest[i])
    return first < (size << 41)


# ---- packing ----------------------------------------------------------------


@fieldwise_init
struct _Place(Copyable, Movable):
    """Where a file's bytes are: nowhere (a file of size 0), or in a whole
    file's object (`pack` -1, `whole` its key) or in pack number `pack`, at
    `offset`, with their SHA-256."""

    var empty: Bool
    var pack: Int
    var whole: String
    var offset: UInt64
    var sha256: TreeDigest


struct _Cells(Movable, PackSource):
    """The cells of each object, by key, for the manifest's writer."""

    var cells: Dict[String, PackCells]

    def __init__(out self, var cells: Dict[String, PackCells]):
        self.cells = cells^

    def pack(mut self, key: String) -> Optional[PackInfo]:
        var found = self.cells.get(key)
        if not found:
            return None
        return PackInfo(found.value().copy(), 0, False)


struct _Packer(Movable):
    """Puts the files, in the order of their paths, into whole objects and
    packs."""

    var prefix: String
    var buffer: List[UInt8]
    var open: Optional[_OpenPack]
    # The keys of the packs that have ended, by number.
    var pack_keys: List[String]
    # Where the bytes of each content already packed are, by its hex.
    var packed: Dict[String, _Place]
    # The objects, whole files and ended packs; one key perhaps more than
    # once until `finish`.
    var objects: List[PlannedObject]
    # The cells of each object, by key.
    var cells: Dict[String, PackCells]

    def __init__(out self, prefix: String):
        self.prefix = prefix.copy()
        self.buffer = List[UInt8](length=READ_BYTES, fill=0)
        self.open = None
        self.pack_keys = List[String]()
        self.packed = Dict[String, _Place]()
        self.objects = List[PlannedObject]()
        self.cells = Dict[String, PackCells]()

    def key_of(self, place: _Place) -> String:
        """The key of the object `place` is in."""
        if place.pack < 0:
            return place.whole.copy()
        return self.pack_keys[place.pack].copy()

    def add(mut self, file: FoundFile) raises -> _Place:
        """Places `file`, the next in the order of the paths."""
        if file.size == 0:
            return _Place(True, -1, String(), 0, TreeDigest.of(Span(List[UInt8]())))
        if file.size >= WHOLE_FILE_BYTES:
            return self._whole(file)
        var hash = _Hash()
        read_file(file.disk, file.size, self.buffer, hash)
        var sha256 = digest_of(hash.sha256)
        var hex = sha256.hex()
        var found = self.packed.get(hex)
        if found:
            return found.value().copy()
        var place = self._pack(file, sha256)
        self.packed[hex] = place.copy()
        return place^

    def _whole(mut self, file: FoundFile) raises -> _Place:
        """A file of 4 MiB or more: its own object, hashed and cut into cells
        in one read."""
        var taker = _HashCells()
        read_file(file.disk, file.size, self.buffer, taker)
        var sha256 = digest_of(taker.sha256)
        var key = object_key(self.prefix, sha256.hex())
        self.cells[key] = taker.cells.finish()
        var files = List[PlannedFile]()
        files.append(PlannedFile(file.path.copy(), file.size, sha256))
        self.objects.append(PlannedObject(key.copy(), sha256, file.size, ObjectKind.WHOLE, files^))
        return _Place(False, -1, key^, 0, sha256)

    def _pack(mut self, file: FoundFile, sha256: TreeDigest) raises -> _Place:
        """Appends `file`, whose bytes hashed to `sha256` and are in no pack
        yet, to the open pack (ending it first if `file` would take it over
        32 MiB), and ends the pack after it if its path says so."""
        if self.open and self.open.value().cells.size() + file.size > PACK_MAX_BYTES:
            self._end_pack()
        if not self.open:
            self.open = _OpenPack()
        var open = self.open.take()
        var offset = open.cells.size()
        open.again = Sha256()
        try:
            read_file(file.disk, file.size, self.buffer, open)
        except e:
            self.open = open^
            raise e^
        if not (digest_of(open.again) == sha256):
            self.open = open^
            raise Error(String(file.disk, ": changed while it was being read"))
        open.files.append(PlannedFile(file.path.copy(), file.size, sha256))
        self.open = open^
        var place = _Place(False, len(self.pack_keys), String(), offset, sha256)
        if ends_pack(file.path, file.size):
            self._end_pack()
        return place^

    def _end_pack(mut self):
        """Ends the open pack, if there is one: names it by its SHA-256."""
        if not self.open:
            return
        var open = self.open.take()
        var sha256 = digest_of(open.sha256)
        var key = object_key(self.prefix, sha256.hex())
        var cells = open.cells.finish()
        var size = cells.size
        self.cells[key] = cells^
        self.pack_keys.append(key.copy())
        var files = List[PlannedFile]()
        swap(files, open.files)
        self.objects.append(PlannedObject(key^, sha256, size, ObjectKind.PACK, files^))

    def finish(mut self):
        """Ends the last pack, puts the objects in the order of their first
        files' paths (a whole file is met while the pack before it is still
        open) and keeps each once, the first of each key."""
        self._end_pack()
        var firsts = List[String](capacity=len(self.objects))
        for i in range(len(self.objects)):
            firsts.append(self.objects[i].files[0].path.copy())
        var order = stable_order(firsts)
        var kept = List[PlannedObject]()
        var seen = Dict[String, Bool]()
        for i in range(len(order)):
            ref planned = self.objects[order[i]]
            if planned.key in seen:
                continue
            seen[planned.key] = True
            kept.append(planned.copy())
        self.objects = kept^
