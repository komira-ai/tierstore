# =============================================================================
# obj_index.mojo: what the `obj/` tree holds, in memory
#
# `ObjIndex` keeps one `ObjEntry` per object (its size, tag, modification time,
# origin, seed and whether its files were seen) and the order of last use. The
# order, the count budget and the byte budget are `LruIndex[String]`'s: the
# count budget is the bound on objects (`MOST_CACHE_OBJECTS` unless the caller
# lowers it) and the byte budget is the cache's. Both hold after every call. An
# insert past either evicts the least recently used objects first and hands
# their names back, oldest first, so the caller removes their files.
#
# `pass_need` and `evict_pass` are the budget and count parts of the Rust
# release's eviction pass: nothing is due while the cache holds no more than
# the high water mark, and past it the pass removes the oldest down to the low
# water mark. The pass names the reason of each removal: the bytes due come
# first (`for_budget`), then the objects due (`for_count`).
#
# Errors start with `ObjIndexError: `.
# =============================================================================

from containers.lru_index import LruIndex

from .sidecar import Origin

comptime MOST_CACHE_OBJECTS: Int = 16_777_216
"""The most objects the index holds unless the caller lowers it."""

comptime _INT_MAX: UInt64 = 9_223_372_036_854_775_807


@fieldwise_init
struct ObjEntry(Copyable, Movable):
    """One object of `obj/`."""

    var hex: String
    """The object's name: the hex of its key's digest."""
    var size: UInt64
    var tag: String
    var modified: UInt64
    var origin: Origin
    var seed: UInt64
    """The time of its data file when a scan found it; the `seed` of its saved
    line; 0 when the cache put it in."""
    var verified: Bool
    """False for an entry loaded from the saved index."""


@fieldwise_init
struct PassNeed(Copyable, ImplicitlyCopyable, Movable):
    """What a pass must remove: `bytes` to free and `objects` to remove."""

    var bytes: UInt64
    var objects: Int


@fieldwise_init
struct ObjPass(Copyable, Movable):
    """What a pass removed: the names oldest first, the bytes they held, and
    how many went for the budget and for the count."""

    var evicted: List[String]
    var freed: UInt64
    var for_budget: Int
    var for_count: Int


def _percent_of(total: UInt64, percent: UInt8) -> UInt64:
    """`percent` percent of `total`, rounded down, without overflow (a result
    past UInt64.MAX is UInt64.MAX)."""
    var p = UInt64(percent)
    var whole = total // 100
    var part = (total % 100) * p // 100
    if p != 0 and whole > (UInt64.MAX - part) // p:
        return UInt64.MAX
    return whole * p + part


def _share_of(most: Int, percent: UInt8) -> Int:
    """`percent` percent of `most`, rounded down."""
    var share = _percent_of(UInt64(most), percent)
    if share > _INT_MAX:
        return Int(_INT_MAX)
    return Int(share)


def _minus(a: UInt64, b: UInt64) -> UInt64:
    """`a - b`, or 0 when `b` is more."""
    if a > b:
        return a - b
    return 0


def _order_of(most: Int, budget: Int) raises -> LruIndex[String]:
    """The recency order, its refusals worded with this module's prefix."""
    try:
        return LruIndex[String](most, budget)
    except e:
        raise Error(String("ObjIndexError: ", e))


struct ObjIndex(Movable, Sized):
    """The objects of `obj/` held within a byte budget and a count budget, in
    the order of last use."""

    var _order: LruIndex[String]
    var _entries: Dict[String, ObjEntry]
    var _ticks: Dict[String, Int]
    var _next_tick: Int
    var _budget: UInt64
    var _most: Int

    def __init__(
        out self, budget_bytes: UInt64, most_objects: Int = MOST_CACHE_OBJECTS
    ) raises:
        """Make an empty index.

        Raises:
            "ObjIndexError: " and the `LruIndex` message when the budget is 0
            or `most_objects` is below 1, or "ObjIndexError: the byte budget
            must be at most <Int.MAX>, got <n>" when the budget is past Int.MAX.
        """
        if budget_bytes > _INT_MAX:
            raise Error(
                String(
                    "ObjIndexError: the byte budget must be at most ",
                    _INT_MAX,
                    ", got ",
                    budget_bytes,
                )
            )
        self._order = _order_of(most_objects, Int(budget_bytes))
        self._entries = Dict[String, ObjEntry]()
        self._ticks = Dict[String, Int]()
        self._next_tick = 0
        self._budget = budget_bytes
        self._most = most_objects

    def __len__(self) -> Int:
        return len(self._entries)

    def __contains__(self, hex: String) -> Bool:
        return hex in self._entries

    def bytes(self) -> UInt64:
        """The sum of the sizes of the objects held."""
        return UInt64(self._order.used_bytes())

    def budget_bytes(self) -> UInt64:
        return self._budget

    def most_objects(self) -> Int:
        return self._most

    def get(self, hex: String) -> Optional[ObjEntry]:
        """The entry of `hex`; no use is counted."""
        return self._entries.get(hex)

    def insert(
        mut self, var entry: ObjEntry, mut evicted: List[String]
    ) raises -> Bool:
        """Hold `entry` as the most recently used, replacing the entry of its
        hex. The least recently used others are evicted until both budgets
        hold; their names are appended to `evicted`, oldest first.

        Returns:
            False, and nothing changes, when the entry is larger than the byte
            budget.
        """
        if entry.size > self._budget:
            return False
        var first = len(evicted)
        var hex = entry.hex.copy()
        if not self._order.insert(hex.copy(), Int(entry.size), evicted):
            return False
        for i in range(first, len(evicted)):
            _ = self._entries.pop(evicted[i], entry.copy())
            _ = self._ticks.pop(evicted[i], 0)
        self._entries[hex.copy()] = entry^
        self._ticks[hex^] = self._next_tick
        self._next_tick += 1
        return True

    def used(mut self, hex: String) -> Optional[UInt64]:
        """Make `hex` the most recently used; its size, or none when the
        index does not hold it."""
        var held = self._entries.get(hex)
        if not held:
            return None
        _ = self._order.touch(hex)
        self._ticks[hex.copy()] = self._next_tick
        self._next_tick += 1
        return Optional[UInt64](held.value().size)

    def remove(mut self, hex: String) -> Optional[ObjEntry]:
        """Drop `hex` and give back its bytes; the entry, or none when the
        index does not hold it."""
        var held = self._entries.get(hex)
        if not held:
            return None
        _ = self._order.remove(hex)
        _ = self._entries.pop(hex, held.value().copy())
        _ = self._ticks.pop(hex, 0)
        return held^

    def oldest_first(self) -> List[ObjEntry]:
        """Every entry, the least recently used first."""
        var ticks = List[Int]()
        var names = Dict[Int, String]()
        for item in self._ticks.items():
            ticks.append(item.value)
            names[item.value] = item.key
        sort(ticks)
        var out = List[ObjEntry]()
        for tick in ticks:
            var name = names.get(tick)
            if name:
                var held = self._entries.get(name.value())
                if held:
                    out.append(held.take())
        return out^

    def pass_need(self, high_water: UInt8, low_water: UInt8) -> PassNeed:
        """What a pass must remove: nothing while the bytes and the objects
        held are at or under the high water mark; past it, down to the low
        water mark."""
        var held = self.bytes()
        var bytes = UInt64(0)
        if held > _percent_of(self._budget, high_water):
            bytes = _minus(held, _percent_of(self._budget, low_water))
        var objects = 0
        if len(self) > _share_of(self._most, high_water):
            objects = len(self) - _share_of(self._most, low_water)
            if objects < 0:
                objects = 0
        return PassNeed(bytes, objects)

    def evict_pass(mut self, high_water: UInt8, low_water: UInt8) -> ObjPass:
        """Remove the oldest objects until the bytes and objects due are
        gone. An object removed while fewer bytes than due are freed is for the
        budget; the others are for the count."""
        var need = self.pass_need(high_water, low_water)
        var pass_ = ObjPass(List[String](), UInt64(0), 0, 0)
        var gone = 0
        while pass_.freed < need.bytes or gone < need.objects:
            var oldest = self._order.pop_oldest()
            if not oldest:
                break
            var name = oldest.take()
            var held = self._entries.get(name)
            if not held:
                continue
            _ = self._entries.pop(name, held.value().copy())
            _ = self._ticks.pop(name, 0)
            if pass_.freed < need.bytes:
                pass_.for_budget += 1
            else:
                pass_.for_count += 1
            pass_.freed += held.value().size
            gone += 1
            pass_.evicted.append(name^)
        return pass_^
