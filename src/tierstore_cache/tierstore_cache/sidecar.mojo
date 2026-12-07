# =============================================================================
# sidecar.mojo: the sidecar of an entry of the cache's `obj/` directory.
#
# `obj/<aa>/<bb>/<hex>` holds an object's bytes and `obj/<aa>/<bb>/<hex>.meta`
# its sidecar: one JSON object that says what the bytes are
# (docs/stored-formats.md, "Cache sidecar"). The Rust release writes it with
# serde_json from `Sidecar` in crates/tierstore/src/server/local_cache/
# layout.rs, and this module reads and writes the same bytes:
#
#   - the members, in this order: `key` (string), `size` (u64), `sha256`
#     (string), `tag` (string), `modified` (u64, milliseconds), and `origin`
#     (`"span"`) only when the bytes were cut out of a pack: an entry of a
#     whole object leaves it out, as the release before the field did;
#   - compact JSON, no whitespace, no newline at the end; strings escaped as
#     serde_json escapes them (komira's `json` writer escapes alike).
#
# A reader refuses what serde refuses for this struct, so the two releases
# keep and drop the same entries: text that is not JSON, a document that is
# not an object (serde would also read the members as a positional array,
# a form no release writes; this reader refuses it), a missing member, a member of another type (a u64 is a JSON
# integer from 0 to UInt64.MAX, never a string, a fraction or an exponent),
# a member of the struct given twice, and an `origin` other than `object` or
# `span`. A member it does not know is ignored, even twice, so a later
# release may add one.
#
# Every error raised here starts with `SidecarError:`.
# =============================================================================

from json import JsonValue, parse_json_value


struct Origin(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Where the bytes of an entry came from: `Origin.OBJECT`, the upstream
    object `<prefix>l/<sha256>` whole, or `Origin.SPAN`, cut out of a larger
    object (a pack), which the S3 front does not serve as an object."""

    var _tag: UInt8

    comptime OBJECT = Origin(tag=UInt8(0))
    comptime SPAN = Origin(tag=UInt8(1))

    def __init__(out self, *, tag: UInt8):
        self._tag = tag

    def __eq__(self, other: Origin) -> Bool:
        return self._tag == other._tag

    def __ne__(self, other: Origin) -> Bool:
        return self._tag != other._tag

    def write_to[W: Writer](self, mut writer: W):
        """The name the sidecar spells it with: `object` or `span`."""
        if self == Origin.SPAN:
            writer.write("span")
        else:
            writer.write("object")


@fieldwise_init
struct Sidecar(Copyable, Movable):
    """What the sidecar of an `obj/` entry says about its bytes."""

    # The key the object was read under.
    var key: String
    # The bytes in the data file.
    var size: UInt64
    # The SHA-256 of the bytes, as the fill hashed them, in hex.
    var sha256: String
    # The content tag the upstream gave the object.
    var tag: String
    # The time the upstream gave the object, in milliseconds.
    var modified: UInt64
    # Where the bytes came from.
    var origin: Origin

    def to_json(self) -> String:
        """The sidecar's bytes, as the Rust release writes them."""
        var out = String('{"key":') + _quoted(self.key)
        out += String(',"size":') + String(self.size)
        out += String(',"sha256":') + _quoted(self.sha256)
        out += String(',"tag":') + _quoted(self.tag)
        out += String(',"modified":') + String(self.modified)
        if self.origin == Origin.SPAN:
            out += String(',"origin":') + _quoted(String(self.origin))
        return out + "}"


def _quoted(text: String) -> String:
    """`text` as a JSON string, escaped by komira's `json` writer."""
    return JsonValue.from_string(text).serialize()


def _member(doc: JsonValue, name: String) raises -> JsonValue:
    """The member `name` of `doc`, refusing a missing one."""
    if not doc.has(name):
        raise Error(String("SidecarError: missing field `") + name + "`")
    return doc.get(name)


def _string(doc: JsonValue, name: String) raises -> String:
    var value = _member(doc, name)
    if not value.is_string():
        raise Error(String("SidecarError: field `") + name + "` is not a string")
    return value.as_string()


def _u64(doc: JsonValue, name: String) raises -> UInt64:
    var value = _member(doc, name)
    var refusal = String("SidecarError: field `") + name + "` is not an unsigned 64-bit integer"
    # `as_uint64` would also read a string, and `is_integral_number` is false
    # for a fraction or an exponent, which serde does not read as a u64.
    if not value.is_integral_number():
        raise Error(refusal)
    try:
        return value.as_uint64()
    except:
        # A negative number, or one past UInt64.MAX.
        raise Error(refusal)


def _origin(doc: JsonValue) raises -> Origin:
    if not doc.has("origin"):
        return Origin.OBJECT
    var value = doc.get("origin")
    if value.is_string():
        var name = value.as_string()
        if name == "object":
            return Origin.OBJECT
        if name == "span":
            return Origin.SPAN
    raise Error("SidecarError: field `origin` is not one of `object`, `span`")


def _refuse_twice(doc: JsonValue, name: String) raises:
    """Refuse the member `name` of the struct given twice."""
    var seen = 0
    for i in range(doc.num_members()):
        if doc.key_at(i) == name:
            seen += 1
    if seen > 1:
        raise Error(String("SidecarError: duplicate field `") + name + "`")


def _document(text: String) raises -> JsonValue:
    """`text` as a JSON object."""
    try:
        var doc = parse_json_value(text)
        if doc.is_object():
            return doc^
    except e:
        raise Error(String("SidecarError: not JSON: ") + String(e))
    raise Error("SidecarError: not a JSON object")


def parse_sidecar(text: String) raises -> Sidecar:
    """Read the bytes of a sidecar, refusing what the Rust release refuses
    (see the module header), each by a message that starts `SidecarError:`."""
    var doc = _document(text)
    # A member this reader does not know may repeat: serde skips it unread.
    _refuse_twice(doc, "key")
    _refuse_twice(doc, "size")
    _refuse_twice(doc, "sha256")
    _refuse_twice(doc, "tag")
    _refuse_twice(doc, "modified")
    _refuse_twice(doc, "origin")
    return Sidecar(
        _string(doc, "key"),
        _u64(doc, "size"),
        _string(doc, "sha256"),
        _string(doc, "tag"),
        _u64(doc, "modified"),
        _origin(doc),
    )
