# =============================================================================
# stats.mojo: what the engine counts (the counters section 12 names for the
# fetch path), which tests read instead of time.
#
# A port of crates/tierstore-fetch/src/stats.rs. The kinds of a GET and of a
# timer are `UInt8` constants.
# =============================================================================

from .gate import Level

comptime GET_GRID_PART = UInt8(0)
"""A part of the plan: a ramp piece, a grid part, or a run of one."""
comptime GET_DEMAND_SUB = UInt8(1)
"""A demand sub-range of 1 to `sub_range_max_cells` cells."""
comptime GET_RETRY = UInt8(2)
"""A retry after a failure, or the refetch of a cell that failed
verification."""
comptime GET_HEDGE = UInt8(3)
"""A hedge of a demand part."""
comptime GET_KINDS = 4

comptime TIMER_FIRST_BYTE = UInt8(0)
"""The pre-first-byte timeout of a GET."""
comptime TIMER_STALL = UInt8(1)
"""The stall timeout after the first byte."""
comptime TIMER_HEDGE = UInt8(2)
"""The hedge trigger of a demand part."""
comptime TIMER_BACKOFF = UInt8(3)
"""The backoff before a retry."""
comptime TIMER_LOCATE = UInt8(4)
"""The wait between LOCATEs of a fill whose miss is not definitive."""
comptime TIMER_BAD_CELL = UInt8(5)
"""The expiry of a `bad` cell."""
comptime TIMER_LOST_TTL = UInt8(6)
"""How long a lost fill is remembered."""
comptime TIMER_EVICT_POLL = UInt8(7)
"""A waiter looking again at a cell the evictor owns."""
comptime TIMER_KINDS = 8


struct Stats(Copyable, Movable):
    """The engine's counters."""

    var gets_by_kind: List[UInt64]
    """GETs issued, by kind (`GET_*`)."""
    var locates: UInt64
    """LOCATEs asked."""
    var fills: UInt64
    """Fills started (one per pack while it is being filled)."""
    var bytes_fetched: UInt64
    """Bytes of part bodies received."""
    var bytes_published: UInt64
    """Bytes of cells published."""
    var bytes_wasted: UInt64
    """Bytes received and not published: a hedge's or a retry's loser, a
    cell that failed verification, a part cut short."""
    var cells_published: UInt64
    """Cells published."""
    var cells_mismatched: UInt64
    """Cells whose bytes failed verification."""
    var cells_bad: UInt64
    """Cells marked `bad` (a second failure)."""
    var copy_generation_mismatch: UInt64
    """Copies excluded from a fill because they hold another generation."""
    var packs_lost: UInt64
    """Fills lost."""
    var fills_failed: UInt64
    """Fills that failed with EIO for their waiters and stay resumable."""
    var stall_retries: UInt64
    """Retries after a stall."""
    var timers: List[UInt32]
    """Timers armed now, by kind (`TIMER_*`)."""
    var dirty_bytes: UInt64
    """Bytes of cells handed to publish whose publish has not returned."""
    var dirty_bytes_peak: UInt64
    """The most of `dirty_bytes` at once."""
    var dirty_bytes_admitted: UInt64
    """Bytes of cells let past the dirty-byte cap to their publish, in
    all."""
    var dirty_waiting: UInt64
    """Cells waiting now before their publish for the dirty-byte cap."""
    var dirty_stalls: UInt64
    """Cells that waited before their publish for the dirty-byte cap, in
    all."""
    var buffers: UInt64
    """Cell buffers of the pool in use now."""
    var buffers_peak: UInt64
    """The most cell buffers in use at once."""
    var buffers_waiting: UInt64
    """Attempts waiting now for a cell buffer."""
    var wants_held: UInt64
    """Cells the fills want now."""
    var wants_limit: UInt64
    """The most cells the fills want at once, `demand` wants aside."""
    var wants_declined: UInt64
    """Wants declined at the bound, in all."""
    var fills_held: UInt64
    """Fills the engine holds now."""

    def __init__(out self):
        """Every counter zero."""
        self.gets_by_kind = List[UInt64](length=GET_KINDS, fill=0)
        self.locates = 0
        self.fills = 0
        self.bytes_fetched = 0
        self.bytes_published = 0
        self.bytes_wasted = 0
        self.cells_published = 0
        self.cells_mismatched = 0
        self.cells_bad = 0
        self.copy_generation_mismatch = 0
        self.packs_lost = 0
        self.fills_failed = 0
        self.stall_retries = 0
        self.timers = List[UInt32](length=TIMER_KINDS, fill=0)
        self.dirty_bytes = 0
        self.dirty_bytes_peak = 0
        self.dirty_bytes_admitted = 0
        self.dirty_waiting = 0
        self.dirty_stalls = 0
        self.buffers = 0
        self.buffers_peak = 0
        self.buffers_waiting = 0
        self.wants_held = 0
        self.wants_limit = 0
        self.wants_declined = 0
        self.fills_held = 0

    def gets(self, kind: UInt8) -> UInt64:
        """GETs of `kind` (`GET_*`)."""
        return self.gets_by_kind[Int(kind)]

    def total_gets(self) -> UInt64:
        """Every GET."""
        var n = UInt64(0)
        for i in range(GET_KINDS):
            n += self.gets_by_kind[i]
        return n

    def armed(self, kind: UInt8) -> UInt32:
        """Timers of `kind` (`TIMER_*`) armed now."""
        return self.timers[Int(kind)]

    def memory(mut self, pool: Level, dirty: Level):
        """Takes in the levels of the cell buffer pool and the dirty-byte
        cap."""
        self.dirty_bytes = dirty.used
        self.dirty_bytes_peak = dirty.peak
        self.dirty_bytes_admitted = dirty.admitted
        self.dirty_waiting = dirty.waiting
        self.dirty_stalls = dirty.waits
        self.buffers = pool.used
        self.buffers_peak = pool.peak
        self.buffers_waiting = pool.waiting

    def wants(mut self, held: UInt64, limit: UInt64, declined: UInt64, fills: UInt64):
        """Takes in the count of wants and of fills."""
        self.wants_held = held
        self.wants_limit = limit
        self.wants_declined = declined
        self.fills_held = fills

    def count_get(mut self, kind: UInt8):
        """Counts a GET of `kind`."""
        self.gets_by_kind[Int(kind)] += 1

    def arm(mut self, kind: UInt8):
        """Counts a timer of `kind` armed."""
        self.timers[Int(kind)] += 1

    def disarm(mut self, kind: UInt8):
        """Counts a timer of `kind` ended (fired or cancelled)."""
        if self.timers[Int(kind)] > 0:
            self.timers[Int(kind)] -= 1
