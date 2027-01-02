# =============================================================================
# cache_room.mojo: `CacheRoom`, the room the cache's eviction makes on its
# volume for a writer beside it (the Rust release's `LocalCache::room` and
# `make_room`, crates/tierstore/src/server/local_cache/evict.rs, as the put
# directory's stage asks it when a write finds the volume full).
#
#   - A room is the cache directory's open `packs-v2/` entries (`OpenEntries`)
#     and their `Evictor`, each shared (`ArcPointer`) with the rest of the
#     cache: the holds its readers and fills take are the holds the room sees.
#   - `free(bytes)` is one `Evictor.make_room`: whole unheld entries, least
#     recently used first, until those removed had at least `bytes`, or no
#     unheld entry is left. A held entry is never removed. It gives the bytes
#     the removed entries had (whole cells, as the evictor counts them).
#   - One ask is one pass: the caller says how many bytes it lacks, and
#     writes again once; nothing here asks twice or waits.
#   - The time of the evictor's grace window is komira's `MonotonicClock`, in
#     milliseconds: the evictor of a room is made on that clock. In the grace
#     window a room frees nothing, and says so.
#   - A removal that fails, and a room that frees nothing in the grace window,
#     are said (`log.warn`) and count nothing freed.
# =============================================================================

from std.memory import ArcPointer

from clock import Clock, MonotonicClock
import log as log
from log import ArgStr

from .evictor import Evictor
from .open_entries import OpenEntries

comptime _NS_PER_MS: UInt64 = 1_000_000


struct CacheRoom(Copyable, Movable):
    """The room the eviction of one cache directory makes on its volume: its
    open entries and their evictor, shared with the cache."""

    var _directory: String
    var _entries: ArcPointer[OpenEntries]
    var _evictor: ArcPointer[Evictor]

    def __init__(out self, directory: String, entries: ArcPointer[OpenEntries], evictor: ArcPointer[Evictor]):
        """The room of the cache directory `directory`, whose open entries are
        `entries` and whose evictor (made on the `MonotonicClock`, in ms) is
        `evictor`; both stay shared with the cache."""
        self._directory = directory
        self._entries = entries.copy()
        self._evictor = evictor.copy()

    def directory(self) -> String:
        """The cache directory, whose volume the room is made on."""
        return self._directory

    def free(mut self, bytes: UInt64) -> UInt64:
        """Removes whole unheld entries, least recently used first, until those
        removed had at least `bytes`, or as many as it can, once; gives the
        bytes they had. In the grace window it removes none and gives 0."""
        var now_ms = MonotonicClock().now_ns() // _NS_PER_MS
        try:
            var report = self._evictor[].make_room(self._entries[], bytes, now_ms)
            for i in range(len(report.failures)):
                log.warn["tierstore cache: room for a writer beside the cache: {}", "tierstore_cache"](
                    ArgStr(String(report.failures[i]))
                )
            return report.removed_bytes
        except e:
            log.warn["tierstore cache: no room made for a writer beside the cache: {}", "tierstore_cache"](
                ArgStr(String(e))
            )
            return 0
