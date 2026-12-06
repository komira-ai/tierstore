# =============================================================================
# reader.mojo: typed reads of one table of the node file.
#
# `Section` holds a table of the parsed file and the place its keys are named
# under (`server`, `interface[1].params`, `policy[0]`). Each read returns
# none for a key left out and refuses a value of the wrong kind without
# showing it:
#
#   {place}.{key}: not a value this key takes (it is not shown); expected u32
#
# The expected words are those of the Rust release's loader (`u32`, `a
# boolean`, the duration and size grammars of units.mojo), which names the
# type it wanted; the Rust release also puts the value's line first, which
# komira's `toml` does not keep for a value, so this loader names the key's
# whole path instead.
# =============================================================================

from std.collections import Optional

from toml import TomlKind, TomlValue

from .errors import refusal
from .units import (
    DURATION_EXPECTED,
    RATE_EXPECTED,
    SIZE_REFUSAL,
    parse_duration_ms,
    parse_rate,
    parse_size,
)

comptime HIDDEN = "not a value this key takes (it is not shown); expected "


struct Section(Copyable, Movable):
    """One table of the node file and the place its keys are named under."""

    var place: String
    var table: TomlValue

    def __init__(out self, var place: String, table: TomlValue):
        self.place = place^
        self.table = table.copy()

    @staticmethod
    def empty(var place: String) -> Section:
        """A table with no keys, for a table the file leaves out."""
        return Section(place^, TomlValue(TomlKind.TABLE))

    def key(self, name: String) -> String:
        """The name of a key of this table as a refusal spells it."""
        return String(self.place, ".", name)

    def has(self, name: String) -> Bool:
        return self.table.has(name)

    def names(self) raises -> List[String]:
        """The keys of the table, in the order the file gives them."""
        return self.table.keys()

    def wrong(self, name: String, expected: String) -> Error:
        """The refusal of a value of the wrong kind."""
        return refusal(self.key(name), String(HIDDEN, expected))

    def string(self, name: String) raises -> Optional[String]:
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() != TomlKind.STRING:
            raise self.wrong(name, "a string")
        return value.as_string()

    def boolean(self, name: String) raises -> Optional[Bool]:
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() != TomlKind.BOOLEAN:
            raise self.wrong(name, "a boolean")
        return value.as_bool()

    def integer(
        self, name: String, type_name: String, low: Int64, high: Int64
    ) raises -> Optional[Int64]:
        """An integer of the Rust type `type_name`, which takes `low..=high`."""
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() != TomlKind.INTEGER:
            raise self.wrong(name, type_name)
        var n = value.as_int()
        if n < low or n > high:
            raise self.wrong(name, type_name)
        return n

    def unsigned(self, name: String, bits: Int) raises -> Optional[UInt64]:
        """An unsigned integer of `bits` bits (`u8`, `u16`, `u32`, `u64`)."""
        var high = Int64.MAX if bits >= 63 else (Int64(1) << Int64(bits)) - 1
        var got = self.integer(name, String("u", bits), 0, high)
        if not got:
            return None
        return UInt64(got.value())

    def duration_ms(self, name: String) raises -> Optional[UInt64]:
        """A duration, in milliseconds."""
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() != TomlKind.STRING:
            raise self.wrong(name, DURATION_EXPECTED)
        var ms = parse_duration_ms(value.as_string())
        if not ms:
            raise self.wrong(name, DURATION_EXPECTED)
        return ms.value()

    def size(self, name: String) raises -> Optional[UInt64]:
        """A size in bytes: an integer, or a string with its unit."""
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() == TomlKind.INTEGER:
            var n = value.as_int()
            if n < 0:
                raise refusal(self.key(name), "a size is not negative")
            return UInt64(n)
        if value.kind() != TomlKind.STRING:
            raise self.wrong(name, 'a number of bytes, or a string such as "500GiB"')
        var bytes = parse_size(value.as_string())
        if not bytes:
            raise refusal(self.key(name), SIZE_REFUSAL)
        return bytes.value()

    def rate(self, name: String) raises -> Optional[UInt64]:
        """A rate in bytes a second (`off` is 0)."""
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() != TomlKind.STRING:
            raise self.wrong(name, RATE_EXPECTED)
        var bytes = parse_rate(value.as_string())
        if not bytes:
            raise self.wrong(name, RATE_EXPECTED)
        return bytes.value()

    def strings(self, name: String) raises -> Optional[List[String]]:
        """A list of strings."""
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() != TomlKind.ARRAY:
            raise self.wrong(name, "a sequence")
        var out = List[String]()
        for i in range(len(value)):
            ref item = value.at(i)
            if item.kind() != TomlKind.STRING:
                raise self.wrong(name, "a string")
            out.append(item.as_string())
        return out^

    def table_of(self, name: String) raises -> Optional[Section]:
        """A table under this one, named `{place}.{name}`."""
        if not self.has(name):
            return None
        ref value = self.table.get(name)
        if value.kind() != TomlKind.TABLE:
            raise self.wrong(name, "a table")
        return Section(self.key(name), value)

    def kind_of(self, name: String) raises -> TomlKind:
        return self.table.get(name).kind()


def doc_table(doc: TomlValue, name: String) raises -> Optional[Section]:
    """The top-level table `name` of the file, none when it is not there;
    refused when it is there and is not a table."""
    if not doc.has(name):
        return None
    ref value = doc.get(name)
    if value.kind() != TomlKind.TABLE:
        raise refusal(name, String(HIDDEN, "a table"))
    return Section(name, value)
