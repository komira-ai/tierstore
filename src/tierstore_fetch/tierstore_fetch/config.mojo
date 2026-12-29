# =============================================================================
# config.mojo: the engine's settings (4.4 to 4.6, 4.8 of
# docs/design/fetch-cache-serve.md).
#
# A port of crates/tierstore-fetch/src/config.rs: every value is the design's
# starting value, the same as the Rust release's, and the bounds of the cell
# buffer pool and the dirty-byte cap follow the node ceiling.
# =============================================================================

from .wants import MOST_WANTS

comptime _MIB = UInt64(1) << 20

comptime DEFAULT_CEILING_BYTES = UInt64(6 * 64) * _MIB
"""The node ceiling the defaults are made for: 6 parts of 64 MiB (384 MiB),
so a dirty cap of 256 MiB and a pool of 416 MiB."""
comptime BUFFER_HEADROOM_BYTES = UInt64(32) * _MIB
"""The headroom of the cell buffer pool above the node ceiling (32 MiB)."""
comptime DIRTY_CAP_MAX_BYTES = UInt64(256) * _MIB
"""The largest dirty-byte cap, whatever the ceiling (256 MiB)."""


def buffer_bytes_for(ceiling: UInt64) -> UInt64:
    """The cell buffer pool of a node ceiling of `ceiling` bytes:
    `ceiling + 32 MiB`, at most `UInt64.MAX`."""
    if ceiling > UInt64.MAX - BUFFER_HEADROOM_BYTES:
        return UInt64.MAX
    return ceiling + BUFFER_HEADROOM_BYTES


def dirty_cap_for(ceiling: UInt64) -> UInt64:
    """The dirty-byte cap of a node ceiling of `ceiling` bytes:
    `min(256 MiB, 2 x ceiling)`."""
    if ceiling >= DIRTY_CAP_MAX_BYTES:
        return DIRTY_CAP_MAX_BYTES
    var twice = ceiling * 2
    if twice < DIRTY_CAP_MAX_BYTES:
        return twice
    return DIRTY_CAP_MAX_BYTES


struct EngineConfig(Copyable, Equatable, Movable):
    """The engine's settings; `EngineConfig()` is the design's starting
    values."""

    var small_pack_max: UInt64
    """Packs up to this size take no ramp: the first-touch cells, then one
    GET for the rest."""
    var first_piece_min_cells: UInt32
    """The first piece of a small pack covers at least this many cells."""
    var first_piece_max_cells: UInt32
    """... and at most this many."""
    var ramp_first_cells: UInt32
    """The first piece of the ramp, in cells (then doubling)."""
    var sub_range_max_cells: UInt32
    """A demand of at most this many cells of a part not started is a
    sub-range of exactly those cells."""
    var window_packs: Int
    """At most this many packs partly filled per class (`demand` aside)."""
    var max_attempts: UInt32
    """Attempts of one part before the engine asks LOCATE again."""
    var stall_floor_ms: UInt64
    """The floor of the stall timeout after the first byte."""
    var stall_factor: UInt64
    """The stall timeout is this many times the network time of 1 MiB."""
    var first_byte_floor_ms: UInt64
    """The floor of the pre-first-byte timeout."""
    var first_byte_factor: UInt64
    """The pre-first-byte timeout is this many times the first-byte p99."""
    var hedge_floor_ms: UInt64
    """The floor of the hedge trigger."""
    var hedge_factor: UInt64
    """The hedge trigger is this many times the first-byte p50."""
    var degraded_hedge_max: UInt64
    """The largest cold range a degraded read hedges."""
    var hedge_permits: Int
    """Hedges in flight at once on this node."""
    var stall_retry_window_ms: UInt64
    """At most one stall retry per drive per this window."""
    var busy_window_ms: UInt64
    """A device that answered `503` is in a decrease state this long."""
    var backoff_base_ms: UInt64
    """The base of the jittered backoff between retries."""
    var backoff_max_ms: UInt64
    """The cap of the backoff between retries and between LOCATEs."""
    var locate_backoff_ms: UInt64
    """The first wait between LOCATEs of a fill whose miss is not
    definitive."""
    var unavailable_wait_ms: UInt64
    """How long a fill whose miss is not definitive waits before it is
    lost."""
    var bad_cell_ms: UInt64
    """How long a cell that failed verification twice stays `bad`."""
    var lost_ttl_ms: UInt64
    """How long a lost fill answers `lost` before the engine forgets it."""
    var evicting_poll_ms: UInt64
    """How often a waiter looks again at a cell the evictor owns."""
    var acquire_slots: Int
    """Parts of one class waiting for a budget permit at once."""
    var jitter_seed: UInt64
    """The seed of the backoff jitter."""
    var buffer_bytes: UInt64
    """The pool of 1 MiB cell buffers, in bytes (at least one buffer)."""
    var dirty_cap_bytes: UInt64
    """The dirty-byte cap: cells handed to publish and not returned hold at
    most this many bytes (a cell is let in when nothing is published)."""
    var most_wants: UInt64
    """The most cells the fills want at once, `demand` wants aside."""

    def __init__(out self):
        """The design's starting values."""
        self.small_pack_max = 32 * _MIB
        self.first_piece_min_cells = 2
        self.first_piece_max_cells = 4
        self.ramp_first_cells = 4
        self.sub_range_max_cells = 4
        self.window_packs = 3
        self.max_attempts = 3
        self.stall_floor_ms = 500
        self.stall_factor = 8
        self.first_byte_floor_ms = 2_000
        self.first_byte_factor = 8
        self.hedge_floor_ms = 30
        self.hedge_factor = 2
        self.degraded_hedge_max = 4 * _MIB
        self.hedge_permits = 1
        self.stall_retry_window_ms = 2_000
        self.busy_window_ms = 2_000
        self.backoff_base_ms = 100
        self.backoff_max_ms = 30_000
        self.locate_backoff_ms = 1_000
        self.unavailable_wait_ms = 600_000
        self.bad_cell_ms = 60_000
        self.lost_ttl_ms = 60_000
        self.evicting_poll_ms = 50
        self.acquire_slots = 8
        self.jitter_seed = 0x9E3779B97F4A7C15
        self.buffer_bytes = buffer_bytes_for(DEFAULT_CEILING_BYTES)
        self.dirty_cap_bytes = dirty_cap_for(DEFAULT_CEILING_BYTES)
        self.most_wants = MOST_WANTS

    def with_ceiling(self, ceiling: UInt64) -> EngineConfig:
        """This configuration with the cell buffer pool and the dirty-byte
        cap of a node ceiling of `ceiling` bytes."""
        var out = self.copy()
        out.buffer_bytes = buffer_bytes_for(ceiling)
        out.dirty_cap_bytes = dirty_cap_for(ceiling)
        return out^

    def __eq__(self, other: EngineConfig) -> Bool:
        return (
            self.small_pack_max == other.small_pack_max
            and self.first_piece_min_cells == other.first_piece_min_cells
            and self.first_piece_max_cells == other.first_piece_max_cells
            and self.ramp_first_cells == other.ramp_first_cells
            and self.sub_range_max_cells == other.sub_range_max_cells
            and self.window_packs == other.window_packs
            and self.max_attempts == other.max_attempts
            and self.stall_floor_ms == other.stall_floor_ms
            and self.stall_factor == other.stall_factor
            and self.first_byte_floor_ms == other.first_byte_floor_ms
            and self.first_byte_factor == other.first_byte_factor
            and self.hedge_floor_ms == other.hedge_floor_ms
            and self.hedge_factor == other.hedge_factor
            and self.degraded_hedge_max == other.degraded_hedge_max
            and self.hedge_permits == other.hedge_permits
            and self.stall_retry_window_ms == other.stall_retry_window_ms
            and self.busy_window_ms == other.busy_window_ms
            and self.backoff_base_ms == other.backoff_base_ms
            and self.backoff_max_ms == other.backoff_max_ms
            and self.locate_backoff_ms == other.locate_backoff_ms
            and self.unavailable_wait_ms == other.unavailable_wait_ms
            and self.bad_cell_ms == other.bad_cell_ms
            and self.lost_ttl_ms == other.lost_ttl_ms
            and self.evicting_poll_ms == other.evicting_poll_ms
            and self.acquire_slots == other.acquire_slots
            and self.jitter_seed == other.jitter_seed
            and self.buffer_bytes == other.buffer_bytes
            and self.dirty_cap_bytes == other.dirty_cap_bytes
            and self.most_wants == other.most_wants
        )

    def __ne__(self, other: EngineConfig) -> Bool:
        return not self == other
