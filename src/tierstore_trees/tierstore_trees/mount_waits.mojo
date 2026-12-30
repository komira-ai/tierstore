# =============================================================================
# mount_waits.mojo: the waits of `tierstore mount` and its stop (the Rust
# release's crates/tierstore/src/server/verbs/mount.rs: the `Sleeper` of its
# rig, and `signalled`, the future that resolves at the first SIGTERM or
# SIGINT).
#
# The Rust verb is a future that selects, `biased`, between its stop and each
# thing it waits for. This verb is synchronous, so the stop is a thing it
# asks. `Waits` is the seam: `stopped` says whether a stop has come (asked
# before each call of the service, before each renewal and around the
# placement again, where the Rust verb's selects are), and `sleep_ms` waits
# `ms` milliseconds and says whether a stop came before or during the wait
# (the stop wins over the wait, as in the Rust select). Its waits are the
# verb's two: `WATCH_MS` between the looks at the path, and `AGAIN_MS` before
# the service is asked again after UNAVAILABLE.
#
# `SystemWaits` is the system's: it installs komira's stop-signal handler
# (`supervisor.install_stop_signal_handler`, SIGTERM and SIGINT into a latch;
# when that fails the stop never comes, as the Rust verb's `signalled` pends
# forever) and sleeps in slices of `SLICE_MS`, reading the latch between
# them, so a signal ends a wait within one slice. The tests' waits, which
# count the waits and run what a test asks at the n-th one, are in
# mount_testing.mojo.
# =============================================================================

from std.time import sleep

from supervisor import install_stop_signal_handler, take_stop_signal

comptime WATCH_MS: UInt64 = 5_000
"""How often a mount looks whether its path is still mounted."""

comptime AGAIN_MS: UInt64 = 1_000
"""The wait before the service is asked again after an UNAVAILABLE."""

comptime SLICE_MS: UInt64 = 100
"""The longest the system sleeps between two reads of the stop latch."""


trait Waits(Copyable, Deinitable, Movable):
    """The waits of a mount, and its stop."""

    def stopped(mut self) -> Bool:
        """Whether a stop (SIGTERM or SIGINT) has come."""
        ...

    def sleep_ms(mut self, ms: UInt64) -> Bool:
        """Waits `ms` milliseconds; true when a stop came before or during
        the wait (the wait then ends at once)."""
        ...


struct SystemWaits(Waits):
    """The system's waits: real sleeps, and the stop of SIGTERM or SIGINT."""

    var _stop: Bool

    def __init__(out self):
        self._stop = False
        try:
            install_stop_signal_handler()
        except:
            pass

    def stopped(mut self) -> Bool:
        if not self._stop and take_stop_signal() != 0:
            self._stop = True
        return self._stop

    def sleep_ms(mut self, ms: UInt64) -> Bool:
        var left = ms
        while left > 0:
            if self.stopped():
                return True
            var part = SLICE_MS if left > SLICE_MS else left
            sleep(Float64(part) / 1000.0)
            left -= part
        return self.stopped()
