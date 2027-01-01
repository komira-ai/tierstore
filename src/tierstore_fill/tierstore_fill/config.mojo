# =============================================================================
# config.mojo: the settings of the cache's fill.
#
# Plain fields, set by the node that starts the fill from the node file; the
# defaults are the Rust release's (`local_cache.max_concurrent_fills` is 8,
# `fs.fetch_timeout` is 60 s, the node ceiling the fetch engine's is 6 parts of
# 64 MiB). The engine's own settings stay the design's starting values
# (tierstore_fetch's `EngineConfig`), with the buffer pool and the dirty-byte
# cap of the ceiling.
# =============================================================================

from tierstore_fetch import DEFAULT_CEILING_BYTES, EngineConfig

comptime DEFAULT_MAX_CONCURRENT_FILLS = 8
"""The Rust release's `local_cache.max_concurrent_fills`."""
comptime DEFAULT_FETCH_TIMEOUT_MS = UInt64(60_000)
"""The Rust release's `fs.fetch_timeout` (60 s)."""
comptime DEFAULT_TICK_MS = UInt64(5)
"""How often the engine thread polls the engine when nothing wakes it."""


struct FillConfig(Copyable, Movable):
    """The settings of a `FillService`; `FillConfig()` is the defaults."""

    var max_concurrent_fills: Int
    """The GETs the budget lets run at once (`local_cache.max_concurrent_fills`),
    at least 1; never more than the service has GET workers (one per upstream
    but one), as each GET holds a worker for its length."""
    var ceiling_bytes: UInt64
    """The node ceiling the engine's cell buffer pool and dirty-byte cap are
    sized from (`EngineConfig.with_ceiling`)."""
    var fetch_timeout_ms: UInt64
    """How long a call of the client waits for its range before it raises; at
    least 1."""
    var tick_ms: UInt64
    """How long the engine thread waits between two polls of the engine
    when no call and no GET wakes it (the engine has no accessor for its next
    deadline); at least 1."""

    def __init__(out self):
        """The Rust release's defaults."""
        self.max_concurrent_fills = DEFAULT_MAX_CONCURRENT_FILLS
        self.ceiling_bytes = DEFAULT_CEILING_BYTES
        self.fetch_timeout_ms = DEFAULT_FETCH_TIMEOUT_MS
        self.tick_ms = DEFAULT_TICK_MS

    def engine_config(self) -> EngineConfig:
        """The engine's settings: the starting values, with the buffers and
        the dirty-byte cap of `ceiling_bytes`."""
        return EngineConfig().with_ceiling(self.ceiling_bytes)
