# =============================================================================
# plain.mojo: the spelling rule for the paths the hook trusts, and the join of
# two paths (the Rust release's
# crates/tierstore/src/server/update_hook/plain.rs, and `Path::join`).
# =============================================================================


def is_plain(path: String) -> Bool:
    """Whether `path` is spelt as it would be after cleaning it up lexically:
    absolute, no `.` or `..` component, no doubled or trailing slash. `/` is
    plain."""
    var bytes = path.as_bytes()
    if len(bytes) == 0 or bytes[0] != 47:
        return False
    if len(bytes) == 1:
        return True
    # The length of the component being read, and its first two bytes.
    var length = 0
    var first = UInt8(0)
    var second = UInt8(0)
    for i in range(1, len(bytes)):
        var b = bytes[i]
        if b == 47:
            if not _component_ok(length, first, second):
                return False
            length = 0
            continue
        if length == 0:
            first = b
        elif length == 1:
            second = b
        length += 1
    return _component_ok(length, first, second)


def _component_ok(length: Int, first: UInt8, second: UInt8) -> Bool:
    """Whether a component of `length` bytes that starts with `first` and
    `second` is a normal one: not empty, not `.`, not `..`."""
    if length == 0:
        return False
    if length == 1 and first == 46:
        return False
    if length == 2 and first == 46 and second == 46:
        return False
    return True


def join_path(base: String, part: String) -> String:
    """`base` and `part` as `Path::join` makes them: `part` alone when it is
    absolute, else `base`, a `/` unless `base` ends with one (or is empty),
    and `part`."""
    var tail = part.as_bytes()
    if len(tail) > 0 and tail[0] == 47:
        return part
    var head = base.as_bytes()
    if len(head) == 0:
        return part
    if head[len(head) - 1] == 47:
        return String(base, part)
    return String(base, "/", part)
