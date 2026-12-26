# =============================================================================
# hash_plan.mojo: how many hash threads a node runs.
#
# The port of the Rust release's crates/tierstore-hashpool/src/plan.rs: the
# bounds of the hash lane (`QUEUE_CELLS`, `RECHECK_CELLS`), `hash_threads` (the
# thread count for a cache write ceiling), and `measure_core_sha_rate` (the
# startup measurement of one core's SHA-256 rate).
#
# The count is `ceil(1.2 x target_rate / core_sha_rate)`, at least 1 and at most
# the CPUs and `QUEUE_CELLS`. Today's build nodes (no SHA-NI, about 0.29 GB/s per
# core) at the default 500 MB/s get 3 threads; a core with SHA-NI (about 1.5
# GB/s) gets 1.
#
# The measurement reads the time through komira's `Clock`, never the machine's
# clock directly: a test hands it a scripted one.
# =============================================================================

from clock import Clock
from crypto import sha256

# The cells the lane holds at once, queued or being hashed. A submission that
# finds every slot held is handed back: that answer is the receive pause.
comptime QUEUE_CELLS: Int = 32

# The most of `QUEUE_CELLS` that recheck cells may hold: half the bound, so a
# recheck sweep cannot fill the lane on its own and fills keep the other half.
comptime RECHECK_CELLS: Int = QUEUE_CELLS // 2

# The size of the buffer `measure_core_sha_rate` hashes: one cell.
comptime _PROBE_BYTES: UInt64 = 1 << 20
# `measure_core_sha_rate` hashes until this much of its clock has passed...
comptime _PROBE_MIN_MS: UInt64 = 100
# ...or until it has hashed this many cells (256 MiB), whichever comes first.
comptime _PROBE_MAX_CELLS: UInt64 = 256
comptime _NS_PER_MS: UInt64 = 1_000_000


struct BytesPerSec(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A rate in bytes per second."""

    var value: UInt64

    def __init__(out self, value: UInt64):
        self.value = value

    def __eq__(self, other: BytesPerSec) -> Bool:
        return self.value == other.value

    def __ne__(self, other: BytesPerSec) -> Bool:
        return self.value != other.value

    def write_to[W: Writer](self, mut writer: W):
        """The rate and its unit: `500000000 B/s`."""
        writer.write(self.value, " B/s")


# The cache write ceiling the lane keeps up with when a node's configuration
# names none: about 500 MB/s.
comptime DEFAULT_TARGET_RATE = BytesPerSec(UInt64(500_000_000))


def hash_threads(target: BytesPerSec, core: BytesPerSec, cpus: Int) -> Int:
    """The number of hash threads for a cache write ceiling of `target` on a
    core that hashes `core`: `ceil(1.2 x target / core)`, at least 1 and at
    most `cpus` and `QUEUE_CELLS` (a thread beyond either has nothing to run on
    or nothing to hash). A `core` of zero counts as one byte per second, and a
    `cpus` below 1 counts as 1 (the Rust release takes a `NonZeroUsize`; here
    the caller's zero is forgiven rather than refused).

    The quotient is found without a division: the least `n` in `1..=cap` with
    `n x 5 x core >= 6 x target`, in 128-bit arithmetic that cannot overflow
    (`6 x u64::MAX` needs 67 bits); if no `n` reaches it, the cap."""
    var core_rate = core.value
    if core_rate < 1:
        core_rate = 1
    var cap = cpus
    if cap < 1:
        cap = 1
    if cap > QUEUE_CELLS:
        cap = QUEUE_CELLS
    var need = UInt128(6) * UInt128(target.value)
    var per_thread = UInt128(5) * UInt128(core_rate)
    for n in range(1, cap):
        if UInt128(n) * per_thread >= need:
            return n
    return cap


def measure_core_sha_rate[C: Clock](clock: C) -> BytesPerSec:
    """The SHA-256 rate of the calling thread's core: one 1 MiB cell of zeros
    hashed again and again until `clock` has moved 100 ms or 256 cells are
    hashed, whichever comes first. The clock is read once before the first hash
    and once after each; a clock that has not moved at all counts as 1 ms.

    The rate is `cells x 2^20 x 1000 / elapsed_ms`: at most 256 cells, so the
    product fits 64 bits and the Rust release's saturation never applies."""
    var cell = List[UInt8](length=Int(_PROBE_BYTES), fill=UInt8(0))
    var start_ms = clock.now_ns() // _NS_PER_MS
    var cells: UInt64 = 0
    var elapsed: UInt64 = 0
    # The first byte of every digest is folded in, so no hash is a value
    # nothing reads.
    var seen = 0
    while cells < _PROBE_MAX_CELLS and elapsed < _PROBE_MIN_MS:
        var digest = sha256(Span(cell))
        seen += Int(digest[0])
        cells += 1
        var now_ms = clock.now_ns() // _NS_PER_MS
        if now_ms > start_ms:
            elapsed = now_ms - start_ms
        else:
            elapsed = 0
    if elapsed < 1:
        elapsed = 1
    if seen < 0:
        return BytesPerSec(0)
    return BytesPerSec(cells * _PROBE_BYTES * 1000 // elapsed)
