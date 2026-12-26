# =============================================================================
# saved_index.mojo: the saved index of the cache directory, read.
#
# `<cache>/index` is what the holder of the cache directory writes of its
# index (docs/stored-formats.md, "Cache saved index"), so that a start loads one
# file instead of reading every object's files. It is JSON lines:
#
#   - the header `{"format":"tierstore-cache-index","version":1,"stage":...}`;
#     `stage` is `[device, inode, seconds, nanoseconds]`, the stamp of the
#     directory `.stage/` read before the entries were taken, or absent/null;
#   - one line for each entry, the least recently used first:
#     `{"whole":{"hex","size","tag","modified","origin"?,"seed"?}}` for an
#     object of `obj/`, or `{"extents":{"hex","key","size","tag","modified",
#     "extents":[[offset,length],...]}}` for an entry by extents;
#   - the end line `{"end":{"entries":<n>,"sha256":"<hex>"}}`: the number of
#     entry lines and the SHA-256 of every byte before the end line.
#
# This module only READS the file. An entry by extents is read and checked
# exactly as the Rust release checks it (a bad one makes the file not load),
# counted in `SavedIndex.extents` and not kept: this cache has no `extents-v1/`.
# A file loads only if the stamp of `.stage/` is the one it says: every fill
# makes and removes a file there, so another stamp means a fill ran since.
#
# The Rust release reads each line with serde. This reader refuses and accepts
# the same lines, for these cases:
#
#   - text that is not JSON, or a line that is not a JSON object, does not
#     read (serde would also read a struct from a positional array, a form no
#     release writes; this reader refuses it);
#   - a member of the struct that is missing and has no default (`hex`,
#     `size`, `tag`, `modified`, and for an entry by extents `key` and
#     `extents`; in the header `format` and `version`; in the end line
#     `entries` and `sha256`) does not read;
#   - a member of another type does not read: a u64 is a JSON integer from 0
#     to UInt64.MAX (never a string, a fraction, an exponent or a negative
#     number), `version` a u32, a stamp's seconds and nanoseconds an i64, a
#     pair of an entry by extents an array of exactly two u64, a stamp an
#     array of exactly four numbers;
#   - a member of the struct given twice does not read; a member the struct
#     does not know is ignored, even twice, and so is a line of a kind it does
#     not know (it is counted);
#   - `origin` is `"object"` or `"span"`; `origin` and `seed` may be left out
#     (`object`, 0), but a `null` for them does not read, as serde reads
#     `null` only for an `Option` member: these are `stage` of the header and
#     `whole`, `extents` and `end` of a line, where `null` is as absent;
#   - a line with both `whole` and `extents` is the whole one (the extents are
#     typed, as serde types them, and not checked);
#   - an empty line between lines is not counted and not read.
#
# The reason of a file that is not loaded is raised word for word as the Rust
# release words it, after `SavedIndexError: `. A name in a reason is quoted as
# Rust's `{:?}` quotes a string where the name is ASCII: `"`, `\`, newline,
# return, tab and NUL are escaped, other control characters and DEL as
# `\u{..}`. Text outside ASCII is kept as it is, where Rust escapes the
# characters it does not print (U+0085, U+200B and the like): such a name is
# refused all the same, in other words.
#
# Where this reader is not serde's, each case refused or loaded alike:
#   - `stage_stamp` and the look for the file use `lstat`, where Rust follows
#     a symbolic link: a `.stage` that is a link has another stamp (the file is
#     not loaded, and the directory is read), and an `index` that is a
#     dangling link cannot be read rather than being none (not loaded either);
#   - a number written `-0` reads as 0 here, where serde refuses it for an
#     integer member.
# =============================================================================

from crypto import hex_lower_array_32, sha256
from json import JsonValue, parse_json_bytes
from libc.path_calls import lstat

from .obj_index import ObjEntry, ObjIndex
from .sidecar import Origin

comptime SAVED_INDEX = "index"
comptime INDEX_FORMAT = "tierstore-cache-index"
comptime INDEX_VERSION: UInt32 = 1

comptime _STAGE_DIR = ".stage"
comptime _PREFIX = "SavedIndexError: "
comptime _UNREAD = "unreadable"
comptime _U32_MAX: UInt64 = 4294967295
comptime _NEWLINE: UInt8 = 10


@fieldwise_init
struct DirStamp(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The stamp of a directory: its device, its inode, and the seconds and
    nanoseconds of its last change. The file writes it as the JSON array
    `[device, inode, seconds, nanoseconds]`."""

    var device: UInt64
    var inode: UInt64
    var seconds: Int64
    var nanos: Int64

    def __eq__(self, other: DirStamp) -> Bool:
        return (
            self.device == other.device
            and self.inode == other.inode
            and self.seconds == other.seconds
            and self.nanos == other.nanos
        )

    def __ne__(self, other: DirStamp) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The array the file holds."""
        writer.write("[", self.device, ",", self.inode, ",", self.seconds, ",", self.nanos, "]")


def stage_stamp(cache_dir: String) -> Optional[DirStamp]:
    """The stamp of `<cache_dir>/.stage`; none if it cannot be read."""
    try:
        var found = lstat(String(cache_dir, "/", _STAGE_DIR))
        if not found:
            return None
        var facts = found.value()
        var second = 1_000_000_000
        return DirStamp(
            UInt64(facts.device),
            UInt64(facts.inode),
            Int64(facts.mtime_ns // second),
            Int64(facts.mtime_ns % second),
        )
    except:
        return None


struct SavedIndex(Movable):
    """A file that reads whole."""

    var stage: Optional[DirStamp]
    """The stamp of `.stage/` it was written with."""
    var wholes: List[ObjEntry]
    """Its objects of `obj/`, the least recently used first, unverified, each
    with the `seed` of its line."""
    var extents: Int
    """The entries by extents it holds: read and checked, not kept."""

    def __init__(out self, var stage: Optional[DirStamp], var wholes: List[ObjEntry], extents: Int):
        self.stage = stage^
        self.wholes = wholes^
        self.extents = extents


def _refuse(reason: String) -> Error:
    return Error(String(_PREFIX, reason))


# ---- the lines, typed as serde types them ----------------------------------


def _bytes_of(span: Span[UInt8, _]) -> List[UInt8]:
    var out = List[UInt8](capacity=len(span))
    for i in range(len(span)):
        out.append(span[i])
    return out^


def _once(doc: JsonValue, known: List[String]) raises:
    """Refuse a member of `known` given twice (a member not in `known` may
    repeat: serde skips it unread)."""
    var seen = List[String]()
    for i in range(doc.num_members()):
        var key = doc.key_at(i)
        var is_known = False
        for j in range(len(known)):
            if known[j] == key:
                is_known = True
        if not is_known:
            continue
        for j in range(len(seen)):
            if seen[j] == key:
                raise Error(_UNREAD)
        seen.append(key^)


def _need(doc: JsonValue, name: String) raises -> JsonValue:
    if not doc.has(name):
        raise Error(_UNREAD)
    return doc.get(name)


def _present(doc: JsonValue, name: String) raises -> Bool:
    """Whether the `Option` member `name` is there and not `null`."""
    return doc.has(name) and not doc.get(name).is_null()


def _text(value: JsonValue) raises -> String:
    if not value.is_string():
        raise Error(_UNREAD)
    return value.as_string()


def _u64(value: JsonValue) raises -> UInt64:
    if not value.is_integral_number():
        raise Error(_UNREAD)
    return value.as_uint64()


def _i64(value: JsonValue) raises -> Int64:
    if not value.is_integral_number():
        raise Error(_UNREAD)
    return value.as_int64()


def _object(value: JsonValue) raises -> JsonValue:
    if not value.is_object():
        raise Error(_UNREAD)
    return value.copy()


def _whole_of(value: JsonValue) raises -> ObjEntry:
    var doc = _object(value)
    _once(doc, [String("hex"), String("size"), String("tag"), String("modified"), String("origin"), String("seed")])
    var hex = _text(_need(doc, "hex"))
    var size = _u64(_need(doc, "size"))
    var tag = _text(_need(doc, "tag"))
    var modified = _u64(_need(doc, "modified"))
    var origin = Origin.OBJECT
    if doc.has("origin"):
        var name = _text(doc.get("origin"))
        if name == "span":
            origin = Origin.SPAN
        elif name != "object":
            raise Error(_UNREAD)
    var seed = UInt64(0)
    if doc.has("seed"):
        seed = _u64(doc.get("seed"))
    return ObjEntry(hex^, size, tag^, modified, origin, seed, False)


struct _ExtentsLine(Movable):
    """What the checks of an entry by extents need of its line."""

    var hex: String
    var size: UInt64
    var offsets: List[UInt64]
    var lengths: List[UInt64]

    def __init__(out self, var hex: String, size: UInt64, var offsets: List[UInt64], var lengths: List[UInt64]):
        self.hex = hex^
        self.size = size
        self.offsets = offsets^
        self.lengths = lengths^


def _extents_of(value: JsonValue) raises -> _ExtentsLine:
    var doc = _object(value)
    _once(doc, [String("hex"), String("key"), String("size"), String("tag"), String("modified"), String("extents")])
    var hex = _text(_need(doc, "hex"))
    _ = _text(_need(doc, "key"))
    var size = _u64(_need(doc, "size"))
    _ = _text(_need(doc, "tag"))
    _ = _u64(_need(doc, "modified"))
    var pairs = _need(doc, "extents")
    if not pairs.is_array():
        raise Error(_UNREAD)
    var offsets = List[UInt64]()
    var lengths = List[UInt64]()
    for i in range(pairs.array_len()):
        var pair = pairs.element_at(i)
        if not pair.is_array() or pair.array_len() != 2:
            raise Error(_UNREAD)
        offsets.append(_u64(pair.element_at(0)))
        lengths.append(_u64(pair.element_at(1)))
    return _ExtentsLine(hex^, size, offsets^, lengths^)


struct _End(Copyable, Movable):
    var entries: UInt64
    var sha256: String

    def __init__(out self, entries: UInt64, var sha256: String):
        self.entries = entries
        self.sha256 = sha256^


def _end_of(value: JsonValue) raises -> _End:
    var doc = _object(value)
    _once(doc, [String("entries"), String("sha256")])
    return _End(_u64(_need(doc, "entries")), _text(_need(doc, "sha256")))


struct _Line(Movable):
    """One line after the header: any of the kinds, or none this reader
    knows."""

    var whole: Optional[ObjEntry]
    var extents: Optional[_ExtentsLine]
    var end: Optional[_End]

    def __init__(out self):
        self.whole = None
        self.extents = None
        self.end = None


def _read_line(raw: List[UInt8]) raises -> _Line:
    var doc = parse_json_bytes(raw)
    if not doc.is_object():
        raise Error(_UNREAD)
    _once(doc, [String("whole"), String("extents"), String("end")])
    var line = _Line()
    if _present(doc, "whole"):
        line.whole = _whole_of(doc.get("whole"))
    if _present(doc, "extents"):
        line.extents = _extents_of(doc.get("extents"))
    if _present(doc, "end"):
        line.end = _end_of(doc.get("end"))
    return line^


def _try_line(bytes: Span[UInt8, _]) -> Optional[_Line]:
    """The line `bytes` holds, or none if it does not read."""
    try:
        return _read_line(_bytes_of(bytes))
    except:
        return None


struct _Header(Movable):
    var format: String
    var version: UInt64
    var stage: Optional[DirStamp]

    def __init__(out self, var format: String, version: UInt64, var stage: Optional[DirStamp]):
        self.format = format^
        self.version = version
        self.stage = stage^


def _stamp_of(value: JsonValue) raises -> DirStamp:
    if not value.is_array() or value.array_len() != 4:
        raise Error(_UNREAD)
    return DirStamp(
        _u64(value.element_at(0)),
        _u64(value.element_at(1)),
        _i64(value.element_at(2)),
        _i64(value.element_at(3)),
    )


def _read_header(raw: List[UInt8]) raises -> _Header:
    var doc = parse_json_bytes(raw)
    if not doc.is_object():
        raise Error(_UNREAD)
    _once(doc, [String("format"), String("version"), String("stage")])
    var format = _text(_need(doc, "format"))
    var version = _u64(_need(doc, "version"))
    if version > _U32_MAX:
        raise Error(_UNREAD)
    var stage: Optional[DirStamp] = None
    if _present(doc, "stage"):
        stage = _stamp_of(doc.get("stage"))
    return _Header(format^, version, stage^)


def _try_header(bytes: Span[UInt8, _]) -> Optional[_Header]:
    try:
        return _read_header(_bytes_of(bytes))
    except:
        return None


# ---- the checks of the entries ---------------------------------------------


def _is_digest(text: String) -> Bool:
    """Whether `text` is 64 lowercase hex digits."""
    var bytes = text.as_bytes()
    if len(bytes) != 64:
        return False
    for i in range(64):
        var b = bytes[i]
        var digit = b >= 48 and b <= 57
        var letter = b >= 97 and b <= 102
        if not digit and not letter:
            return False
    return True


def _extents_read(line: _ExtentsLine) -> Bool:
    """Whether the ranges of an entry by extents are a map: at least one, each
    non-empty and inside the size, each after the one before with a gap
    between (`ExtentMap::from_pairs`)."""
    if len(line.offsets) == 0:
        return False
    var floor = UInt64(0)
    for i in range(len(line.offsets)):
        var offset = line.offsets[i]
        var length = line.lengths[i]
        if length > UInt64.MAX - offset:
            return False
        var end = offset + length
        var apart = i == 0 or offset > floor
        if length == 0 or end > line.size or not apart:
            return False
        floor = end
    return True


def _debug_quoted(text: String) -> String:
    """`text` quoted as Rust's `{:?}` quotes a string (see the header)."""
    var digits = String("0123456789abcdef")
    var hex_digits = digits.as_bytes()
    var out = List[UInt8]()
    out.append(34)
    var bytes = text.as_bytes()
    for i in range(len(bytes)):
        var b = bytes[i]
        if b == 34 or b == 92:
            out.append(92)
            out.append(b)
        elif b == 10:
            out.append(92)
            out.append(110)
        elif b == 13:
            out.append(92)
            out.append(114)
        elif b == 9:
            out.append(92)
            out.append(116)
        elif b == 0:
            out.append(92)
            out.append(48)
        elif b < 32 or b == 127:
            out.append(92)
            out.append(117)
            out.append(123)
            if b >= 16:
                out.append(hex_digits[Int(b >> 4)])
            out.append(hex_digits[Int(b & 15)])
            out.append(125)
        else:
            out.append(b)
    out.append(34)
    return String(unsafe_from_utf8=Span(out))


# ---- the file --------------------------------------------------------------


def decode_saved_index(text: Span[UInt8, _]) raises -> SavedIndex:
    """What the bytes of a file hold, or why they are not loaded: a message
    `SavedIndexError: <reason>` with the Rust release's reason."""
    var total = len(text)
    if total == 0 or text[total - 1] != _NEWLINE:
        raise _refuse("it does not end with a whole line")
    var body = total - 1
    var last = 0
    var scan = body
    while scan > 0:
        if text[scan - 1] == _NEWLINE:
            last = scan
            break
        scan -= 1
    var parsed_end = _try_line(text[last:body])
    if not parsed_end:
        raise _refuse("its last line does not read")
    var end_line = parsed_end.take()
    if not end_line.end:
        raise _refuse("its last line is not an end line")
    var end = end_line.end.take()
    if hex_lower_array_32(sha256(text[0:last])) != end.sha256:
        raise _refuse("its end line does not say the SHA-256 of what is before it")

    var stage: Optional[DirStamp] = None
    var wholes = List[ObjEntry]()
    var extents = 0
    var counted = UInt64(0)
    var at = 0
    var first = True
    while True:
        var stop = at
        while stop < last and text[stop] != _NEWLINE:
            stop += 1
        if first:
            var parsed_header = _try_header(text[at:stop])
            if not parsed_header:
                raise _refuse("its first line does not read")
            var header = parsed_header.take()
            if header.format != INDEX_FORMAT or header.version != UInt64(INDEX_VERSION):
                raise _refuse(
                    String(
                        "it is ",
                        header.format,
                        " version ",
                        header.version,
                        ", and this release reads ",
                        INDEX_FORMAT,
                        " version ",
                        INDEX_VERSION,
                    )
                )
            stage = header.stage.copy()
            first = False
        elif stop > at:
            counted += 1
            var parsed = _try_line(text[at:stop])
            if not parsed:
                raise _refuse("a line does not read")
            var line = parsed.take()
            if line.whole:
                var whole = line.whole.take()
                if not _is_digest(whole.hex):
                    raise _refuse(String(_debug_quoted(whole.hex), " is not the name of an object"))
                wholes.append(whole^)
            elif line.extents:
                var entry = line.extents.take()
                if not _is_digest(entry.hex) or not _extents_read(entry):
                    raise _refuse(String("the entry by extents ", _debug_quoted(entry.hex), " does not read"))
                extents += 1
        if stop >= last:
            break
        at = stop + 1
    if counted != end.entries:
        raise _refuse(String("it has ", counted, " entry lines and says ", end.entries))
    return SavedIndex(stage^, wholes^, extents)


def read_saved_index(cache_dir: String) raises -> Optional[SavedIndex]:
    """Reads `<cache_dir>/index`: none if there is no file; the file's
    entries if it reads whole; else `SavedIndexError: <reason>`, with
    `it cannot be read: <cause>` for a file the system cannot read."""
    var path = String(cache_dir, "/", SAVED_INDEX)
    var bytes = List[UInt8]()
    try:
        if not lstat(path):
            return None
        with open(path, "r") as file:
            bytes = file.read_bytes()
    except e:
        raise _refuse(String("it cannot be read: ", String(e)))
    return decode_saved_index(Span(bytes))


def _same(a: Optional[DirStamp], b: Optional[DirStamp]) -> Bool:
    """Whether both stamps are there and equal."""
    if not a or not b:
        return False
    return a.value() == b.value()


def load_held(cache_dir: String, stage: Optional[DirStamp]) raises -> List[ObjEntry]:
    """What a cache that holds the directory loads at its start: the objects
    of the file, if it reads whole and `.stage/` has the stamp `stage` it says
    (`stage` is read before `.stage/` is emptied); else why not: `there is
    none`, the reason the file does not read, or `a fill ran since it was
    written`."""
    var found = read_saved_index(cache_dir)
    if not found:
        raise _refuse("there is none")
    var file = found.take()
    if not _same(file.stage, stage):
        raise _refuse("a fill ran since it was written")
    return file.wholes.copy()


def index_of(var entries: List[ObjEntry], budget_bytes: UInt64, most_objects: Int) raises -> ObjIndex:
    """The index of `entries`, in their order, each as the file left it
    (unverified). A later entry of one hex replaces the earlier and is the
    newer; what the budgets do not hold is dropped, the oldest first."""
    var index = ObjIndex(budget_bytes, most_objects)
    var dropped = List[String]()
    for i in range(len(entries)):
        _ = index.insert(entries[i].copy(), dropped)
        dropped.clear()
    return index^
