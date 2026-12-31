# =============================================================================
# units.mojo: the value grammars of the node file and the path rules.
#
# - A duration is a string of digits and one unit, `ms`, `s`, `m` or `h`
#   (`15m`); nothing else: no sign, space, fraction or bare number.
# - A size is an integer of bytes, or a string of digits and one unit, `B`,
#   `KiB`, `MiB`, `GiB` or `TiB` (`500GiB`); a string needs its unit.
# - A rate is `off` or a size string followed by `/s` (`50MiB/s`).
# - Paths are compared as the Rust release compares them: `.` and `..` are
#   resolved by their text (the parent of the root is the root, no link is
#   followed), and one path is inside another by whole names, so `/c-other`
#   is not inside `/c`.
# - `quoted` writes a string as Rust's `{:?}` does, the form the Rust release
#   shows paths and prefixes in.
# =============================================================================

from std.collections import Optional

comptime MS_PER_S: UInt64 = 1000
comptime MS_PER_M: UInt64 = 60_000
comptime MS_PER_H: UInt64 = 3_600_000
comptime MS_PER_DAY: UInt64 = 86_400_000
comptime KIB: UInt64 = 1 << 10
comptime MIB: UInt64 = 1 << 20
comptime GIB: UInt64 = 1 << 30
comptime TIB: UInt64 = 1 << 40
comptime U64_MAX: UInt64 = UInt64.MAX
comptime U32_MAX: UInt64 = 4_294_967_295

comptime DURATION_EXPECTED = 'a duration such as "15m" (a number and ms, s, m or h)'
comptime SIZE_REFUSAL = "not a size; use a number and B, KiB, MiB, GiB or TiB, as in 500GiB"
comptime RATE_EXPECTED = 'a rate such as "50MiB/s", or "off"'


def _split_number(text: String) -> Tuple[String, String]:
    """The leading ASCII digits of `text` and the rest."""
    var bytes = text.as_bytes()
    var at = 0
    while at < len(bytes) and bytes[at] >= 48 and bytes[at] <= 57:
        at += 1
    return (String(text[byte=0:at]), String(text[byte=at:]))


def _digits_value(digits: String) -> Optional[UInt64]:
    """The value of a run of ASCII digits, or none when empty or past u64."""
    if digits.byte_length() == 0:
        return None
    var value: UInt64 = 0
    for b in digits.as_bytes():
        var d = UInt64(b) - 48
        if value > (U64_MAX - d) // 10:
            return None
        value = value * 10 + d
    return value


def _times(count: UInt64, unit: UInt64) -> Optional[UInt64]:
    """`count * unit`, or none past u64."""
    if count != 0 and unit > U64_MAX // count:
        return None
    return count * unit


def parse_duration_ms(text: String) -> Optional[UInt64]:
    """The milliseconds of a duration string, or none when it is not one."""
    var parts = _split_number(text)
    if parts[1].byte_length() == 0:
        return None
    var count = _digits_value(parts[0])
    if not count:
        return None
    var unit: UInt64
    if parts[1] == "ms":
        unit = 1
    elif parts[1] == "s":
        unit = MS_PER_S
    elif parts[1] == "m":
        unit = MS_PER_M
    elif parts[1] == "h":
        unit = MS_PER_H
    else:
        return None
    return _times(count.value(), unit)


def parse_size(text: String) -> Optional[UInt64]:
    """The bytes of a size string, or none when it is not one."""
    var parts = _split_number(text)
    var count = _digits_value(parts[0])
    if not count or parts[1].byte_length() == 0:
        return None
    var unit: UInt64
    if parts[1] == "B":
        unit = 1
    elif parts[1] == "KiB":
        unit = KIB
    elif parts[1] == "MiB":
        unit = MIB
    elif parts[1] == "GiB":
        unit = GIB
    elif parts[1] == "TiB":
        unit = TIB
    else:
        return None
    return _times(count.value(), unit)


def parse_rate(text: String) -> Optional[UInt64]:
    """The bytes per second of a rate string (`off` is 0), or none."""
    if text == "off":
        return UInt64(0)
    if not text.endswith("/s"):
        return None
    return parse_size(String(text[byte = 0 : text.byte_length() - 2]))


def shown_ms(ms: UInt64) -> String:
    """A duration as `{n}s` when it is whole seconds, else `{n}ms`."""
    if ms % MS_PER_S == 0:
        return String(ms // MS_PER_S, "s")
    return String(ms, "ms")


def quoted(text: String) -> String:
    """`text` as Rust's `{:?}` writes it: in double quotes, with `"`, `\\`
    and the ASCII control characters escaped."""
    comptime HEX = "0123456789abcdef"
    var out = String('"')
    var bytes = text.as_bytes()
    var start = 0
    for i in range(len(bytes)):
        var b = Int(bytes[i])
        if b != 34 and b != 92 and b >= 32 and b != 127:
            continue
        out += String(text[byte=start:i])
        start = i + 1
        if b == 34:
            out += '\\"'
        elif b == 92:
            out += "\\\\"
        elif b == 10:
            out += "\\n"
        elif b == 13:
            out += "\\r"
        elif b == 9:
            out += "\\t"
        else:
            var low = String(HEX[byte = b % 16 : b % 16 + 1])
            var digits = String(HEX[byte = b // 16 : b // 16 + 1], low) if b >= 16 else low
            out += String("\\u{", digits, "}")
    out += String(text[byte=start:])
    return out + '"'


def normalised(path: String) -> Optional[String]:
    """An absolute path with `.` and `..` resolved by their text, or none for
    a relative path."""
    if not path.startswith("/"):
        return None
    var names = List[String]()
    for part in path.split("/"):
        var name = String(part)
        if name.byte_length() == 0 or name == ".":
            continue
        if name == "..":
            if len(names) > 0:
                _ = names.pop()
            continue
        names.append(name)
    var out = String()
    for name in names:
        out += "/" + name
    if out.byte_length() == 0:
        return String("/")
    return out


def holds(outer: String, inner: String) -> Bool:
    """Whether the normalised path `inner` is `outer` or below it, by whole
    names."""
    if outer == "/":
        return True
    return inner == outer or inner.startswith(outer + "/")


def file_name_of(path: String) -> String:
    """The last name of a path, empty when it has none (`/`, `a/..`)."""
    var trimmed = path
    while trimmed.endswith("/") and trimmed.byte_length() > 1:
        var next_trimmed = String(trimmed[byte = 0 : trimmed.byte_length() - 1])
        trimmed = next_trimmed^
    var at = trimmed.rfind("/").or_else(-1)
    var name = String(trimmed[byte = at + 1 :])
    if name == ".." or name == "/":
        return String()
    return name


def check_lock_path(key: String, path: String) raises:
    """A path a socket or a lock is made at: absolute, naming a file."""
    if not path.startswith("/"):
        raise Error(String(key, ": ", quoted(path), " must be an absolute path"))
    if (file_name_of(path)).byte_length() == 0:
        raise Error(
            String(key, ": ", quoted(path), " must name a file, not a directory")
        )


comptime MOST_SOCKET_PATH = 103


def check_socket_length(key: String, path: String) raises:
    """The path of a Unix socket: at most 103 bytes."""
    if path.byte_length() > MOST_SOCKET_PATH:
        raise Error(
            String(
                key,
                ": ",
                quoted(path),
                " is ",
                path.byte_length(),
                " bytes; the path of a Unix socket is at most 103",
            )
        )
