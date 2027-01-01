# =============================================================================
# generation.mojo: the generation of an object from its entity tag.
#
# The Rust release's rule (crates/tierstore/src/server/local_cache/large/
# upstream.rs, `generation_of`): a tag of 32 hex digits (the MD5 of an object
# put whole, or the content-derived generation of a tierstore storage node),
# quotes taken off, is read as the 16 bytes it spells; any other tag (an
# object of a multipart upload, `<hex>-<parts>`) is named by the first 16
# bytes of the SHA-256 of its text. The same 16 bytes are the ETag root of
# the object's cache entry (`PackRoot.etag`).
# =============================================================================

from crypto import sha256
from tierstore_cache import PackRoot
from tierstore_fetch import Generation, Id16


def _hex_value(c: UInt8) -> Int:
    """The value of the hex digit `c` (either case), or -1."""
    var v = Int(c)
    if v >= 48 and v <= 57:
        return v - 48
    if v >= 97 and v <= 102:
        return v - 87
    if v >= 65 and v <= 70:
        return v - 55
    return -1


def _unquoted(etag: String) -> List[UInt8]:
    """The bytes of `etag` without the `"` characters at its two ends."""
    var all = etag.as_bytes()
    var start = 0
    var end = len(all)
    while start < end and all[start] == 34:
        start += 1
    while end > start and all[end - 1] == 34:
        end -= 1
    var out = List[UInt8](capacity=end - start)
    for i in range(start, end):
        out.append(all[i])
    return out^


def generation_of(etag: String) -> Generation:
    """The generation the entity tag `etag` names (module header)."""
    var text = _unquoted(etag)
    if len(text) == 32:
        var bytes = List[UInt8](capacity=16)
        var hex = True
        for i in range(16):
            var hi = _hex_value(text[2 * i])
            var lo = _hex_value(text[2 * i + 1])
            if hi < 0 or lo < 0:
                hex = False
                break
            bytes.append(UInt8(hi * 16 + lo))
        if hex:
            return _id_of(bytes)
    var digest = sha256(Span(text))
    var first = List[UInt8](capacity=16)
    for i in range(16):
        first.append(digest[i])
    return _id_of(first)


def _id_of(bytes: List[UInt8]) -> Id16:
    """The id whose 16 bytes are `bytes`, the first 16 of a longer list."""
    var hi = UInt64(0)
    var lo = UInt64(0)
    for i in range(8):
        hi = (hi << 8) | UInt64(bytes[i])
        lo = (lo << 8) | UInt64(bytes[8 + i])
    return Id16(hi, lo)


def etag_root(generation: Generation) raises -> PackRoot:
    """The cache entry root of an object at `generation`: its 16 bytes."""
    return PackRoot.etag(generation.bytes())
