//! Why an attempt to copy a record failed (`docs/design/ack-levels.md` 7.2: the `reason` of
//! `tierstore_outbox_copy_failures_total`).

use super::Kept;
use crate::Error;

/// Why an attempt failed: counted once for each attempt that does not end with the record passed,
/// whether the record is tried again or kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The upstream did not answer, or answered with a failure that can pass (a 5xx, a timeout, a
    /// dropped connection); also a `HEAD` or a read of an existing key that failed for any other
    /// reason.
    Unavailable,
    /// The upstream is busy (a 429, a 503 `SlowDown`).
    SlowDown,
    /// The upstream answered 409: the key is being deleted or was while the put was decided.
    UpstreamConflict,
    /// The upstream has no room.
    Full,
    /// The upstream answered 404 where the copy needs the key or its bucket to be there.
    NotFound,
    /// The upstream refused the copy with an answer that will not change: the record is kept.
    Refused,
    /// The body read back from the lane files is not the record's: the record is kept.
    ReadBack,
    /// A create-only copy found other bytes under the key: the record is kept as a conflict.
    Exists,
}

impl Failure {
    /// Every reason, in the order of `Failure as usize`.
    pub(crate) const ALL: [Failure; 8] = [
        Failure::Unavailable,
        Failure::SlowDown,
        Failure::UpstreamConflict,
        Failure::Full,
        Failure::NotFound,
        Failure::Refused,
        Failure::ReadBack,
        Failure::Exists,
    ];

    /// The word of the reason, as the metric's `reason` label spells it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::SlowDown => "slow_down",
            Self::UpstreamConflict => "upstream_conflict",
            Self::Full => "full",
            Self::NotFound => "not_found",
            Self::Refused => "refused",
            Self::ReadBack => "read_back",
            Self::Exists => "exists",
        }
    }

    /// The reason an attempt that failed with `error` is tried again.
    pub(super) fn of_retry(error: &Error) -> Self {
        match error {
            Error::SlowDown(_) => Self::SlowDown,
            Error::Conflict(_) => Self::UpstreamConflict,
            Error::Full(_) => Self::Full,
            Error::NotFound(_) => Self::NotFound,
            _ => Self::Unavailable,
        }
    }

    /// The reason an attempt that kept its record for `why` failed.
    pub(super) fn of_kept(why: &Kept) -> Self {
        match why {
            Kept::Conflict => Self::Exists,
            Kept::Refused(_) | Kept::Fenced { .. } => Self::Refused,
            Kept::ReadBack(_) => Self::ReadBack,
        }
    }
}
