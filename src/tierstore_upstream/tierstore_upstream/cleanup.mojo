# =============================================================================
# cleanup.mojo: the work that follows a write that failed, and its bounds.
#
# A port of the Rust release's crates/objstore-s3/src/s3/cleanup.rs: the
# look at the key of a single PUT that got no answer (cut_put.mojo) and the
# abort of a multipart upload that failed.
#
# The work never holds up the write: the write raises its own error at once
# and leaves the work queued in the upstream, which `Upstream.run_pending`
# does. What bounds it:
#
# - at most `CLEANUPS_AT_ONCE` tasks are queued or running at once, each in a
#   place it takes when it is queued; past that a look is not made, and is
#   counted (`Cleanups.looks_skipped`), and an abort goes straight to the list
#   below;
# - the requests of one task stop at `CLEANUP_DEADLINE_NS` after it began, a
#   pass over the failed aborts (below) as a whole too;
# - an abort that found every place taken, that failed, or that its deadline
#   ended is kept on a list of at most `FAILED_ABORTS_KEPT` uploads. When the
#   list is full the oldest is dropped to make room; an upload tried
#   `ABORT_TRIES` times is dropped too (`Cleanups.aborts_dropped`). The
#   bucket's lifecycle rule (`AbortIncompleteMultipartUpload`) removes a
#   dropped upload.
#
# The list is sent again when the store answers a request again: any answer,
# of any status, proves the store is there. One pass at a time, in a place
# like any other task: it aborts the uploads of the list one by one, oldest
# first, and stops at the first that fails (back on the list, at its end).
# After a pass that stopped so, the next one waits: `RETRY_FIRST_NS` (1 s)
# after the first such pass, twice the wait before after each next one, at
# most `RETRY_CAP_NS` (60 s), each wait cut by up to half by a number drawn
# from the upstream's seed, so that stores that failed together do not ask
# again together. A pass that empties the list starts the waits again.
# =============================================================================

from objectstore import Path

from .health import mix

comptime CLEANUPS_AT_ONCE = 16
"""How many tasks of the work after failed writes are queued or run at once."""
comptime CLEANUP_DEADLINE_NS = UInt64(10_000_000_000)
"""How long the requests of one task may take in all."""
comptime FAILED_ABORTS_KEPT = 1024
"""The most failed aborts the upstream keeps to send again."""
comptime ABORT_TRIES = UInt32(8)
"""How many times an abort is sent before its upload is left to the bucket's
lifecycle rule."""
comptime RETRY_FIRST_NS = UInt64(1_000_000_000)
"""The wait after the first pass over the failed aborts that stopped on a
failure."""
comptime RETRY_CAP_NS = UInt64(60_000_000_000)
"""The longest wait between two passes over the failed aborts."""


@fieldwise_init
struct Cleanups(Copyable, Movable):
    """What the work after failed writes did and holds, since the upstream was
    made."""

    var looks_skipped: UInt64
    """Looks after single PUTs that got no answer that were not made: every
    place was taken."""
    var failed_aborts: UInt64
    """The multipart uploads whose abort failed (or found no place), kept to be
    aborted again: the size of the list now."""
    var aborts_dropped: UInt64
    """Failed aborts dropped from that list, the oldest when it was full or one
    tried `ABORT_TRIES` times: left to the bucket's lifecycle rule."""


@fieldwise_init
struct Upload(Copyable, Movable):
    """An upload to abort, and how many times its abort was sent."""

    var key: Path
    var id: String
    var tries: UInt32


def next_wait(last_ns: UInt64) -> UInt64:
    """The wait after `last_ns`: `RETRY_FIRST_NS` after none, then twice the
    last, at most `RETRY_CAP_NS`."""
    if last_ns == 0:
        return RETRY_FIRST_NS
    return min(last_ns * 2, RETRY_CAP_NS)


def jitter_permille(seed: UInt64, n: UInt64) -> UInt64:
    """The part of a wait that is waited after the `n`-th failed pass, in
    thousandths: 500 to 999, drawn from `seed`."""
    return UInt64(500) + mix(seed ^ n) % 500


struct FailedAborts(Movable, Sized):
    """The failed aborts, oldest first, at most `bound` of them; and the waits
    between passes over them (module header)."""

    var list: List[Upload]
    var bound: Int
    var dropped: UInt64
    var passing: Bool
    """A pass over the list is queued or runs."""
    var wait_ns: UInt64
    """The wait after the last pass that stopped on a failure; zero when the
    last pass emptied the list, or none ran."""
    var not_before: Optional[UInt64]
    """No pass begins before this."""

    def __init__(out self, bound: Int):
        """A list of at most `bound` uploads, and at least one."""
        self.bound = max(bound, 1)
        self.list = List[Upload](capacity=self.bound)
        self.dropped = 0
        self.passing = False
        self.wait_ns = 0
        self.not_before = Optional[UInt64]()

    def __len__(self) -> Int:
        return len(self.list)

    def keep(mut self, var upload: Upload):
        """Keeps `upload` at the end of the list; drops it if it was tried
        `ABORT_TRIES` times, and the oldest if the list is full."""
        if upload.tries >= ABORT_TRIES:
            self.dropped += 1
            return
        if len(self.list) >= self.bound:
            _ = self.list.pop(0)
            self.dropped += 1
        self.list.append(upload^)

    def begin(mut self, now: UInt64) -> Bool:
        """Whether a pass may begin at `now`: there is something to abort, none
        runs, and the wait after the last failed pass is over. Marks the pass
        begun if so."""
        var due = not self.not_before or now >= self.not_before.value()
        var begins = len(self.list) > 0 and not self.passing and due
        if begins:
            self.passing = True
        return begins

    def end(mut self, now: UInt64, var failed: Optional[Upload], jitter: UInt64):
        """The pass ended at `now`, on the failure of `failed` if given (kept
        again; the next pass waits `jitter` thousandths of the next wait), or
        with the list empty."""
        self.passing = False
        if not failed:
            self.wait_ns = 0
            self.not_before = Optional[UInt64]()
            return
        self.keep(failed.take())
        self.wait_ns = next_wait(self.wait_ns)
        self.not_before = Optional[UInt64](now + self.wait_ns * jitter // 1000)
