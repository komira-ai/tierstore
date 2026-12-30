# =============================================================================
# provider_names.mojo: the name of a source of the mount provider, and the
# path under the mount where its tree appears (the Rust release's
# crates/tierstore/src/server/provider/names.rs).
#
# A source is who asks (the agent), for which run, its place in the job (the
# index) and the attempt of the run (0: the agent counts none). Its path is
# made of the name alone, so a release, a sweep and a mount after a restart
# find the tree with nothing the process remembered:
#
#   mount-provider/<agent>/<run>/<index>             (attempt 0)
#   mount-provider/<agent>/<run>/a<attempt>/<index>  (attempt 1 or more)
#
# the agent and the run in lowercase hex of their bytes (so any text is a
# valid name of the mount, and no two names give one path), the index and the
# attempt in decimal. Two attempts of one run are two sources with two paths,
# and none is inside another (an index is digits alone, an attempt's name
# begins with `a`). Every placement of an agent is below
# `mount-provider/<agent>/`.
# =============================================================================

from std.collections import Optional

from .provider_error import ProviderError
from .provider_wire import Source, is_utf8

comptime ROOT = "mount-provider"
"""The first name of every path the provider places a tree at."""

comptime MAX_NAME_BYTES = 120
"""The longest agent or run, in bytes: its hex, twice as long, is still a
name of the mount (at most 255 bytes)."""

comptime LONGEST_PATH = 14 + 1 + 2 * MAX_NAME_BYTES + 1 + 2 * MAX_NAME_BYTES + 2 + 20 + 1 + 10
"""The longest path of a source, in bytes: its agent and run at
`MAX_NAME_BYTES` (twice that in hex), its attempt and index at their most
digits (20 of a 64-bit number, 10 of a 32-bit one), after `mount-provider`
(14 bytes)."""

comptime _HEX = "0123456789abcdef"


struct SourceId(Copyable, Equatable, Movable, Writable):
    """One source of one run of one agent. It writes its path."""

    var agent: String
    var run: String
    var index: UInt32
    var attempt: UInt64
    """The attempt of the run on the agent, 0 if the agent named none."""

    def __init__(out self, var agent: String, var run: String, index: UInt32, attempt: UInt64):
        self.agent = agent^
        self.run = run^
        self.index = index
        self.attempt = attempt

    @staticmethod
    def of(source: Optional[Source]) raises ProviderError -> SourceId:
        """The source a request names. Refused INVALID_ARGUMENT for no
        source (`no source`), or an agent or a run that is empty or longer
        than `MAX_NAME_BYTES`, the agent first."""
        if not source:
            raise ProviderError.invalid("no source")
        ref named = source.value()
        check_name("agent", named.agent)
        check_name("run", named.run)
        return SourceId(named.agent.copy(), named.run.copy(), named.index, named.attempt)

    def unnumbered(self) -> SourceId:
        """The same source as an agent that names no attempt names it: what
        a provider before attempts placed."""
        return SourceId(self.agent.copy(), self.run.copy(), self.index, 0)

    def run_dir(self) -> String:
        """The directory of the paths of every source of the attempt of the
        run, with no `/` at the end."""
        var run = String(agent_dir(self.agent), _hex_of(self.run))
        if self.attempt == 0:
            return run^
        return String(run, "/a", self.attempt)

    def path(self) -> String:
        """The path under the mount where the source's tree appears."""
        return String(self.run_dir(), "/", self.index)

    def __eq__(self, other: Self) -> Bool:
        return (
            self.agent == other.agent
            and self.run == other.run
            and self.index == other.index
            and self.attempt == other.attempt
        )

    def __ne__(self, other: Self) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.path())


def check_name(what: String, name: String) raises ProviderError:
    """Refuses an agent or a run (`what`) that is empty or longer than
    `MAX_NAME_BYTES`: INVALID_ARGUMENT, `the <what> is 1 to 120 bytes`."""
    if name.byte_length() == 0 or name.byte_length() > MAX_NAME_BYTES:
        raise ProviderError.invalid(String("the ", what, " is 1 to ", MAX_NAME_BYTES, " bytes"))


def agent_dir(agent: String) -> String:
    """The directory of every path of `agent`, with its `/` at the end."""
    return String(ROOT, "/", _hex_of(agent), "/")


def source_of(path: String, agent: String) -> Optional[SourceId]:
    """The source whose path is `path`, a path of the mount, if it is the
    path of a source of `agent` exactly as `SourceId.path` makes it."""
    var dir = agent_dir(agent)
    if not path.startswith(dir):
        return None
    var rest = String(path[byte = dir.byte_length() :])
    var parts = rest.split("/")
    if len(parts) != 2 and len(parts) != 3:
        return None
    var run = _text_of_hex(String(parts[0]))
    if not run:
        return None
    var attempt = UInt64(0)
    var index_text = String(parts[len(parts) - 1])
    if len(parts) == 3:
        var named = String(parts[1])
        if not named.startswith("a"):
            return None
        var number = _decimal(String(named[byte = 1 :]), UInt64.MAX)
        if not number:
            return None
        attempt = number.value()
    var index = _decimal(index_text, UInt64(UInt32.MAX))
    if not index:
        return None
    var id = SourceId(agent.copy(), run.value().copy(), UInt32(index.value()), attempt)
    if id.path() != path:
        return None
    return id^


def source_at(path: String) -> Optional[SourceId]:
    """The source whose path is `path`, whatever its agent, if it is a path
    `SourceId.path` makes."""
    var head = String(ROOT, "/")
    if not path.startswith(head):
        return None
    var rest = String(path[byte = head.byte_length() :])
    var parts = rest.split("/")
    if len(parts) < 2:
        return None
    var agent = _text_of_hex(String(parts[0]))
    if not agent:
        return None
    return source_of(path, agent.value())


def _hex_of(text: String) -> String:
    """The lowercase hex of the bytes of `text`."""
    var digits = _HEX.as_bytes()
    var out = String(capacity_bytes=2 * text.byte_length())
    for b in text.as_bytes():
        out += chr(Int(digits[Int(b >> 4)]))
        out += chr(Int(digits[Int(b & 0x0F)]))
    return out^


def _nibble(b: UInt8) -> Int:
    """The value of a lowercase hex digit, or -1."""
    if b >= 48 and b <= 57:
        return Int(b) - 48
    if b >= 97 and b <= 102:
        return Int(b) - 87
    return -1


def _text_of_hex(hex: String) -> Optional[String]:
    """The UTF-8 text whose lowercase hex `hex` is, if it is one."""
    var b = hex.as_bytes()
    if len(b) % 2 != 0:
        return None
    var bytes = List[UInt8](capacity=len(b) // 2)
    for i in range(0, len(b), 2):
        var high = _nibble(b[i])
        var low = _nibble(b[i + 1])
        if high < 0 or low < 0:
            return None
        bytes.append(UInt8(high * 16 + low))
    if not is_utf8(bytes):
        return None
    return String(unsafe_from_utf8=Span(bytes))


def _decimal(text: String, most: UInt64) -> Optional[UInt64]:
    """The number `text` writes in decimal, at most `most`, with no sign and
    no leading zero (but `0` itself)."""
    var b = text.as_bytes()
    if len(b) == 0 or (len(b) > 1 and b[0] == 48):
        return None
    var value = UInt64(0)
    for digit in b:
        if digit < 48 or digit > 57:
            return None
        var d = UInt64(digit - 48)
        if value > (most - d) // 10:
            return None
        value = value * 10 + d
    return value
