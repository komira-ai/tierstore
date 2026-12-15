//! The one reader of the machine's clock: the time since the live rig started, which the cases
//! read through their rig (`Rig::now`), so that their tests move a time of their own, and the
//! date a request is signed at ([`unix_seconds`]).

use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use std::time::{SystemTime, UNIX_EPOCH};

/// The time since it was made.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stopwatch(Instant);

impl Stopwatch {
    /// A stopwatch from now.
    #[expect(
        clippy::disallowed_methods,
        reason = "the clock of the live rig, the one reader of the machine's time"
    )]
    pub(crate) fn start() -> Self {
        Self(Instant::now())
    }

    /// The time since [`Stopwatch::start`].
    pub(crate) fn elapsed(self) -> Duration {
        self.0.elapsed()
    }
}

/// The seconds since 1970-01-01 UTC by the machine's clock: the date a SigV4 request is signed
/// at, which the node it goes to checks against its own clock. A clock before 1970 reads 0.
#[cfg(target_os = "linux")]
#[expect(
    clippy::disallowed_methods,
    reason = "the clock of the live rig, the one reader of the machine's time"
)]
pub(crate) fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(all(test, target_os = "linux"))]
#[path = "clock_tests.rs"]
mod tests;
