# =============================================================================
# lane_bytes.mojo: the little-endian fields and the UTF-8 check the outbox's
# lane files and floor file are made of (the Rust release's `Reader` of
# crates/tierstore/src/server/outbox/format.rs and its `to_le_bytes` calls).
# Every integer of the outbox's formats is little-endian.
#
# The readers take a position and move it past what they read, and answer none
# without moving it when too few bytes are left, as the Rust `Reader` does.
# =============================================================================


def push_le16(mut b: List[UInt8], v: UInt16):
    """Appends `v`, little-endian."""
    for i in range(2):
        b.append(UInt8((v >> UInt16(8 * i)) & 0xFF))


def push_le32(mut b: List[UInt8], v: UInt32):
    """Appends `v`, little-endian."""
    for i in range(4):
        b.append(UInt8((v >> UInt32(8 * i)) & 0xFF))


def push_le64(mut b: List[UInt8], v: UInt64):
    """Appends `v`, little-endian."""
    for i in range(8):
        b.append(UInt8((v >> UInt64(8 * i)) & 0xFF))


def put_le32(mut b: List[UInt8], at: Int, v: UInt32):
    """Overwrites the four bytes at `at` with `v`, little-endian."""
    for i in range(4):
        b[at + i] = UInt8((v >> UInt32(8 * i)) & 0xFF)


def le16_at(b: Span[UInt8, _], at: Int) -> UInt16:
    """The u16 at `at`, little-endian; the caller has checked there are two
    bytes."""
    return UInt16(b[at]) | (UInt16(b[at + 1]) << 8)


def le32_at(b: Span[UInt8, _], at: Int) -> UInt32:
    """The u32 at `at`, little-endian; the caller has checked there are four
    bytes."""
    var v = UInt32(0)
    for i in range(4):
        v |= UInt32(b[at + i]) << UInt32(8 * i)
    return v


def le64_at(b: Span[UInt8, _], at: Int) -> UInt64:
    """The u64 at `at`, little-endian; the caller has checked there are eight
    bytes."""
    var v = UInt64(0)
    for i in range(8):
        v |= UInt64(b[at + i]) << UInt64(8 * i)
    return v


def read_u8(b: Span[UInt8, _], mut pos: Int) -> Optional[UInt8]:
    """The byte at `pos`, moving `pos` past it; none, with `pos` where it was,
    when there is none."""
    if pos + 1 > len(b):
        return None
    var v = b[pos]
    pos += 1
    return v


def read_u16(b: Span[UInt8, _], mut pos: Int) -> Optional[UInt16]:
    """The u16 at `pos`, moving `pos` past it; none when fewer than two bytes
    are left."""
    if pos + 2 > len(b):
        return None
    var v = le16_at(b, pos)
    pos += 2
    return v


def read_u32(b: Span[UInt8, _], mut pos: Int) -> Optional[UInt32]:
    """The u32 at `pos`, moving `pos` past it; none when fewer than four bytes
    are left."""
    if pos + 4 > len(b):
        return None
    var v = le32_at(b, pos)
    pos += 4
    return v


def read_u64(b: Span[UInt8, _], mut pos: Int) -> Optional[UInt64]:
    """The u64 at `pos`, moving `pos` past it; none when fewer than eight
    bytes are left."""
    if pos + 8 > len(b):
        return None
    var v = le64_at(b, pos)
    pos += 8
    return v


def read_digest(b: Span[UInt8, _], mut pos: Int) -> Optional[Array[UInt8, 32]]:
    """The 32 bytes at `pos`, moving `pos` past them; none when fewer are
    left."""
    if pos + 32 > len(b):
        return None
    var out = Array[UInt8, 32](fill=0)
    for i in range(32):
        out[i] = b[pos + i]
    pos += 32
    return out^


def read_name(b: Span[UInt8, _], mut pos: Int) -> Optional[String]:
    """A u16 length and that many bytes of UTF-8 at `pos`, moving `pos` past
    them; none when the length or the bytes are not all there, or the bytes are
    not UTF-8 (as Rust's `String::from_utf8` reads them)."""
    var length = read_u16(b, pos)
    if not length:
        return None
    var n = Int(length.value())
    if pos + n > len(b):
        return None
    var bytes = b[pos : pos + n]
    if not lane_valid_utf8(bytes):
        return None
    pos += n
    return String(unsafe_from_utf8=bytes)


def digest_equal(a: Array[UInt8, 32], b: Array[UInt8, 32]) -> Bool:
    """Whether two SHA-256 digests are the same 32 bytes."""
    for i in range(32):
        if a[i] != b[i]:
            return False
    return True


def lane_valid_utf8(b: Span[UInt8, _]) -> Bool:
    """Whether `b` is UTF-8 as Rust's `str::from_utf8` reads it: no overlong
    form, no surrogate, nothing above U+10FFFF, no sequence cut short."""
    var n = len(b)
    var i = 0
    while i < n:
        var c = Int(b[i])
        if c < 0x80:
            i += 1
            continue
        # The number of continuation bytes, and the range of the first one.
        var need = 0
        var lo = 0x80
        var hi = 0xBF
        if c >= 0xC2 and c <= 0xDF:
            need = 1
        elif c == 0xE0:
            need = 2
            lo = 0xA0
        elif c == 0xED:
            need = 2
            hi = 0x9F
        elif c >= 0xE1 and c <= 0xEF:
            need = 2
        elif c == 0xF0:
            need = 3
            lo = 0x90
        elif c == 0xF4:
            need = 3
            hi = 0x8F
        elif c >= 0xF1 and c <= 0xF3:
            need = 3
        else:
            return False
        if i + need >= n:
            return False
        var first = Int(b[i + 1])
        if first < lo or first > hi:
            return False
        for k in range(2, need + 1):
            var cont = Int(b[i + k])
            if cont < 0x80 or cont > 0xBF:
                return False
        i += need + 1
    return True
