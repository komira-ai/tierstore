# =============================================================================
# admission.mojo: `reserve` at job assignment.
#
# The port of `reserve` of the Rust release's admission (crates/tierstore-evict/
# src/admission.rs). The bytes admitted jobs hold are one account, shared by the
# `Admission` and every live `Reservation` (an `ArcPointer`: a reservation
# releases its bytes when it is destroyed, wherever that is). The account is never
# summed with the bytes the cache keeps: those count only as room the device can
# give, so a cache above its high mark still admits a job.
#
# `reserve(estimate, store_bytes, device)` refuses, in this order:
#
#   1. `oversize`: the estimate exceeds the whole budget.
#   2. The free space of the device is read (`CacheDevice.free_bytes`); a read
#      that fails is an error of its own, never a refusal.
#   3. `budget`: the bytes held plus the estimate exceed 900 permille of the
#      budget (rounded down), the limit of the account.
#   4. `enospc`: the device's free bytes plus `store_bytes` (the bytes of the
#      cache's open and closed entries, which the evictor can give back) are less
#      than the bytes held plus the estimate.
#
# Before an `enospc` refusal the device is asked for room
# (`CacheDevice.make_room`) with the free bytes it is to have: what it has and all
# it lacks. The free space is then read again and the account looked at again;
# while the look is still short and the last ask made the device give more, the
# room is asked again for what it lacks now. There is no count: each further ask
# follows one that made the device give more, and an ask that gives nothing more
# is the last. A refusal charges nothing.
#
# Every error raised here starts with `AdmissionError: `.
# =============================================================================

from std.memory import ArcPointer

from libc.path_calls import statvfs

# Jobs may hold this many thousandths of the budget.
comptime ADMIT_PERMILLE: UInt64 = 900


def _saturating_add(a: UInt64, b: UInt64) -> UInt64:
    if a > UInt64.MAX - b:
        return UInt64.MAX
    return a + b


trait CacheDevice:
    """The device the cache lives on."""

    def free_bytes(mut self) raises -> UInt64:
        """The bytes free on the device; raises when they cannot be read."""
        ...

    def make_room(mut self, free: UInt64):
        """What else on the device lets go of what nothing uses, until the
        device has `free` bytes free or it has nothing left to let go of. The
        free bytes are read again after it."""
        ...


struct Statvfs(CacheDevice):
    """The device holding a directory: its free bytes are what `statvfs(3)`
    says an unprivileged writer may use. Nothing else lives on it that could
    make room."""

    var _path: String

    def __init__(out self, path: String):
        self._path = path

    def free_bytes(mut self) raises -> UInt64:
        return UInt64(statvfs(self._path).available_bytes)

    def make_room(mut self, free: UInt64):
        pass


struct _Account(Movable):
    """The bytes every live reservation holds."""

    var held: UInt64

    def __init__(out self, held: UInt64):
        self.held = held


struct Reservation(Movable):
    """The bytes one admitted job holds, released from the account when the
    value is destroyed (when the job ends)."""

    var _account: ArcPointer[_Account]
    var _bytes: UInt64

    def __init__(out self, *, var _account: ArcPointer[_Account], _bytes: UInt64):
        """Private (`Admission.reserve` is the way in): it holds bytes it did
        not reserve."""
        self._account = _account^
        self._bytes = _bytes

    def bytes(self) -> UInt64:
        """The bytes reserved."""
        return self._bytes

    def __del__(deinit self):
        self._account[].held -= self._bytes


struct Admission(Movable):
    """What admitted jobs hold of a cache of `budget_bytes`, and `reserve`."""

    var _budget: UInt64
    var _account: ArcPointer[_Account]

    def __init__(out self, budget_bytes: UInt64):
        self._budget = budget_bytes
        self._account = ArcPointer[_Account](_Account(0))

    def budget_bytes(self) -> UInt64:
        """The cache's budget."""
        return self._budget

    def held_bytes(self) -> UInt64:
        """The bytes every live reservation holds."""
        return self._account[].held

    def limit(self) -> UInt64:
        """The most jobs may hold: 900 permille of the budget, rounded down.
        Computed from the thousands and the rest, so it cannot overflow."""
        return (self._budget // 1000) * ADMIT_PERMILLE + (self._budget % 1000) * ADMIT_PERMILLE // 1000

    def reserve[D: CacheDevice](
        mut self, estimate: UInt64, store_bytes: UInt64, mut device: D
    ) raises -> Reservation:
        """Admits a job that will hold `estimate` bytes, on `device`, with
        `store_bytes` the bytes the cache's entries hold (what the device can
        give back beside its free bytes). Refused as the file header says."""
        if estimate > self._budget:
            raise Error(
                String(
                    "AdmissionError: oversize: ",
                    estimate,
                    " bytes needed exceed the cache budget of ",
                    self._budget,
                    " bytes",
                )
            )
        var limit = self.limit()
        var last_available = UInt64(0)
        var asked = False
        while True:
            var free = UInt64(0)
            try:
                free = device.free_bytes()
            except e:
                raise Error(
                    String(
                        "AdmissionError: reading the free space of the cache device: ",
                        String(e),
                    )
                )
            var available = _saturating_add(free, store_bytes)
            var held = self._account[].held
            if held > limit or estimate > limit - held:
                raise Error(
                    String(
                        "AdmissionError: budget: cache_reserved: budget ",
                        limit,
                        ", held ",
                        held,
                        " (",
                        held,
                        " in use), needed ",
                        estimate,
                        ": every item that holds it is in use",
                    )
                )
            var wanted = held + estimate
            if wanted <= available:
                self._account[].held = wanted
                return Reservation(_account=self._account.copy(), _bytes=estimate)
            # Asked again only after an ask that made the device give more.
            if asked and available <= last_available:
                raise Self._enospc(held, estimate, available)
            asked = True
            last_available = available
            device.make_room(_saturating_add(free, wanted - available))

    @staticmethod
    def _enospc(held: UInt64, estimate: UInt64, available: UInt64) -> Error:
        return Error(
            String(
                "AdmissionError: enospc: ",
                held,
                " bytes held and ",
                estimate,
                " bytes needed exceed the ",
                available,
                " bytes the cache device can give",
            )
        )
