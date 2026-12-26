# =============================================================================
# tree_files.mojo: the files of the tree store, in the cache directory (the
# Rust release's crates/tierstore/src/server/local_cache/trees/files.rs;
# docs/stored-formats.md, "Tree store files").
#
#   <path>/trees/<T>/records     every directory record of the tree T
#   <path>/trees/<T>/sources     where each file's bytes are fetched from
#   <path>/trees/<T>/image       or, for a tree served from its version 2
#                                tree list, the list
#   <path>/trees/<T>/ready       present once every range of the tree was in
#                                the cache
#   <path>/placements/<id>       one placement, JSON
#
# `<T>` is the digest of the tree, sixty-four lower-case hex digits; `<id>` is
# a placement's id, thirty-two (tree_location.mojo). Each file is written
# beside its name and renamed into place (`write_new`), and none is synced: a
# file a crash left short is found at the next start, which drops what does
# not read or hash to its name.
#
# The records file, all numbers big-endian:
#
#   "TSRS", version byte 1, u32 count, then per record a 32-byte digest and a
#   u32 length (the index), then the bodies in the order of the index.
#
# The sources file:
#
#   "TSSR", version byte 1, u32 pack count, per pack a u32 length and the
#   key's bytes, u32 file count, then per file a 32-byte SHA-256 (strictly
#   ascending, bytewise), u64 size, u32 pack index, u64 offset.
#
# A file that does not read raises `Corrupt`, whose text is the Rust
# release's reason, word for word. A file that cannot be written raises an
# error whose message starts `TreeFilesError:`; a placement file that does not
# read as JSON of the layout, one that starts `PlacementFileError:`.
# =============================================================================

from std.collections import Dict, Set

from json import JsonValue, parse_json_bytes, write_json_string, write_u64_dec
from libc.at_calls import at_cwd, renameat
from libc.posix_io import RawWriteFd
from tstr_codec import BuiltFile, BuiltRecord, TreeDigest

from .journal_format import _valid_utf8
from .tree_location import Location, LocationError, PlacementId

comptime TREES: StaticString = "trees"
"""The directory of the trees, in the cache directory."""
comptime PLACEMENTS: StaticString = "placements"
"""The directory of the placements, in the cache directory."""
comptime RECORDS: StaticString = "records"
"""The file of a tree's records."""
comptime SOURCES: StaticString = "sources"
"""The file of a tree's sources."""
comptime IMAGE: StaticString = "image"
"""The file of a tree that is a version 2 tree list."""
comptime READY: StaticString = "ready"
"""The file that says a tree's ranges were all in the cache."""
comptime STAGING: StaticString = ".new-"
"""What a tree's directory is called while it is written, then a number."""
comptime RECORDS_MAGIC: StaticString = "TSRS"
"""The records file's magic."""
comptime SOURCES_MAGIC: StaticString = "TSSR"
"""The sources file's magic."""
comptime VERSION: UInt8 = 1
"""The version of every file here."""

comptime _DIGEST_BYTES = 32
comptime _INDEX_ENTRY_BYTES = 36


def trees_dir(root: String) -> String:
    """The `trees` directory of the cache directory `root`."""
    return String(root, "/", TREES)


def tree_dir(root: String, tree: TreeDigest) -> String:
    """The directory of the tree `tree`: `<root>/trees/<hex>`."""
    return String(trees_dir(root), "/", tree.hex())


def image_path(root: String, tree: TreeDigest) -> String:
    """The file of the tree `tree`, if it is an image: what the mount reads
    to serve the tree."""
    return String(tree_dir(root, tree), "/", IMAGE)


def placements_dir(root: String) -> String:
    """The `placements` directory of the cache directory `root`."""
    return String(root, "/", PLACEMENTS)


def placement_file(root: String, id: PlacementId) -> String:
    """The file of the placement `id`."""
    return String(placements_dir(root), "/", id.as_str())


def write_new(path: String, bytes: Span[UInt8, _]) raises:
    """Writes `bytes` to `path` by writing `<path>.new` and renaming it over
    `path` in one step, so a reader sees the old file or the new one. A
    failure of either raises `TreeFilesError: <path>: <the system's text>`.
    After a success nothing is left beside `path`."""
    var beside = String(path, ".new")
    try:
        var fd = RawWriteFd.open_truncate(beside)
        fd.write_bytes(bytes)
        fd.close()
    except e:
        raise Error(String("TreeFilesError: ", path, ": ", String(e)))
    try:
        renameat(at_cwd(), beside, at_cwd(), path)
    except e:
        raise Error(String("TreeFilesError: ", path, ": ", String(e)))


# ---- the reasons a file does not read ---------------------------------------


struct Corrupt(Copyable, Equatable, Movable, Writable):
    """Why a file of the store does not read: one of the Rust release's
    reasons (`truncated`, `bad magic`, `unsupported version`, `the records are
    not the length the index says`, `a pack key that is not UTF-8`, `the
    digests are not in order`, `a source names a pack that is not listed`,
    `bytes after the last source`). It writes the reason."""

    var reason: String

    def __init__(out self, reason: String):
        self.reason = reason

    def __eq__(self, other: Corrupt) -> Bool:
        return self.reason == other.reason

    def __ne__(self, other: Corrupt) -> Bool:
        return self.reason != other.reason

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.reason)


def _take(bytes: Span[UInt8, _], mut pos: Int, count: Int) raises Corrupt -> Int:
    """The position of the next `count` bytes, moving `pos` past them; the
    file is `truncated` when they are not there."""
    if count > len(bytes) - pos:
        raise Corrupt("truncated")
    var at = pos
    pos += count
    return at


def _u32(bytes: Span[UInt8, _], mut pos: Int) raises Corrupt -> UInt32:
    var at = _take(bytes, pos, 4)
    var out = UInt32(0)
    for i in range(4):
        out = (out << 8) | UInt32(bytes[at + i])
    return out


def _u64(bytes: Span[UInt8, _], mut pos: Int) raises Corrupt -> UInt64:
    var at = _take(bytes, pos, 8)
    var out = UInt64(0)
    for i in range(8):
        out = (out << 8) | UInt64(bytes[at + i])
    return out


def _digest(bytes: Span[UInt8, _], mut pos: Int) raises Corrupt -> TreeDigest:
    var at = _take(bytes, pos, _DIGEST_BYTES)
    return TreeDigest.from_bytes(bytes[at : at + _DIGEST_BYTES]).value()


def _header(bytes: Span[UInt8, _], mut pos: Int, magic: StaticString) raises Corrupt:
    """Reads the magic and the version byte."""
    var at = _take(bytes, pos, 4)
    var want = String(magic)
    var m = want.as_bytes()
    for i in range(4):
        if bytes[at + i] != m[i]:
            raise Corrupt("bad magic")
    var version = _take(bytes, pos, 1)
    if bytes[version] != VERSION:
        raise Corrupt("unsupported version")


def _put_u32(mut out: List[UInt8], value: UInt32):
    for i in range(4):
        out.append(UInt8((value >> UInt32(24 - 8 * i)) & 0xFF))


def _put_u64(mut out: List[UInt8], value: UInt64):
    for i in range(8):
        out.append(UInt8((value >> UInt64(56 - 8 * i)) & 0xFF))


def _put_text(mut out: List[UInt8], text: String):
    out.extend(text.as_bytes())


# ---- the records file -------------------------------------------------------


@fieldwise_init
struct Place(Copyable, Equatable, ImplicitlyCopyable, Movable):
    """Where a record is in a records file."""

    # The first byte of the record in the file.
    var offset: UInt64
    # Its length.
    var len: UInt32

    def __eq__(self, other: Place) -> Bool:
        return self.offset == other.offset and self.len == other.len


@fieldwise_init
struct Placed(Copyable, Equatable, Movable):
    """One line of a records file's index: the digest a record is named by and
    where it is."""

    var digest: TreeDigest
    var place: Place

    def __eq__(self, other: Placed) -> Bool:
        return self.digest == other.digest and self.place == other.place


@fieldwise_init
struct EncodedRecords(Movable):
    """The bytes of a records file, and where each record is in them."""

    var bytes: List[UInt8]
    var places: List[Placed]


def encode_records(records: List[BuiltRecord]) -> EncodedRecords:
    """The bytes of the records file of a tree: its directory records, each
    with the digest it is named by, as an index and then the bodies in the
    order of the index; and where each record is in those bytes."""
    var bodies = List[List[UInt8]](capacity=len(records))
    for i in range(len(records)):
        bodies.append(records[i].record.encode())
    var out = List[UInt8]()
    out.extend(String(RECORDS_MAGIC).as_bytes())
    out.append(VERSION)
    _put_u32(out, UInt32(len(records)))
    for i in range(len(records)):
        out.extend(records[i].digest.to_bytes())
        _put_u32(out, UInt32(len(bodies[i])))
    var places = List[Placed](capacity=len(records))
    for i in range(len(records)):
        places.append(Placed(records[i].digest, Place(UInt64(len(out)), UInt32(len(bodies[i])))))
        out.extend(Span(bodies[i]))
    return EncodedRecords(out^, places^)


def parse_records(bytes: Span[UInt8, _]) raises Corrupt -> List[Placed]:
    """The index of a records file: the digest each record is named by and
    where it is. The file holds exactly the bodies the index says. The checks
    run in this order: magic and version, the count (refused `truncated` when
    the file cannot hold that many 36-byte index entries, before any list is
    made), the index, then the total length."""
    var pos = 0
    _header(bytes, pos, RECORDS_MAGIC)
    var count = Int(_u32(bytes, pos))
    if count > (len(bytes) - pos) // _INDEX_ENTRY_BYTES:
        raise Corrupt("truncated")
    var index = List[Placed](capacity=count)
    var offset = UInt64(pos + count * _INDEX_ENTRY_BYTES)
    for _ in range(count):
        var digest = _digest(bytes, pos)
        var length = _u32(bytes, pos)
        index.append(Placed(digest, Place(offset, length)))
        offset += UInt64(length)
    if offset != UInt64(len(bytes)):
        raise Corrupt("the records are not the length the index says")
    return index^


# ---- the sources file -------------------------------------------------------


@fieldwise_init
struct Source(Copyable, Equatable, ImplicitlyCopyable, Movable):
    """Where the bytes of a file are: a range of an object."""

    # The file's length.
    var size: UInt64
    # Which of the packs of `Sources` holds the bytes.
    var pack: UInt32
    # The offset of the first byte in the pack.
    var offset: UInt64

    def __eq__(self, other: Source) -> Bool:
        return self.size == other.size and self.pack == other.pack and self.offset == other.offset


@fieldwise_init
struct SourceFile(Copyable, Equatable, Movable):
    """The source of the files whose bytes have the SHA-256 `sha256`."""

    var sha256: TreeDigest
    var source: Source

    def __eq__(self, other: SourceFile) -> Bool:
        return self.sha256 == other.sha256 and self.source == other.source


def digest_order(a: TreeDigest, b: TreeDigest) -> Int:
    """-1, 0 or 1 as `a` sorts before, equal to or after `b`, bytewise."""
    for i in range(_DIGEST_BYTES):
        if a.byte(i) < b.byte(i):
            return -1
        if a.byte(i) > b.byte(i):
            return 1
    return 0


struct Sources(Copyable, Equatable, Movable):
    """The sources of the files of one tree, by the SHA-256 of their bytes: a
    file's bytes are the same wherever they are, so one source serves every
    file of the digest. `files` is in strictly ascending order of digest,
    bytewise, as the file holds them."""

    # The keys of the objects that hold the bytes.
    var packs: List[String]
    # Each file's source, ascending by digest.
    var files: List[SourceFile]

    def __init__(out self):
        self.packs = List[String]()
        self.files = List[SourceFile]()

    def __init__(out self, var packs: List[String], var files: List[SourceFile]):
        self.packs = packs^
        self.files = files^

    def get(self, sha256: TreeDigest) -> Optional[Source]:
        """The source of the files with the SHA-256 `sha256`, if any."""
        var lo = 0
        var hi = len(self.files)
        while lo < hi:
            var mid = (lo + hi) // 2
            var order = digest_order(self.files[mid].sha256, sha256)
            if order == 0:
                return self.files[mid].source
            if order < 0:
                lo = mid + 1
            else:
                hi = mid
        return None

    def encode(self) -> List[UInt8]:
        """The bytes of the sources file: the packs, then the files in the
        order of their digests."""
        var out = List[UInt8]()
        out.extend(String(SOURCES_MAGIC).as_bytes())
        out.append(VERSION)
        _put_u32(out, UInt32(len(self.packs)))
        for i in range(len(self.packs)):
            var key = self.packs[i].as_bytes()
            _put_u32(out, UInt32(len(key)))
            out.extend(key)
        _put_u32(out, UInt32(len(self.files)))
        for i in range(len(self.files)):
            out.extend(self.files[i].sha256.to_bytes())
            _put_u64(out, self.files[i].source.size)
            _put_u32(out, self.files[i].source.pack)
            _put_u64(out, self.files[i].source.offset)
        return out^

    @staticmethod
    def parse(bytes: Span[UInt8, _]) raises Corrupt -> Sources:
        """Reads a sources file: the digests strictly ascending, each pack
        named by a file in range, nothing after the last. A pack key is
        refused unless it is UTF-8 as Rust's `str::from_utf8` reads it."""
        var pos = 0
        _header(bytes, pos, SOURCES_MAGIC)
        var count = _u32(bytes, pos)
        var packs = List[String]()
        for _ in range(Int(count)):
            var length = Int(_u32(bytes, pos))
            var at = _take(bytes, pos, length)
            var key = bytes[at : at + length]
            if not _valid_utf8(key):
                raise Corrupt("a pack key that is not UTF-8")
            packs.append(String(unsafe_from_utf8=key))
        var file_count = _u32(bytes, pos)
        var files = List[SourceFile]()
        for _ in range(Int(file_count)):
            var sha256 = _digest(bytes, pos)
            var size = _u64(bytes, pos)
            var pack = _u32(bytes, pos)
            var offset = _u64(bytes, pos)
            if len(files) > 0 and digest_order(files[len(files) - 1].sha256, sha256) >= 0:
                raise Corrupt("the digests are not in order")
            if Int(pack) >= len(packs):
                raise Corrupt("a source names a pack that is not listed")
            files.append(SourceFile(sha256, Source(size, pack, offset)))
        if pos != len(bytes):
            raise Corrupt("bytes after the last source")
        return Sources(packs^, files^)

    def __eq__(self, other: Sources) -> Bool:
        if len(self.packs) != len(other.packs) or len(self.files) != len(other.files):
            return False
        for i in range(len(self.packs)):
            if self.packs[i] != other.packs[i]:
                return False
        for i in range(len(self.files)):
            if self.files[i] != other.files[i]:
                return False
        return True

    def __ne__(self, other: Sources) -> Bool:
        return not self == other


def _by_digest(var items: List[SourceFile]) -> List[SourceFile]:
    """`items` ascending by digest (a bottom-up merge sort; the digests are
    distinct)."""
    var n = len(items)
    var width = 1
    while width < n:
        var out = List[SourceFile](capacity=n)
        var lo = 0
        while lo < n:
            var mid = min(lo + width, n)
            var hi = min(lo + 2 * width, n)
            var i = lo
            var j = mid
            while i < mid and j < hi:
                if digest_order(items[j].sha256, items[i].sha256) < 0:
                    out.append(items[j].copy())
                    j += 1
                else:
                    out.append(items[i].copy())
                    i += 1
            while i < mid:
                out.append(items[i].copy())
                i += 1
            while j < hi:
                out.append(items[j].copy())
                j += 1
            lo += 2 * width
        items = out^
        width *= 2
    return items^


def sources_of(objects_prefix: String, files: List[BuiltFile]) -> Sources:
    """The packs of `files`, and where each file's bytes are in them. A file
    with no source is the whole object `<objects_prefix><sha256 hex>`, at
    offset 0; one of size 0 has no bytes to fetch and is left out. Packs are
    numbered in the order of their first appearance in `files` (which
    `build_tree` gives sorted by path), and the first source of a digest wins:
    a later file of the same digest adds its pack, if new, and no source."""
    var packs = List[String]()
    var pack_of = Dict[String, UInt32]()
    var seen = Set[String]()
    var entries = List[SourceFile]()
    for i in range(len(files)):
        if files[i].size == 0:
            continue
        var key = String()
        var offset = UInt64(0)
        if files[i].source:
            key = files[i].source.value().key
            offset = files[i].source.value().offset
        else:
            key = String(objects_prefix, files[i].sha256.hex())
        var pack = UInt32(len(packs))
        var known = pack_of.get(key)
        if known:
            pack = known.value()
        else:
            packs.append(key)
            pack_of[key] = pack
        var hex = files[i].sha256.hex()
        if hex not in seen:
            seen.add(hex)
            entries.append(SourceFile(files[i].sha256, Source(files[i].size, pack, offset)))
    return Sources(packs^, _by_digest(entries^))


# ---- the placement file -----------------------------------------------------


struct At(Copyable, Movable):
    """One location in the JSON of a placement, as written: an `interface`
    (`s3` or `fs`) and the members of it, `bucket` and `prefix` or `path`
    (the others empty). It is not yet a `Location`: the reader's next step,
    `location()`, can refuse it."""

    var interface: String
    var bucket: String
    var prefix: String
    var path: String

    def __init__(
        out self,
        var interface: String,
        var bucket: String,
        var prefix: String,
        var path: String,
    ):
        self.interface = interface^
        self.bucket = bucket^
        self.prefix = prefix^
        self.path = path^

    @staticmethod
    def of(location: Location) -> At:
        """The location written."""
        if location.is_s3():
            return At(String("s3"), location.bucket(), location.prefix(), String())
        return At(String("fs"), String(), String(), location.path())

    def location(self) raises LocationError -> Location:
        """The location, if what was written is one: `LocationError` when
        not."""
        if self.interface == "s3":
            return Location.s3(self.bucket, self.prefix)
        return Location.fs(self.path)


struct PlacementFile(Copyable, Movable):
    """The JSON of a placement's file. A member a later release adds is
    ignored."""

    # The version of the file: 1.
    var v: UInt32
    # The digest of the tree placed, as written.
    var tree: String
    # The locations.
    var at: List[At]
    # When the placement was first made, in milliseconds since the Unix epoch.
    var created_ms: UInt64
    # When the lease ends, in milliseconds since the Unix epoch.
    var expires_ms: UInt64

    def __init__(
        out self,
        v: UInt32,
        var tree: String,
        var at: List[At],
        created_ms: UInt64,
        expires_ms: UInt64,
    ):
        self.v = v
        self.tree = tree^
        self.at = at^
        self.created_ms = created_ms
        self.expires_ms = expires_ms


def encode_placement(
    tree: TreeDigest, at: List[Location], created_ms: UInt64, expires_ms: UInt64
) -> String:
    """The bytes of a placement's file, as `serde_json::to_vec` writes the
    Rust release's `PlacementFile`: compact, the members in order `v`, `tree`,
    `at` (each entry `interface` then its members), `created_ms`,
    `expires_ms`; strings escaped as serde_json escapes them."""
    var out = List[UInt8]()
    _put_text(out, '{"v":1,"tree":')
    write_json_string(out, tree.hex())
    _put_text(out, ',"at":[')
    for i in range(len(at)):
        if i > 0:
            _put_text(out, ",")
        if at[i].is_s3():
            _put_text(out, '{"interface":"s3","bucket":')
            write_json_string(out, at[i].bucket())
            _put_text(out, ',"prefix":')
            write_json_string(out, at[i].prefix())
        else:
            _put_text(out, '{"interface":"fs","path":')
            write_json_string(out, at[i].path())
        _put_text(out, "}")
    _put_text(out, '],"created_ms":')
    write_u64_dec(out, created_ms)
    _put_text(out, ',"expires_ms":')
    write_u64_dec(out, expires_ms)
    _put_text(out, "}")
    return String(unsafe_from_utf8=Span(out))


def _unread(why: String) -> Error:
    return Error(String("PlacementFileError: ", why))


def _refuse_twice(doc: JsonValue, name: String, where: String) raises:
    """Refuse the member `name` given twice (serde: duplicate field)."""
    var seen = 0
    for i in range(doc.num_members()):
        if doc.key_at(i) == name:
            seen += 1
    if seen > 1:
        raise _unread(String("duplicate field `", name, "` ", where))


def _member(doc: JsonValue, name: String, where: String) raises -> JsonValue:
    if not doc.has(name):
        raise _unread(String("missing field `", name, "` ", where))
    return doc.get(name)


def _text(doc: JsonValue, name: String, where: String) raises -> String:
    var value = _member(doc, name, where)
    if not value.is_string():
        raise _unread(String("field `", name, "` is not a string ", where))
    return value.as_string()


def _unsigned(doc: JsonValue, name: String, limit: UInt64, where: String) raises -> UInt64:
    """The member `name` as an integer of 0 to `limit`: a JSON integer, never
    a string, a fraction or an exponent."""
    var value = _member(doc, name, where)
    var refusal = String("field `", name, "` is not an unsigned integer in range ", where)
    if not value.is_integral_number():
        raise _unread(refusal)
    var number = UInt64(0)
    try:
        number = value.as_uint64()
    except:
        raise _unread(refusal)
    if number > limit:
        raise _unread(refusal)
    return number


def _at_entry(entry: JsonValue, index: Int) raises -> At:
    var where = String("of at[", index, "]")
    if not entry.is_object():
        raise _unread(String("at[", index, "] is not an object"))
    _refuse_twice(entry, "interface", where)
    var interface = _text(entry, "interface", where)
    if interface == "s3":
        _refuse_twice(entry, "bucket", where)
        _refuse_twice(entry, "prefix", where)
        return At(
            interface^,
            _text(entry, "bucket", where),
            _text(entry, "prefix", where),
            String(),
        )
    if interface == "fs":
        _refuse_twice(entry, "path", where)
        return At(interface^, String(), String(), _text(entry, "path", where))
    raise _unread(String("at[", index, "] has an unknown interface"))


def decode_placement(bytes: Span[UInt8, _]) raises -> Optional[PlacementFile]:
    """Reads a placement's file as serde_json reads the Rust release's
    `PlacementFile`: the top level is an object; `v` (a u32), `tree` (a
    string), `at` (an array of objects, each with an `interface` of `s3`, and
    `bucket` and `prefix` strings, or `fs`, and a `path` string),
    `created_ms` and `expires_ms` (u64) are all required, each given once; a
    member it does not know, at the top or in an `at` entry, is ignored.

    Every member is typed before `v` is looked at: a file of `v` other than 1
    whose members all type is none (left where it is, not read), and one that
    does not type raises `PlacementFileError: <what did not read>`. Turning
    `at` into `Location`s, which can refuse, is the reader's next step."""
    var raw = List[UInt8]()
    raw.extend(bytes)
    var doc = JsonValue()
    try:
        doc = parse_json_bytes(raw)
    except e:
        raise _unread(String("not JSON: ", String(e)))
    if not doc.is_object():
        raise _unread("not a JSON object")
    var top = String("of the file")
    _refuse_twice(doc, "v", top)
    _refuse_twice(doc, "tree", top)
    _refuse_twice(doc, "at", top)
    _refuse_twice(doc, "created_ms", top)
    _refuse_twice(doc, "expires_ms", top)
    var v = UInt32(_unsigned(doc, "v", UInt64(UInt32.MAX), top))
    var tree = _text(doc, "tree", top)
    var list = _member(doc, "at", top)
    if not list.is_array():
        raise _unread("field `at` is not an array of the file")
    var at = List[At]()
    for i in range(list.array_len()):
        at.append(_at_entry(list.element_at(i), i))
    var created_ms = _unsigned(doc, "created_ms", UInt64.MAX, top)
    var expires_ms = _unsigned(doc, "expires_ms", UInt64.MAX, top)
    if v != 1:
        return None
    return PlacementFile(v, tree^, at^, created_ms, expires_ms)
