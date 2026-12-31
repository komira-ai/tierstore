# =============================================================================
# put_names.mojo: the names of the put directory (the Rust release's
# crates/tierstore/src/server/treefs/put/names.rs).
#
# A directory of the put directory is a key prefix without its last `/`
# (`cas/b/<build>/<nonce>`), taken only at or under one of the allowed
# prefixes. Each of its components, and each name in it, is a UTF-8 name of 1
# to 255 bytes that is not `.` or `..` and holds no `/`, no NUL, no white
# space and no control character (Unicode's, as Rust's `char` reads them); a
# directory has at most 32 components, and a key (`<dir>/<name>`) at most 1024
# bytes. A job writes `.part` names; a `.part` name that ends in
# `.sha256-<64 lower-case hex>.part` expects its bytes to hash to that digest.
# =============================================================================

from std.collections import Optional

from tstr_codec import TreeDigest

from .put_error import PutError

comptime MAX_NAME_BYTES = 255
"""The most bytes of one name."""
comptime MAX_DEPTH = 32
"""The most components of a directory."""
comptime MAX_KEY_BYTES = 1024
"""The most bytes of a key."""
comptime PART: StaticString = ".part"
"""What the name of a staged file ends in."""
comptime DIGEST_MARK: StaticString = ".sha256-"
"""What comes before the digest a `.part` name expects."""


def _width(lead: UInt8) -> Int:
    """The bytes of the UTF-8 sequence that starts with `lead`."""
    if lead < 0x80:
        return 1
    if lead < 0xE0:
        return 2
    if lead < 0xF0:
        return 3
    return 4


def _code_point(bytes: Span[UInt8, _], at: Int, width: Int) -> UInt32:
    """The code point of the `width` bytes at `at` (a valid sequence)."""
    if width == 1:
        return UInt32(bytes[at])
    var value: UInt32
    if width == 2:
        value = UInt32(bytes[at]) & 0x1F
    elif width == 3:
        value = UInt32(bytes[at]) & 0x0F
    else:
        value = UInt32(bytes[at]) & 0x07
    for i in range(1, width):
        value = (value << 6) | (UInt32(bytes[at + i]) & 0x3F)
    return value


def is_space_or_control(c: UInt32) -> Bool:
    """Whether `c` is white space (Unicode's White_Space) or a control
    character (Cc), as Rust's `char::is_whitespace` and `is_control` say."""
    if c <= 0x20 or (c >= 0x7F and c <= 0xA0):
        return True
    if c == 0x1680 or (c >= 0x2000 and c <= 0x200A):
        return True
    return c == 0x2028 or c == 0x2029 or c == 0x202F or c == 0x205F or c == 0x3000


def check_component(name: String) raises PutError:
    """Refuses `name` unless it is one name of the put directory: in this
    order, empty, `.` or `..`; a `/` or NUL; white space or a control
    character (`INVALID_NAME` each); more than 255 bytes (`NAME_TOO_LONG`)."""
    if name.byte_length() == 0 or name == "." or name == "..":
        raise PutError.invalid_name("an empty name, `.` or `..`")
    var bytes = name.as_bytes()
    for b in bytes:
        if b == 47 or b == 0:
            raise PutError.invalid_name("a name with `/` or NUL in it")
    var at = 0
    while at < len(bytes):
        var width = _width(bytes[at])
        if is_space_or_control(_code_point(bytes, at, width)):
            raise PutError.invalid_name("a name with white space or a control character in it")
        at += width
    if len(bytes) > MAX_NAME_BYTES:
        raise PutError.name_too_long()


def is_component(name: String) -> Bool:
    """Whether `name` is one name of the put directory."""
    try:
        check_component(name)
        return True
    except:
        return False


struct PutDir(Copyable, Equatable, Movable, Writable):
    """A directory of the put directory: a key prefix without its last `/`."""

    var path: String

    def __init__(out self, *, checked: String):
        """The directory `checked`, which the caller has checked."""
        self.path = checked

    @staticmethod
    def parse(path: String) raises PutError -> PutDir:
        """The directory `path` if each of its components is a name (an empty
        one is not: a leading, trailing or doubled `/`) and it has at most 32;
        the prefixes are not looked at."""
        var depth = 0
        for part in path.split("/"):
            check_component(String(part))
            depth += 1
        if depth > MAX_DEPTH:
            raise PutError.invalid_name("a directory deeper than the limit")
        return PutDir(checked=path)

    @staticmethod
    def under(path: String, prefixes: List[String]) raises PutError -> PutDir:
        """The directory `path`, parsed, if `<path>/` starts with one of
        `prefixes` (`NOT_UNDER_PREFIX` if not)."""
        var dir = PutDir.parse(path)
        var below = String(path, "/")
        for prefix in prefixes:
            if below.startswith(prefix):
                return dir^
        raise PutError.not_under_prefix()

    def as_str(self) -> String:
        """The directory, without its last `/`."""
        return self.path

    def key(self, name: String) raises PutError -> String:
        """`<dir>/<name>`, or `NAME_TOO_LONG` past 1024 bytes."""
        var key = String(self.path, "/", name)
        if key.byte_length() > MAX_KEY_BYTES:
            raise PutError.name_too_long()
        return key^

    def __eq__(self, other: PutDir) -> Bool:
        return self.path == other.path

    def __ne__(self, other: PutDir) -> Bool:
        return self.path != other.path

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.path)


def check_prefixes(prefixes: List[String]) -> Optional[String]:
    """The first of `prefixes` that is not a directory and a `/`, if one is
    not."""
    for prefix in prefixes:
        if not prefix.endswith("/"):
            return Optional(prefix)
        try:
            _ = PutDir.parse(String(prefix[byte = 0 : prefix.byte_length() - 1]))
        except:
            return Optional(prefix)
    return None


def is_part(name: String) -> Bool:
    """Whether `name` is the name of a staged file: it ends in `.part`."""
    return name.endswith(PART)


def digest_of_hex(text: String) -> Optional[TreeDigest]:
    """The digest spelled by `text`, exactly 64 lower-case hex digits."""
    try:
        return Optional(TreeDigest.from_hex(text))
    except:
        return None


def expected_digest(name: String) -> Optional[TreeDigest]:
    """The digest a `.part` name expects: the 64 lower-case hex digits after
    its last `.sha256-`, before `.part`; none for any other name."""
    if not is_part(name):
        return None
    var stem = String(name[byte = 0 : name.byte_length() - 5])
    var at = stem.rfind(DIGEST_MARK).or_else(-1)
    if at < 0:
        return None
    return digest_of_hex(String(stem[byte = at + 8 :]))
