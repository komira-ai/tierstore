# =============================================================================
# baseline.mojo: the latency baselines the engine's timeouts and hedge
# triggers are made from (4.6).
#
# A port of crates/tierstore-fetch/src/baseline.rs: per size class, the last
# `SAMPLES` first-byte times and the last `SAMPLES` network times per MiB;
# the quantiles are nearest rank over the window. With no sample a baseline
# is none and the floors hold alone.
# =============================================================================

comptime SAMPLES = 128
"""The samples kept per size class and kind."""
comptime _CLASSES = 3


def _clamp(size_class: UInt8) -> Int:
    return Int(size_class) if size_class < 2 else 2


struct _Ring(Copyable, Movable):
    var values: List[UInt32]
    var next: Int

    def __init__(out self):
        self.values = List[UInt32]()
        self.next = 0

    def push(mut self, v: UInt32):
        if len(self.values) < SAMPLES:
            self.values.append(v)
        else:
            self.values[self.next] = v
        self.next = (self.next + 1) % SAMPLES

    def quantile(self, per_mille: UInt64) -> Optional[UInt64]:
        """Nearest rank: the `ceil(n * q)`-th smallest sample."""
        if len(self.values) == 0:
            return None
        var sorted = self.values.copy()
        sort(sorted)
        var n = UInt64(len(sorted))
        var rank = (n * per_mille + 999) // 1000
        var i = Int(rank - 1) if rank > 0 else 0
        # Past the last sample (a quantile above 1000 per mille): none, as
        # the Rust `get`.
        return Optional[UInt64](UInt64(sorted[i])) if i < len(sorted) else None


struct Baselines(Copyable, Movable):
    """First-byte and network baselines per size class (0, 1, 2; a larger
    class counts as 2)."""

    var _first_byte: List[_Ring]
    var _ms_per_mib: List[_Ring]

    def __init__(out self):
        """Baselines with no sample."""
        self._first_byte = List[_Ring]()
        self._ms_per_mib = List[_Ring]()
        for _ in range(_CLASSES):
            self._first_byte.append(_Ring())
            self._ms_per_mib.append(_Ring())

    def first_byte(mut self, size_class: UInt8, ms: UInt32):
        """Records a first-byte time."""
        self._first_byte[_clamp(size_class)].push(ms)

    def ms_per_mib(mut self, size_class: UInt8, ms: UInt32):
        """Records a network time per MiB."""
        self._ms_per_mib[_clamp(size_class)].push(ms)

    def first_byte_p50(self, size_class: UInt8) -> Optional[UInt64]:
        """The first-byte p50, if any sample."""
        return self._first_byte[_clamp(size_class)].quantile(500)

    def first_byte_p99(self, size_class: UInt8) -> Optional[UInt64]:
        """The first-byte p99, if any sample."""
        return self._first_byte[_clamp(size_class)].quantile(990)

    def ms_per_mib_p50(self, size_class: UInt8) -> Optional[UInt64]:
        """The network time of 1 MiB (p50), if any sample."""
        return self._ms_per_mib[_clamp(size_class)].quantile(500)


def timeout(floor: UInt64, factor: UInt64, baseline: Optional[UInt64]) -> UInt64:
    """`max(floor, baseline x factor)`, saturating; the floor alone with no
    baseline."""
    var b = baseline.value() if baseline else UInt64(0)
    var scaled: UInt64
    if b != 0 and factor > UInt64.MAX // b:
        scaled = UInt64.MAX
    else:
        scaled = b * factor
    return scaled if scaled > floor else floor
