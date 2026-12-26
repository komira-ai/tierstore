# =============================================================================
# tree_location.mojo: where a tree appears, the table that finds the
# placement a key falls under, and the id of a placement (the Rust release's
# crates/tierstore/src/server/local_cache/trees/location.rs).
#
# A location is a bucket and key prefix of the S3 front, or a path of names
# under the mount of `tierstore fs`. The table is keyed by one string for each
# location, its interface, its bucket and its prefix ending in `/`:
#
#   - an S3 location `b`, `jobs/1/` is the key `s3\0b\0jobs/1/`;
#   - an fs location `jobs/2` is the key `fs\0\0jobs/2/`.
#
# So "this key falls under a placement" is the test of the key's own `/`
# boundaries, a handful of lookups, and "another placement is equal to, inside
# or around this location" is the test of one prefix and one range.
#
# The id of a placement is the first 16 bytes, in lower-case hex, of the
# SHA-256 of the tree's 32 bytes followed, for each location key in ascending
# byte order, by the key's length as a u64 in big-endian and the key's bytes
# (docs/stored-formats.md, "Tree store files"): the same tree at the same
# locations, in any order, is the same placement.
#
# A location that is refused raises a `LocationError`, whose text is the Rust
# release's, word for word.
# =============================================================================

from containers.sorted_map import SortedMap
from crypto import hex_lower_array_32, sha256
from tstr_codec import TreeDigest

comptime MAX_KEY_BYTES = 1024
"""The longest key of S3, in bytes."""

comptime MOUNT_TREES: StaticString = "trees"
comptime MOUNT_VIEWS: StaticString = "views"
comptime MOUNT_PUT: StaticString = "put"

comptime _SLASH: UInt8 = 47
comptime _NUL: UInt8 = 0


struct LocationError(Copyable, Equatable, Movable, Writable):
    """Why a location was refused. It writes the Rust release's text:
    `bad location: ...`."""

    var _kind: UInt8

    def __init__(out self, *, kind: UInt8):
        self._kind = kind

    @staticmethod
    def bucket() -> LocationError:
        """The bucket is empty or has a `/` or a NUL."""
        return LocationError(kind=UInt8(0))

    @staticmethod
    def prefix() -> LocationError:
        """The prefix of an S3 location is empty, does not end in `/`, has a
        NUL, begins with `/`, or is longer than a key can be."""
        return LocationError(kind=UInt8(1))

    @staticmethod
    def path() -> LocationError:
        """A path of the mount that has no name, an invalid one, or one of
        the mount's own first."""
        return LocationError(kind=UInt8(2))

    def __eq__(self, other: LocationError) -> Bool:
        return self._kind == other._kind

    def __ne__(self, other: LocationError) -> Bool:
        return self._kind != other._kind

    def write_to[W: Writer](self, mut writer: W):
        if self._kind == 0:
            writer.write("bad location: the bucket is empty or has a / or a NUL")
        elif self._kind == 1:
            writer.write("bad location: a prefix is not empty, begins not with /, ends in / and is at most 1024 bytes")
        else:
            writer.write("bad location: a path is names of the usual rules, none of trees, views or put first")


def is_valid_name(name: Span[UInt8, _]) -> Bool:
    """Whether `name` is one name of a tree's path: not empty, not `.` or
    `..`, and with no `/` and no NUL (`is_valid_name` of tree_manifest.rs)."""
    var n = len(name)
    if n == 0:
        return False
    if n == 1 and name[0] == 46:
        return False
    if n == 2 and name[0] == 46 and name[1] == 46:
        return False
    for i in range(n):
        if name[i] == _SLASH or name[i] == _NUL:
            return False
    return True


def _same_bytes(a: Span[UInt8, _], text: String) -> Bool:
    var b = text.as_bytes()
    if len(a) != len(b):
        return False
    for i in range(len(a)):
        if a[i] != b[i]:
            return False
    return True


def _path_reads(path: String) -> Bool:
    """Whether `path` is names of the usual rules joined by `/`, none of the
    mount's own directories first."""
    var bytes = path.as_bytes()
    var n = len(bytes)
    var start = 0
    var first = True
    for i in range(n + 1):
        if i < n and bytes[i] != _SLASH:
            continue
        var name = bytes[start:i]
        if not is_valid_name(name):
            return False
        if first and (
            _same_bytes(name, String(MOUNT_TREES))
            or _same_bytes(name, String(MOUNT_VIEWS))
            or _same_bytes(name, String(MOUNT_PUT))
        ):
            return False
        first = False
        start = i + 1
    return True


struct Location(Copyable, Equatable, Movable, Writable):
    """A place a tree appears at: the keys under `prefix` of the bucket
    `bucket` of the S3 front, or the path `path` under the mount of
    `tierstore fs` (names joined by `/`, no `/` at either end). Made by
    `Location.s3` and `Location.fs`, which refuse what is not a location."""

    var _is_s3: Bool
    var _bucket: String
    var _prefix: String
    var _path: String

    def __init__(out self, *, is_s3: Bool, var bucket: String, var prefix: String, var path: String):
        self._is_s3 = is_s3
        self._bucket = bucket^
        self._prefix = prefix^
        self._path = path^

    @staticmethod
    def s3(bucket: String, prefix: String) raises LocationError -> Location:
        """An S3 location: `bucket` is not empty and has no `/` or NUL;
        `prefix` ends in `/`, does not begin with one, has no NUL and is at
        most 1024 bytes. Raises `LocationError` for the bucket or the
        prefix."""
        var b = bucket.as_bytes()
        if len(b) == 0:
            raise LocationError.bucket()
        for i in range(len(b)):
            if b[i] == _SLASH or b[i] == _NUL:
                raise LocationError.bucket()
        var p = prefix.as_bytes()
        var bad = len(p) > MAX_KEY_BYTES or len(p) == 0 or p[len(p) - 1] != _SLASH or p[0] == _SLASH
        if not bad:
            for i in range(len(p)):
                if p[i] == _NUL:
                    bad = True
                    break
        if bad:
            raise LocationError.prefix()
        return Location(is_s3=True, bucket=bucket, prefix=prefix, path=String())

    @staticmethod
    def fs(path: String) raises LocationError -> Location:
        """A location under the mount: names of the usual rules (not empty,
        not `.` or `..`, no `/` or NUL) joined by `/`, none of `trees`,
        `views` or `put` first. Raises `LocationError`."""
        if not _path_reads(path):
            raise LocationError.path()
        return Location(is_s3=False, bucket=String(), prefix=String(), path=path)

    def is_s3(self) -> Bool:
        """Whether this is an S3 location (else an fs one)."""
        return self._is_s3

    def bucket(self) -> String:
        """The bucket of an S3 location (empty for an fs one)."""
        return self._bucket

    def prefix(self) -> String:
        """The key prefix of an S3 location, ending in `/` (empty for an fs
        one)."""
        return self._prefix

    def path(self) -> String:
        """The path of an fs location (empty for an S3 one)."""
        return self._path

    def key(self) -> String:
        """The key of the location in the table of a node: its interface,
        bucket and prefix, `s3\\0<bucket>\\0<prefix>`, or for an fs location
        `fs\\0\\0<path>/`."""
        var nul = chr(0)
        if self._is_s3:
            return String("s3", nul, self._bucket, nul, self._prefix)
        return String("fs", nul, nul, self._path, "/")

    def __eq__(self, other: Location) -> Bool:
        return (
            self._is_s3 == other._is_s3
            and self._bucket == other._bucket
            and self._prefix == other._prefix
            and self._path == other._path
        )

    def __ne__(self, other: Location) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`s3 <bucket>/<prefix>` or `fs <path>`."""
        if self._is_s3:
            writer.write("s3 ", self._bucket, "/", self._prefix)
        else:
            writer.write("fs ", self._path)


def _put_u64_be(mut out: List[UInt8], value: UInt64):
    for i in range(8):
        out.append(UInt8((value >> UInt64(56 - 8 * i)) & 0xFF))


def _sorted_keys(locations: List[Location]) -> List[String]:
    """The keys of `locations`, ascending bytewise."""
    var keys = List[String](capacity=len(locations))
    for i in range(len(locations)):
        keys.append(locations[i].key())
    for i in range(1, len(keys)):
        var j = i
        while j > 0 and keys[j] < keys[j - 1]:
            var a = keys[j].copy()
            var b = keys[j - 1].copy()
            keys[j] = b^
            keys[j - 1] = a^
            j -= 1
    return keys^


struct PlacementId(Comparable, Copyable, Equatable, Movable, Writable):
    """The identity of a placement: a tree at a set of locations, thirty-two
    lower-case hex digits. The same tree at the same locations is the same
    placement, so a create of it again is a refresh. Ordered by its text."""

    var _text: String

    def __init__(out self, *, text: String):
        """The id whose text is `text`, unchecked: for a text that
        `PlacementId.parse` or `PlacementId.of` made, and for tests."""
        self._text = text

    def as_str(self) -> String:
        """The thirty-two lower-case hex digits of the id."""
        return self._text

    @staticmethod
    def of(tree: TreeDigest, locations: List[Location]) -> PlacementId:
        """The id of `tree` at `locations`, whatever their order."""
        var keys = _sorted_keys(locations)
        var buf = tree.to_bytes()
        for i in range(len(keys)):
            var key = keys[i].as_bytes()
            _put_u64_be(buf, UInt64(len(key)))
            buf.extend(key)
        var digest = hex_lower_array_32(sha256(Span(buf)))
        return PlacementId(text=String(digest[byte=0:32]))

    @staticmethod
    def parse(text: String) -> Optional[PlacementId]:
        """Reads thirty-two lower-case hex digits; anything else is none."""
        var b = text.as_bytes()
        if len(b) != 32:
            return None
        for i in range(32):
            var digit = b[i] >= 48 and b[i] <= 57
            var letter = b[i] >= 97 and b[i] <= 102
            if not digit and not letter:
                return None
        return PlacementId(text=text)

    def __eq__(self, other: PlacementId) -> Bool:
        return self._text == other._text

    def __ne__(self, other: PlacementId) -> Bool:
        return self._text != other._text

    def __lt__(self, other: PlacementId) -> Bool:
        return self._text < other._text

    def __le__(self, other: PlacementId) -> Bool:
        return self._text <= other._text

    def __gt__(self, other: PlacementId) -> Bool:
        return self._text > other._text

    def __ge__(self, other: PlacementId) -> Bool:
        return self._text >= other._text

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self._text)


@fieldwise_init
struct Located(Copyable, Movable):
    """The placement a bucket and key, or a mount path, fall under."""

    # The placement.
    var placement: PlacementId
    # The tree it places.
    var tree: TreeDigest
    # The path below the root of the tree: empty for the root itself; no `/`
    # at its start.
    var path: String


comptime LocationTable = SortedMap[String, PlacementId]
"""The table of the locations of a node, keyed by `Location.key()`. Its
capacity is fixed when it is made."""


struct Meets(Copyable, Movable):
    """How a new location meets a placement already in the table: the same
    location (`is_equal`), or inside or around the location of the
    placement."""

    var _equal: Bool
    # The placement met.
    var placement: PlacementId

    def __init__(out self, *, equal: Bool, var placement: PlacementId):
        self._equal = equal
        self.placement = placement^

    @staticmethod
    def equal(var placement: PlacementId) -> Meets:
        """The same location as `placement`'s."""
        return Meets(equal=True, placement=placement^)

    @staticmethod
    def overlaps(var placement: PlacementId) -> Meets:
        """Inside, or around, the location of `placement`."""
        return Meets(equal=False, placement=placement^)

    def is_equal(self) -> Bool:
        """Whether the location is the same (else it overlaps)."""
        return self._equal


def meets(mut table: LocationTable, key: String) raises -> Optional[Meets]:
    """Which placement of `table`, if any, `key` (a `Location.key()`) is equal
    to, inside or around: equal is a held key that is `key`; around is a held
    key that is a prefix of `key` ending at one of its `/`; inside is the
    first held key not below `key` when it begins with `key`. The three are
    tried in that order. `table` is `mut` because the range of the third test
    is opened and closed on it; it is left as it was."""
    var equal = table.get(key)
    if equal:
        return Meets.equal(equal.take())
    var bytes = key.as_bytes()
    for at in range(len(bytes)):
        if bytes[at] == _SLASH:
            var around = table.get(String(key[byte=0 : at + 1]))
            if around:
                return Meets.overlaps(around.take())
    var cursor = table.open_range_from(key)
    var held = String()
    var found = Optional[PlacementId]()
    try:
        if table.next(cursor):
            held = table.key(cursor)
            found = table.value(cursor)
    except e:
        table.close_range(cursor^)
        raise e^
    table.close_range(cursor^)
    if found and held.startswith(key):
        return Meets.overlaps(found.take())
    return None


struct Under(Copyable, Movable):
    """The placement a key falls under and what is left of the key below
    it."""

    var placement: PlacementId
    # The rest of the key after the placement's prefix: empty for the prefix
    # itself.
    var rest: String

    def __init__(out self, var placement: PlacementId, var rest: String):
        self.placement = placement^
        self.rest = rest^


def under(table: LocationTable, scope: String, rest: String) -> Optional[Under]:
    """The placement `table` has for the key `rest` under `scope`
    (`s3\\0<bucket>\\0` or `fs\\0\\0`), and what is left of `rest` below it:
    the first `/` of `rest`, going from the start, at which `scope` and the
    key so far is a held key. `rest` that is the prefix itself leaves an
    empty rest; a key that only begins with the prefix's letters finds
    nothing."""
    var bytes = rest.as_bytes()
    for at in range(len(bytes)):
        if bytes[at] == _SLASH:
            var held = table.get(String(scope, rest[byte=0 : at + 1]))
            if held:
                return Under(held.take(), String(rest[byte = at + 1 :]))
    return None
