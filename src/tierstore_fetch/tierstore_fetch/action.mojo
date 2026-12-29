# =============================================================================
# action.mojo: what the engine asks its caller to do, and the ticket of a
# wait.
#
# The engine does no I/O (the Rust engine's tasks in crates/tierstore-fetch
# do it themselves): it hands its caller an `Action` for each piece of I/O,
# and the caller gives the result back as an event of the engine, under the
# action's id. The kinds: open a pack's entry (`ACTION_OPEN`), LOCATE a key
# (`ACTION_LOCATE`), send a part's GET (`ACTION_GET`) or cancel one
# (`ACTION_CANCEL`), check a cell's bytes against its digest
# (`ACTION_VERIFY`, the hashing of verify.rs), publish a cell
# (`ACTION_PUBLISH`), read back and check a `recheck` cell
# (`ACTION_RECHECK`), and report a bad range to the upstream
# (`ACTION_REPORT`).
# =============================================================================

from tierstore_cache import PackId

from .ids import ByteRange, Class
from .upstream import Digest, GetRequest, Source

comptime ACTION_OPEN = UInt8(0)
"""Open the entry of `pack` (`size` bytes) for fill `id`: answered by
`opened` or `open_failed`."""
comptime ACTION_LOCATE = UInt8(1)
"""LOCATE `key` at `class_`: answered by `located` or `locate_failed`."""
comptime ACTION_GET = UInt8(2)
"""Send `request` as GET `id`: answered by `get_waiting`, `get_out`,
`get_answer`, `get_chunk`, `get_end` and `get_failed`."""
comptime ACTION_CANCEL = UInt8(3)
"""Cancel GET `id`: no event of it is taken after this."""
comptime ACTION_VERIFY = UInt8(4)
"""Check the bytes of job `id` (`job_bytes`), cell `cell` of `pack`, against
`expected`: answered by `verified`."""
comptime ACTION_PUBLISH = UInt8(5)
"""Publish the `len` bytes of job `id` as cell `cell` of `pack`: answered by
`published`."""
comptime ACTION_RECHECK = UInt8(6)
"""Read back cell `cell` of `pack` and check it against `expected` (none:
no digest): answered by `rechecked`."""
comptime ACTION_REPORT = UInt8(7)
"""Report `range` of `key` as bad (`report`, a `REPORT_*`) to `source`'s
node. No event answers it."""

comptime VERDICT_MATCH = UInt8(0)
"""The bytes matched their digest."""
comptime VERDICT_MISMATCH = UInt8(1)
"""The bytes did not match their digest."""


struct Action(Copyable, Movable, Writable):
    """One piece of I/O the engine asks for: `kind` (`ACTION_*`) and the
    fields of that kind; the others are zero or none."""

    var kind: UInt8
    var id: UInt64
    """The fill, LOCATE, GET or job the answer names."""
    var pack: Optional[PackId]
    var size: UInt64
    var key: String
    var class_: Class
    var request: Optional[GetRequest]
    var cell: UInt32
    var expected: Optional[Digest]
    var len: UInt64
    var source: Optional[Source]
    var range: ByteRange
    var report: UInt8

    def __init__(out self, kind: UInt8, id: UInt64):
        """An action of `kind` for `id` with every other field zero."""
        self.kind = kind
        self.id = id
        self.pack = None
        self.size = 0
        self.key = String()
        self.class_ = Class.DEMAND
        self.request = None
        self.cell = 0
        self.expected = None
        self.len = 0
        self.source = None
        self.range = ByteRange(0, 0)
        self.report = 0

    @staticmethod
    def open(fill: UInt64, pack: PackId, size: UInt64) -> Action:
        """Open `pack`'s entry for `fill`."""
        var a = Action(ACTION_OPEN, fill)
        a.pack = pack.copy()
        a.size = size
        return a^

    @staticmethod
    def locate(id: UInt64, key: String, class_: Class) -> Action:
        """LOCATE `key`."""
        var a = Action(ACTION_LOCATE, id)
        a.key = key
        a.class_ = class_
        return a^

    @staticmethod
    def get(id: UInt64, var request: GetRequest) -> Action:
        """Send `request` as GET `id`."""
        var a = Action(ACTION_GET, id)
        a.request = request^
        return a^

    @staticmethod
    def cancel(id: UInt64) -> Action:
        """Cancel GET `id`."""
        return Action(ACTION_CANCEL, id)

    @staticmethod
    def verify(job: UInt64, pack: PackId, cell: UInt32, expected: Digest) -> Action:
        """Check job `job`'s bytes, cell `cell` of `pack`, against
        `expected`."""
        var a = Action(ACTION_VERIFY, job)
        a.pack = pack.copy()
        a.cell = cell
        a.expected = expected.copy()
        return a^

    @staticmethod
    def publish(job: UInt64, pack: PackId, cell: UInt32, len: UInt64) -> Action:
        """Publish job `job`'s `len` bytes as cell `cell` of `pack`."""
        var a = Action(ACTION_PUBLISH, job)
        a.pack = pack.copy()
        a.cell = cell
        a.len = len
        return a^

    @staticmethod
    def recheck(job: UInt64, pack: PackId, cell: UInt32, expected: Optional[Digest]) -> Action:
        """Read back cell `cell` of `pack` and check it against
        `expected`."""
        var a = Action(ACTION_RECHECK, job)
        a.pack = pack.copy()
        a.cell = cell
        a.expected = expected.copy()
        return a^

    @staticmethod
    def report_range(key: String, var source: Source, range: ByteRange, report: UInt8) -> Action:
        """Report `range` of `key` to `source`'s node."""
        var a = Action(ACTION_REPORT, 0)
        a.key = key
        a.source = source^
        a.range = range
        a.report = report
        return a^

    def write_to[W: Writer](self, mut writer: W):
        """The kind's name and the id."""
        var names: List[String] = ["open", "locate", "get", "cancel", "verify", "publish", "recheck", "report"]
        writer.write(names[Int(self.kind)] if Int(self.kind) < len(names) else String("?"), " ", self.id)


@fieldwise_init
struct WaitId(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The ticket of a wait the engine started (`FetchEngine.wait`)."""

    var value: UInt64

    def __eq__(self, other: WaitId) -> Bool:
        return self.value == other.value

    def __ne__(self, other: WaitId) -> Bool:
        return self.value != other.value

    def write_to[W: Writer](self, mut writer: W):
        """`wait(N)`."""
        writer.write("wait(", self.value, ")")
