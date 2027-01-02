# =============================================================================
# evictor.mojo: `Evictor`, which brings the cache's use of `packs-v2/` down
# to a target (the Rust release's evictor, crates/tierstore-evict/src/
# evictor.rs, eviction order 1).
#
#   - Use is the cells `present`, `claimed` or `recheck` of every open entry,
#     times 1 MiB; a short last cell counts whole.
#   - Order 1: whole unheld entries, least recently used first, until the use
#     is at most the target. Entries of one last use go in the order of their
#     `PackId`, as the Rust release's `Ord` of `PackId` does: the key's bytes,
#     then the root (a digest before an ETag), then the root's bytes. An entry
#     a holder holds is never removed, even when it is the least recently used
#     and the target is 0; when only held entries are left above the target,
#     the use left stays above it. Nothing is evicted at or under the target.
#   - A remove that finds the entry held since the listing skips it; a remove
#     that raises is a failure, written `removing <key>: <error>`, and the
#     entry stays in the set.
#   - Room (`make_room`): the same order 1, until the entries removed had at
#     least the bytes asked (the put stage's room on the cache's volume,
#     cache_room.mojo), or no unheld entry is left. It is `evict` with the
#     target the use less those bytes: nothing else is removed for room.
#   - The grace window: an evictor made at `now_ms` evicts nothing before
#     `now_ms + grace_ms`, so the mounts may rebind their holds first.
#   - The evictor holds the `EvictorLock` of the cache directory.
#
# Not ported: order 2 (the cells of held entries; this entry has holds on the
# whole entry, so a held entry has no group to punch), the metrics and the
# pause.
#
# Every error raised here starts with `EvictError:`.
# =============================================================================

from .cells import CELL_BYTES
from .evictor_lock import EvictorLock
from .open_entries import EntryInfo, OpenEntries
from .pack_id import PackId

comptime GRACE_MS: UInt64 = 60_000


@fieldwise_init
struct EvictConfig(Copyable, ImplicitlyCopyable, Movable):
    """The evictor's settings."""

    var budget_bytes: UInt64
    var grace_ms: UInt64

    @staticmethod
    def of(budget_bytes: UInt64) -> EvictConfig:
        """The settings of a cache of `budget_bytes`, with the grace window
        of `GRACE_MS`."""
        return EvictConfig(budget_bytes, GRACE_MS)


@fieldwise_init
struct EvictFailure(Copyable, Movable, Writable):
    """An entry the evictor could not remove; it stays in the set."""

    var pack: PackId
    var error: String

    def write_to[W: Writer](self, mut writer: W):
        """`removing <key>: <error>`."""
        writer.write("removing ", self.pack.key, ": ", self.error)


@fieldwise_init
struct EvictReport(Copyable, Movable):
    """What one `evict` did."""

    # The use when the call began, in bytes (cells x 1 MiB).
    var used_before: UInt64
    # The use the call left, as the evictor counts it: what it began with less
    # what it removed.
    var used_after: UInt64
    # Whole unheld entries removed.
    var entries_removed: UInt32
    # The use those entries had, in bytes.
    var removed_bytes: UInt64
    var failures: List[EvictFailure]


def _bytes_less(a: List[UInt8], b: List[UInt8]) -> Bool:
    var n = min(len(a), len(b))
    for i in range(n):
        if a[i] != b[i]:
            return a[i] < b[i]
    return len(a) < len(b)


def _key_bytes(key: String) -> List[UInt8]:
    var out = List[UInt8]()
    var bytes = key.as_bytes()
    for i in range(len(bytes)):
        out.append(bytes[i])
    return out^


def pack_less(a: PackId, b: PackId) -> Bool:
    """Whether `a` is before `b` in the order of the Rust release's `PackId`:
    the key's bytes, then the root's kind (a digest before an ETag), then the
    root's bytes."""
    var ak = _key_bytes(a.key)
    var bk = _key_bytes(b.key)
    if _bytes_less(ak, bk):
        return True
    if _bytes_less(bk, ak):
        return False
    if a.root.is_etag() != b.root.is_etag():
        return not a.root.is_etag()
    return _bytes_less(a.root.bytes(), b.root.bytes())


def _before(a: EntryInfo, b: EntryInfo) -> Bool:
    if a.last_use != b.last_use:
        return a.last_use < b.last_use
    return pack_less(a.pack, b.pack)


def _sorted(infos: List[EntryInfo]) -> List[Int]:
    """The places of `infos` in eviction order (`_before`): a stable merge
    sort of the places, O(n log n), so the entries themselves are not moved."""
    var order = List[Int](capacity=len(infos))
    for i in range(len(infos)):
        order.append(i)
    var spare = order.copy()
    var width = 1
    while width < len(order):
        var start = 0
        while start < len(order):
            var mid = min(start + width, len(order))
            var end = min(start + 2 * width, len(order))
            var a = start
            var b = mid
            var out = start
            while a < mid and b < end:
                # The left run first on a tie: the sort is stable.
                if _before(infos[order[b]], infos[order[a]]):
                    spare[out] = order[b]
                    b += 1
                else:
                    spare[out] = order[a]
                    a += 1
                out += 1
            while a < mid:
                spare[out] = order[a]
                a += 1
                out += 1
            while b < end:
                spare[out] = order[b]
                b += 1
                out += 1
            start = end
        var done = spare.copy()
        spare = order^
        order = done^
        width *= 2
    return order^


def _used_bytes(info: EntryInfo) -> UInt64:
    return info.used_cells * CELL_BYTES


struct Evictor(Movable):
    """The evictor of one cache directory: making one takes its lock."""

    var _lock: EvictorLock
    var _config: EvictConfig
    var _grace_until_ms: UInt64

    def __init__(out self, var lock: EvictorLock, config: EvictConfig, now_ms: UInt64):
        """The evictor made at `now_ms`: the grace window runs from it, and
        its end does not pass UInt64.MAX."""
        self._lock = lock^
        self._config = config
        var until = now_ms + config.grace_ms
        if until < now_ms:
            until = UInt64.MAX
        self._grace_until_ms = until

    def config(self) -> EvictConfig:
        """The settings."""
        return self._config

    def grace_until_ms(self) -> UInt64:
        """The time at which eviction may start."""
        return self._grace_until_ms

    def evict(mut self, mut entries: OpenEntries, target: UInt64, now_ms: UInt64) raises -> EvictReport:
        """Brings the use of `entries` down to `target` bytes, or as far as it
        can: whole unheld entries, least recently used first. Before the grace
        window has passed it does nothing and raises."""
        if now_ms < self._grace_until_ms:
            raise Error(
                String(
                    "EvictError: eviction waits for the grace window: ", now_ms, " ms of ", self._grace_until_ms, " ms"
                )
            )
        var infos = entries.infos()
        var used = UInt64(0)
        for i in range(len(infos)):
            used += _used_bytes(infos[i])
        var report = EvictReport(
            used_before=used, used_after=used, entries_removed=0, removed_bytes=0, failures=List[EvictFailure]()
        )
        if used > target:
            var candidates = List[EntryInfo]()
            for i in range(len(infos)):
                if infos[i].holders == 0:
                    candidates.append(infos[i].copy())
            var order = _sorted(candidates)
            for k in range(len(order)):
                if used <= target:
                    break
                var info = candidates[order[k]].copy()
                try:
                    # False: a hold taken since the listing keeps the entry.
                    if entries.remove(info.pack):
                        var bytes = _used_bytes(info)
                        used = used - bytes if used > bytes else 0
                        report.entries_removed += 1
                        report.removed_bytes += bytes
                except e:
                    report.failures.append(EvictFailure(info.pack.copy(), String(e)))
        report.used_after = used
        return report^

    def make_room(mut self, mut entries: OpenEntries, bytes: UInt64, now_ms: UInt64) raises -> EvictReport:
        """Removes whole unheld entries of `entries`, least recently used
        first, until those removed had at least `bytes`, or as many as it
        can: `evict` down to the use less `bytes` (0 when `bytes` is more than
        the use). Before the grace window has passed it does nothing and
        raises, as `evict` does."""
        var infos = entries.infos()
        var used = UInt64(0)
        for i in range(len(infos)):
            used += _used_bytes(infos[i])
        return self.evict(entries, used - bytes if used > bytes else 0, now_ms)
