//! The clock of the deadlines of the claims (`docs/design/write-behind-ownership.md` 4.2 and
//! 6.2): it counts the time the machine was suspended, so a node that wakes from a suspension
//! finds its claims expired, and it is the same for every process of the machine, so a process
//! that takes the cache lock at a hand-over keeps the deadlines of the one before.

use crate::Clock;

/// `CLOCK_BOOTTIME` on Linux, in milliseconds since the machine started; on macOS
/// `CLOCK_MONOTONIC`, which there goes on while the machine sleeps.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BootClock;

impl Clock for BootClock {
    fn now(&self) -> u64 {
        #[cfg(target_os = "linux")]
        let id = rustix::time::ClockId::Boottime;
        #[cfg(not(target_os = "linux"))]
        let id = rustix::time::ClockId::Monotonic;
        let at = rustix::time::clock_gettime(id);
        let secs = u64::try_from(at.tv_sec).unwrap_or(0);
        let millis = u64::try_from(at.tv_nsec / 1_000_000).unwrap_or(0);
        secs.saturating_mul(1000).saturating_add(millis)
    }
}
