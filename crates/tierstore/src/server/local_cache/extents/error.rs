//! Why a fill of a range of the S3 front's partial entry left nothing in the cache.

use crate::Error;

/// Why a fill of the cells of a partial entry (module `front`) kept nothing. It is counted by
/// its reason in `tierstore_cache_extent_fill_failures_total`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(in crate::server::local_cache) enum RangeError {
    /// The upstream failed or has no such object.
    #[error("upstream")]
    Upstream,
    /// The upstream gave other than the bytes the range has.
    #[error("short")]
    Short,
    /// The range does not fit the budget, or would take the cache past its critical mark.
    #[error("no space")]
    NoSpace,
    /// No permit of the pool of `fill_socket_concurrency` came free in time.
    #[error("busy")]
    Busy,
    /// This process does not hold the lock of the cache directory, or lost it during the fill.
    #[error("read-only")]
    ReadOnly,
    /// The cache directory could not be written.
    #[error("io")]
    Io,
    /// The entry was removed or replaced while the range was read (a write or a delete through
    /// the cache, or another version of the object).
    #[error("changed")]
    Changed,
    /// The task of the fill panicked or was cancelled.
    #[error("aborted")]
    Aborted,
}

impl From<Error> for RangeError {
    fn from(_: Error) -> Self {
        Self::Upstream
    }
}

impl From<std::io::Error> for RangeError {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}
