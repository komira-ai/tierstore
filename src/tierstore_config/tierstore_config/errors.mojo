# =============================================================================
# errors.mojo: the refusal of a node file and the texts every check shares.
#
# A refusal is one line: `{key}: {why}`, the key spelled as the Rust release
# spells it (`server.bucket`, `interface[1].params.socket`, `policy[0].prefix`)
# and the why in its words, so an operator reads the same line from either
# release. `load_config` adds `config file {path}: ` before it and the binary
# `tierstore: ` before that.
#
# A check raises a plain `Error` whose text is the line.
# =============================================================================


def refusal(key: String, why: String) -> Error:
    """The refusal `{key}: {why}`."""
    return Error(String(key, ": ", why))


def needed(key: String) -> Error:
    """A key that must be given and is not."""
    return refusal(key, "it is needed")


def not_between(key: String, value: UInt64, low: UInt64, high: UInt64) -> Error:
    """A number outside its inclusive range, in the key's own unit."""
    return refusal(
        key, String(value, " is not between ", low, " and ", high)
    )


def ms_not_between(key: String, value: UInt64, low: UInt64, high: UInt64) -> Error:
    """A duration outside its inclusive range, all three in milliseconds."""
    return refusal(
        key, String(value, "ms is not between ", low, "ms and ", high, "ms")
    )


def check_within(key: String, value: UInt64, low: UInt64, high: UInt64) raises:
    """Refuses `value` outside `low..=high` with `not_between`."""
    if value < low or value > high:
        raise not_between(key, value, low, high)


def check_ms_within(key: String, value: UInt64, low: UInt64, high: UInt64) raises:
    """Refuses a duration outside `low..=high` with `ms_not_between`."""
    if value < low or value > high:
        raise ms_not_between(key, value, low, high)
