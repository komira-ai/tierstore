# =============================================================================
# testing_entry.mojo: an entry store in memory for the engine's tests, and the
# gate a test holds publishes on.
#
# A port of the parts of crates/tierstore-fetch-api/src/fake/entry.rs that the
# engine and its tests use (`MemEntry`, `MemEntryStore`) and of
# crates/tierstore-fetch/tests/support/gated.rs (`PublishGate`):
#
# - `MemEntry` is one pack's cells and bytes. Every change of a cell is a CAS
#   of its byte through tierstore_cache's `Transition` table, as the Rust fake
#   makes it. `publish` writes the bytes of a claimed cell of the right length
#   and makes it present; a cell that is not claimed is refused and stays as
#   it is; bytes of another length return the cell to absent. Holds are
#   counted per holder. It is a handle: its copies are one entry.
# - `MemEntryStore` keeps one entry per pack. `remove` refuses a held entry.
#   `fail_first_open(pack)` makes the next open of that pack fail once (the
#   Rust tests' `FlakyStore`).
# - `PublishGate` decides when a publish the engine asked for returns. While
#   it is off (the default) every publish returns at once. Once on
#   (`Rig.gate_publishes`), a publish is held until the test releases one
#   (`release(n)`), opens the gate (`open()`), or names its pack as passing
#   (`pass_key`); `fail(key, cell)` makes that cell's publish fail at once
#   (the cell is abandoned); `write_first(key)` writes the cell before the
#   publish is held, so the cell is present while its publish has not
#   returned.
#
# Every error raised here starts with `EntryError:`.
# =============================================================================

from std.collections import Dict
from std.memory import ArcPointer

from tierstore_cache import CELL_BYTES, CellByte, CellState, HolderId, PackId, Transition, cell_count

from .entry import Entry, SETTLE_EXPIRE_BAD, SETTLE_RECHECK_FAILED, SETTLE_RECHECK_OK


def _named(pack: PackId) -> String:
    return String("EntryError: pack `", pack.key, "`")


struct _EntryState(Movable):
    var pack: PackId
    var size: UInt64
    # One byte per cell: a `CellByte`.
    var cells: List[UInt8]
    # The bytes of each cell; empty until the cell is written (its bytes
    # read 0).
    var data: List[List[UInt8]]
    # Holds per holder.
    var holders: Dict[UInt64, Int]

    def __init__(out self, pack: PackId, size: UInt64, cells: Int):
        self.pack = pack.copy()
        self.size = size
        self.cells = List[UInt8](length=cells, fill=UInt8(0))
        self.data = List[List[UInt8]](length=cells, fill=List[UInt8]())
        self.holders = Dict[UInt64, Int]()


struct MemEntry(Copyable, Entry, Movable):
    """One pack's cells and bytes in memory (module header). Copies share
    the entry."""

    var _s: ArcPointer[_EntryState]

    def __init__(out self, pack: PackId, size: UInt64):
        """An entry of `size` bytes, every cell absent and every byte 0.
        The store refuses a pack of more than `UInt32.MAX` cells before it
        makes one."""
        self._s = ArcPointer[_EntryState](_EntryState(pack, size, Int(cell_count(size))))

    def pack(self) -> PackId:
        """The entry's pack."""
        return self._s[].pack.copy()

    def size(self) -> UInt64:
        """The pack's size in bytes."""
        return self._s[].size

    def cell_count(self) -> UInt32:
        """The pack's cells."""
        return UInt32(len(self._s[].cells))

    def _set(self, cell: UInt32, bytes: Span[UInt8, _]):
        var out = List[UInt8](capacity=len(bytes))
        out.extend(bytes)
        self._s[].data[Int(cell)] = out^

    def _byte(self, i: UInt64) -> UInt8:
        ref cell = self._s[].data[Int(i // CELL_BYTES)]
        var at = Int(i % CELL_BYTES)
        if at >= len(cell):
            return 0
        return cell[at]

    def _range(self, cell: UInt32) -> Tuple[Int, Int]:
        var start = UInt64(cell) * CELL_BYTES
        var end = min(start + CELL_BYTES, self._s[].size)
        return (Int(start), Int(end))

    def _cas(self, cell: UInt32, t: Transition) -> Bool:
        if Int(cell) >= len(self._s[].cells):
            return False
        var next = t.apply(CellByte(self._s[].cells[Int(cell)]))
        if not next:
            return False
        self._s[].cells[Int(cell)] = next.value().value
        return True

    # ---- Entry ----

    def cell_state(self, cell: UInt32) -> Optional[CellState]:
        if Int(cell) >= len(self._s[].cells):
            return None
        return CellByte(self._s[].cells[Int(cell)]).state()

    def claim(mut self, cell: UInt32) -> Bool:
        return self._cas(cell, Transition.CLAIM)

    def abandon(mut self, cell: UInt32):
        _ = self._cas(cell, Transition.ABANDON)

    def mark_bad(mut self, cell: UInt32):
        _ = self._cas(cell, Transition.MARK_BAD)

    def settle(mut self, cell: UInt32, how: UInt8) -> Bool:
        if how == SETTLE_RECHECK_OK:
            return self._cas(cell, Transition.RECHECK_OK)
        if how == SETTLE_RECHECK_FAILED:
            return self._cas(cell, Transition.RECHECK_FAILED)
        return self._cas(cell, Transition.EXPIRE_BAD)

    def hold(mut self, holder: HolderId):
        var n = self._s[].holders.get(holder.value, 0)
        self._s[].holders[holder.value] = n + 1

    def release(mut self, holder: HolderId) -> Bool:
        var n = self._s[].holders.get(holder.value, 0)
        if n == 0:
            return False
        if n == 1:
            _ = self._s[].holders.pop(holder.value, 0)
        else:
            self._s[].holders[holder.value] = n - 1
        return True

    # ---- What the tests and the driver use ----

    def holders(self) -> Int:
        """The distinct holders of the entry."""
        return len(self._s[].holders)

    def hold_as(self, holder: HolderId):
        """`hold`, through a handle the test keeps."""
        var me = self.copy()
        me.hold(holder)

    def release_as(self, holder: HolderId) -> Bool:
        """`release`, through a handle the test keeps."""
        var me = self.copy()
        return me.release(holder)

    def publish(self, cell: UInt32, bytes: Span[UInt8, _]) raises:
        """Writes the bytes of claimed `cell` and makes it present. A cell
        that is not claimed is refused and left as it is; bytes of another
        length than the cell's return it to absent and are refused."""
        var state = self.cell_state(cell)
        if not state or state.value() != CellState.CLAIMED:
            raise Error(String(_named(self._s[].pack), ": cell ", cell, " is not claimed"))
        var r = self._range(cell)
        if len(bytes) != r[1] - r[0]:
            _ = self._cas(cell, Transition.ABANDON)
            raise Error(
                String(_named(self._s[].pack), ": cell ", cell, " needs ", r[1] - r[0], " bytes, ", len(bytes), " given")
            )
        self._set(cell, bytes)
        _ = self._cas(cell, Transition.PUBLISH)

    def read_cell(self, cell: UInt32) raises -> List[UInt8]:
        """The bytes of a `present` or `recheck` cell; any other is
        refused."""
        var state = self.cell_state(cell)
        if not state or (state.value() != CellState.PRESENT and state.value() != CellState.RECHECK):
            raise Error(String(_named(self._s[].pack), ": cell ", cell, " is not readable"))
        var r = self._range(cell)
        return self.bytes(UInt64(r[0]), UInt64(r[1]))

    def restore_as_recheck(self, cell: UInt32, bytes: List[UInt8]) raises:
        """`cell` holds `bytes` from another boot: `recheck`, as a journal
        restores it. Bytes of another length than the cell's are refused."""
        if Int(cell) >= len(self._s[].cells):
            raise Error(String(_named(self._s[].pack), ": cell ", cell, " is out of range"))
        var r = self._range(cell)
        if len(bytes) != r[1] - r[0]:
            raise Error(
                String(_named(self._s[].pack), ": cell ", cell, " needs ", r[1] - r[0], " bytes, ", len(bytes), " given")
            )
        self._set(cell, bytes)
        self._s[].cells[Int(cell)] = CellByte.of(CellState.RECHECK, False).value

    def evict(self, cell: UInt32, t: Transition) -> Bool:
        """A CAS of the evictor (`BEGIN_EVICT`, `ABORT_EVICT`,
        `FINISH_EVICT`); `FINISH_EVICT` also zeroes the cell's bytes, as a
        punch does."""
        if not self._cas(cell, t):
            return False
        if t == Transition.FINISH_EVICT:
            self._s[].data[Int(cell)] = List[UInt8]()
        return True

    def bytes(self, start: UInt64, end: UInt64) -> List[UInt8]:
        """The bytes `start` to `end - 1` (an unwritten byte is 0; a range
        past the pack gives nothing)."""
        if end > self._s[].size or start > end:
            return List[UInt8]()
        var out = List[UInt8](capacity=Int(end - start))
        for i in range(start, end):
            out.append(self._byte(i))
        return out^

    def states(self) -> List[CellState]:
        """The state of every cell (a byte that is no state reads absent)."""
        var out = List[CellState](capacity=len(self._s[].cells))
        for i in range(len(self._s[].cells)):
            var s = CellByte(self._s[].cells[i]).state()
            out.append(s.value() if s else CellState.ABSENT)
        return out^


struct _StoreState(Movable):
    var packs: List[PackId]
    var entries: List[MemEntry]
    var fail_once: List[PackId]

    def __init__(out self):
        self.packs = List[PackId]()
        self.entries = List[MemEntry]()
        self.fail_once = List[PackId]()

    def find(self, pack: PackId) -> Int:
        for i in range(len(self.packs)):
            if self.packs[i] == pack:
                return i
        return -1


struct MemEntryStore(Copyable, Movable):
    """The entries of the tests, one per pack (module header). Copies share
    the store."""

    var _s: ArcPointer[_StoreState]

    def __init__(out self):
        self._s = ArcPointer[_StoreState](_StoreState())

    def fail_first_open(self, pack: PackId):
        """The next open of `pack` fails, once."""
        self._s[].fail_once.append(pack.copy())

    def open(self, pack: PackId, size: UInt64) raises -> MemEntry:
        """The entry of `pack`, made with every cell absent if there is none.
        An entry of another size, or a pack of more than `UInt32.MAX` cells,
        is refused."""
        for i in range(len(self._s[].fail_once)):
            if self._s[].fail_once[i] == pack:
                _ = self._s[].fail_once.pop(i)
                raise Error(String(_named(pack), ": too large to open (", size, " bytes)"))
        var at = self._s[].find(pack)
        if at >= 0:
            var e = self._s[].entries[at].copy()
            if e.size() != size:
                raise Error(String(_named(pack), ": size ", size, " asked, ", e.size(), " held"))
            return e^
        if cell_count(size) > UInt64(UInt32.MAX):
            raise Error(String(_named(pack), ": too large to open (", size, " bytes)"))
        var e = MemEntry(pack, size)
        self._s[].packs.append(pack.copy())
        self._s[].entries.append(e.copy())
        return e^

    def get(self, pack: PackId) -> Optional[MemEntry]:
        """The entry of `pack`, if it is open."""
        var at = self._s[].find(pack)
        if at < 0:
            return None
        return self._s[].entries[at].copy()

    def remove(self, pack: PackId) -> Bool:
        """Removes the entry of `pack` if nobody holds it; whether it did."""
        var at = self._s[].find(pack)
        if at < 0 or self._s[].entries[at].holders() > 0:
            return False
        _ = self._s[].packs.pop(at)
        _ = self._s[].entries.pop(at)
        return True

    def packs(self) -> List[PackId]:
        """The packs with an entry."""
        return self._s[].packs.copy()


@fieldwise_init
struct Started(Copyable, Equatable, Movable, Writable):
    """A publish that started: its pack's key and its cell."""

    var key: String
    var cell: UInt32

    def __eq__(self, other: Started) -> Bool:
        return self.key == other.key and self.cell == other.cell

    def __ne__(self, other: Started) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write("(", self.key, ", ", self.cell, ")")


@fieldwise_init
struct Publishes(Copyable, Movable):
    """The publishes so far: those started, in order, those not yet
    returned, and those returned."""

    var started: List[Started]
    var in_flight: Int
    var returned: Int


struct _GateState(Movable):
    var on: Bool
    var open: Bool
    var permits: Int
    var passing: List[String]
    var failing: List[Started]
    var written_first: List[String]
    var publishes: Publishes

    def __init__(out self):
        self.on = False
        self.open = False
        self.permits = 0
        self.passing = List[String]()
        self.failing = List[Started]()
        self.written_first = List[String]()
        self.publishes = Publishes(List[Started](), 0, 0)


def _has(keys: List[String], key: String) -> Bool:
    for i in range(len(keys)):
        if keys[i] == key:
            return True
    return False


struct PublishGate(Copyable, Movable):
    """When the engine's publishes return (module header). Copies share the
    gate."""

    var _s: ArcPointer[_GateState]

    def __init__(out self):
        self._s = ArcPointer[_GateState](_GateState())

    def turn_on(self):
        """From now on a publish is held unless released (the Rust tests'
        `GatedStore`)."""
        self._s[].on = True

    def release(self, n: Int):
        """`n` held publishes may return."""
        self._s[].permits += n

    def open(self):
        """Every held publish returns, now and later."""
        self._s[].open = True

    def pass_key(self, key: String):
        """Publishes of the pack of `key` are not held."""
        self._s[].passing.append(key)

    def write_first(self, key: String):
        """Publishes of the pack of `key` write the cell before they are
        held."""
        self._s[].written_first.append(key)

    def fail(self, key: String, cell: UInt32):
        """The publish of `cell` of the pack of `key` fails (the cell is
        abandoned)."""
        self._s[].failing.append(Started(key, cell))

    def publishes(self) -> Publishes:
        """The publishes so far."""
        return self._s[].publishes.copy()

    # ---- The driver's side ----

    def start(self, key: String, cell: UInt32) -> Tuple[Bool, Bool, Bool]:
        """Records a publish that starts; whether it fails, whether it is
        held, and whether it writes before it is held."""
        self._s[].publishes.started.append(Started(key, cell))
        self._s[].publishes.in_flight += 1
        var fails = False
        for i in range(len(self._s[].failing)):
            if self._s[].failing[i] == Started(key, cell):
                fails = True
        var held = self._s[].on and not _has(self._s[].passing, key)
        return (fails, held, _has(self._s[].written_first, key))

    def may_return(self) -> Bool:
        """Whether a held publish may return now; takes a permit when the
        gate is not open."""
        if self._s[].open:
            return True
        if self._s[].permits > 0:
            self._s[].permits -= 1
            return True
        return False

    def returned(self):
        """Records a publish that returned."""
        self._s[].publishes.in_flight -= 1
        self._s[].publishes.returned += 1
