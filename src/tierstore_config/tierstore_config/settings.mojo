# =============================================================================
# settings.mojo: what a node file loads to.
#
# `Settings` holds every setting the file sets or leaves to its default, by
# the key the file spells it with (`server.max_connections`,
# `interface.fs.threads`, `policy[0].prefix`), as one canonical text: a
# number in decimal (a duration in milliseconds, a size in bytes), `true` or
# `false`, a string as it is, a list as `["a", "b"]`. Two files that ask for
# the same node load to equal settings, however each spells it: an old name
# and its new name (`server.listen` and an `s3` interface), a default left
# out and the default written.
# =============================================================================

from std.collections import Dict

from .units import quoted


struct Settings(Copyable, Equatable, Movable, Writable):
    """The resolved settings of a node file, by key."""

    var _values: Dict[String, String]
    var _lists: Dict[String, List[String]]

    def __init__(out self):
        self._values = Dict[String, String]()
        self._lists = Dict[String, List[String]]()

    def put(mut self, key: String, value: String):
        self._values[key] = value

    def put_number(mut self, key: String, value: UInt64):
        self._values[key] = String(value)

    def put_flag(mut self, key: String, value: Bool):
        self._values[key] = String("true") if value else String("false")

    def put_list(mut self, key: String, values: List[String]):
        var out = String("[")
        for i in range(len(values)):
            if i > 0:
                out += ", "
            out += quoted(values[i])
        self._values[key] = out + "]"
        self._lists[key] = values.copy()

    def has(self, key: String) -> Bool:
        return key in self._values

    def text(self, key: String) raises -> String:
        """The setting's canonical text; raises for a key it does not hold."""
        var got = self._values.get(key)
        if not got:
            raise Error(String("no setting ", key))
        return got.value()

    def number(self, key: String) raises -> UInt64:
        """A number setting (a count, bytes, or milliseconds)."""
        var text = self.text(key)
        var value: UInt64 = 0
        for b in text.as_bytes():
            if b < 48 or b > 57:
                raise Error(String("the setting ", key, " is not a number"))
            value = value * 10 + UInt64(b - 48)
        return value

    def list(self, key: String) raises -> List[String]:
        """A list setting's items; raises for a key that is not a list."""
        var got = self._lists.get(key)
        if not got:
            raise Error(String("no list setting ", key))
        return got.value().copy()

    def flag(self, key: String) raises -> Bool:
        return self.text(key) == "true"

    def keys(self) -> List[String]:
        """Every key held, sorted."""
        var out = List[String]()
        for entry in self._values.items():
            out.append(entry.key)
        sort(out)
        return out^

    def __eq__(self, other: Self) -> Bool:
        if len(self._values) != len(other._values):
            return False
        for entry in self._values.items():
            var theirs = other._values.get(entry.key)
            if not theirs or theirs.value() != entry.value:
                return False
        return True

    def write_to[W: Writer](self, mut writer: W):
        """One `key = value` line per setting, sorted by key."""
        for key in self.keys():
            writer.write(key, " = ", self._values.get(key).value(), "\n")
