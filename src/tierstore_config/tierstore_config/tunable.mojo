# =============================================================================
# tunable.mojo: the keys that are a number with a default and a range.
#
# Most keys of the node file are one value, a default when left out, and an
# inclusive range the Rust release holds it to. A `Tunable` row says that
# once; `apply` reads each row of a list in order, refuses a value outside its
# range in the Rust release's words (`{key}: 9 is not between 0 and 8`, and
# for a duration `{key}: 0ms is not between 1ms and 3600000ms`), and puts the
# value, or the default, into the settings under `{name}.{key}`.
# =============================================================================

from std.collections import Optional

from .errors import check_ms_within, check_within
from .reader import Section
from .settings import Settings

comptime DUR = 0  # a duration, in milliseconds
comptime COUNT = 1  # an unsigned integer of `bits` bits
comptime SIZE = 2  # a size, in bytes
comptime I32 = 3  # a signed 32-bit integer


@fieldwise_init
struct Tunable(Copyable, Movable):
    """One key: its kind, its default, and the range it takes."""

    var key: String
    var kind: Int
    var bits: Int
    var default: UInt64
    var low: UInt64
    var high: UInt64


def dur(key: String, default: UInt64, low: UInt64, high: UInt64) -> Tunable:
    return Tunable(key, DUR, 64, default, low, high)


def count(key: String, bits: Int, default: UInt64, low: UInt64, high: UInt64) -> Tunable:
    return Tunable(key, COUNT, bits, default, low, high)


def size(key: String, default: UInt64, low: UInt64, high: UInt64) -> Tunable:
    return Tunable(key, SIZE, 64, default, low, high)


def int32(key: String, default: UInt64, low: UInt64, high: UInt64) -> Tunable:
    return Tunable(key, I32, 32, default, low, high)


def read_one(section: Section, row: Tunable) raises -> Optional[UInt64]:
    """The value the file gives the row's key, checked against its range, or
    none when it is left out."""
    var got: Optional[UInt64]
    if row.kind == DUR:
        got = section.duration_ms(row.key)
    elif row.kind == SIZE:
        got = section.size(row.key)
    elif row.kind == I32:
        var n = section.integer(row.key, "i32", Int64(Int32.MIN), Int64(Int32.MAX))
        if not n:
            return None
        if n.value() < 0:
            raise Error(
                String(section.key(row.key), ": ", n.value(), " is not between ", row.low, " and ", row.high)
            )
        got = UInt64(n.value())
    else:
        got = section.unsigned(row.key, row.bits)
    if not got:
        return None
    if row.kind == DUR:
        check_ms_within(section.key(row.key), got.value(), row.low, row.high)
    else:
        check_within(section.key(row.key), got.value(), row.low, row.high)
    return got


def apply(
    section: Section, rows: List[Tunable], name: String, mut settings: Settings
) raises:
    """Reads every row, in order, into `settings` under `{name}.{key}`."""
    for row in rows:
        var got = read_one(section, row)
        settings.put_number(
            String(name, ".", row.key), got.value() if got else row.default
        )
