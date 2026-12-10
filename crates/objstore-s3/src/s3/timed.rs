//! The time of each request a store sends, by its operation ([`S3Store::request_times`]).
//!
//! A request's time runs from just before it is signed until its answer's status and headers
//! arrived, or until it failed: the store's time and the network's, not the wait for the keys to
//! sign it with, and not the time its answer's body takes to be read. A request sent again to
//! another endpoint is a request of its own, and so is each part of a multipart upload.
//!
//! The same time is also counted in the pools of the store's connections by operation and outcome
//! ([`Outcome`]: the answer's status class, or `failed` for none), with the pools' own times, each
//! a [`Series`] (`slots.rs`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reqwest::Method;

use super::S3Store;
use crate::ObjectKey;

const fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

/// The upper bounds of the buckets of [`OpTimes::at_most`], in ascending order: fine from 1 ms to
/// 25 ms, where the requests of a store in the same zone fall, then coarser up to a minute.
pub const REQUEST_BOUNDS: [Duration; 19] = [
    ms(1),
    ms(2),
    ms(3),
    ms(5),
    ms(7),
    ms(10),
    ms(15),
    ms(20),
    ms(25),
    ms(50),
    ms(100),
    ms(250),
    ms(500),
    ms(1_000),
    ms(2_500),
    ms(5_000),
    ms(10_000),
    ms(30_000),
    ms(60_000),
];

/// What a request asks of the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RequestOp {
    /// A GET of an object, whole or a range.
    Get,
    /// A HEAD of an object.
    Head,
    /// A PUT of a whole object (and of a bucket, by [`S3Store::create_bucket`]).
    Put,
    /// A copy within the bucket: CopyObject, or UploadPartCopy.
    Copy,
    /// A DELETE of an object.
    Delete,
    /// A listing of the bucket's objects.
    List,
    /// A call of a multipart upload: its start, a part, its completion, its abort, and the
    /// listings of uploads and of parts.
    Multipart,
    /// A CreateSession of a directory bucket of S3 Express One Zone.
    Session,
}

impl RequestOp {
    /// Every operation, in the order of the enum.
    pub const ALL: [RequestOp; 8] = [
        Self::Get,
        Self::Head,
        Self::Put,
        Self::Copy,
        Self::Delete,
        Self::List,
        Self::Multipart,
        Self::Session,
    ];

    /// The name of the operation, in lowercase: `get`, `head`, `put`, `copy`, `delete`, `list`,
    /// `multipart` or `session`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Head => "head",
            Self::Put => "put",
            Self::Copy => "copy",
            Self::Delete => "delete",
            Self::List => "list",
            Self::Multipart => "multipart",
            Self::Session => "session",
        }
    }

    /// The operation of a request with `method` of the object `key` (`None`: of the bucket) and
    /// the query `query`, which is not a copy or a CreateSession (those name theirs): a call of a
    /// multipart upload by its query, whatever its method, and any POST.
    pub(super) fn of(method: &Method, key: Option<&ObjectKey>, query: &[(&str, String)]) -> Self {
        let multipart = query
            .iter()
            .any(|(k, _)| matches!(*k, "uploads" | "uploadId"));
        match *method {
            _ if multipart => Self::Multipart,
            Method::HEAD => Self::Head,
            Method::PUT => Self::Put,
            Method::DELETE => Self::Delete,
            Method::GET if key.is_some() => Self::Get,
            Method::GET => Self::List,
            // A POST: the start or the completion of an upload.
            _ => Self::Multipart,
        }
    }
}

/// The times of the requests of one operation so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpTimes {
    /// For each bound of [`REQUEST_BOUNDS`], in its order, the requests that took at most it.
    pub at_most: [u64; REQUEST_BOUNDS.len()],
    /// The requests, of any time.
    pub count: u64,
    /// Their times added up.
    pub sum: Duration,
}

/// How a request sent to the store ended, by its answer's status class, or with no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outcome {
    /// An answer whose status is 2xx.
    Success,
    /// An answer whose status is 3xx (a 304 of a conditional read among them).
    Redirect,
    /// An answer whose status is 4xx (a 404 of an object the store does not have among them).
    ClientError,
    /// An answer whose status is 5xx.
    ServerError,
    /// An answer of another status (1xx).
    Other,
    /// No answer: the request could not be sent, or got no answer's headers in time.
    Failed,
}

impl Outcome {
    /// Every outcome, in the order of the enum.
    pub const ALL: [Outcome; 6] = [
        Self::Success,
        Self::Redirect,
        Self::ClientError,
        Self::ServerError,
        Self::Other,
        Self::Failed,
    ];

    /// The name of the outcome: `2xx`, `3xx`, `4xx`, `5xx`, `other` or `failed`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Success => "2xx",
            Self::Redirect => "3xx",
            Self::ClientError => "4xx",
            Self::ServerError => "5xx",
            Self::Other => "other",
            Self::Failed => "failed",
        }
    }

    /// The outcome of a request whose answer has `status`, or none (`None`).
    pub(super) fn of(status: Option<reqwest::StatusCode>) -> Self {
        match status {
            None => Self::Failed,
            Some(status) if status.is_success() => Self::Success,
            Some(status) if status.is_redirection() => Self::Redirect,
            Some(status) if status.is_client_error() => Self::ClientError,
            Some(status) if status.is_server_error() => Self::ServerError,
            Some(_) => Self::Other,
        }
    }
}

/// The times of one series: the count by bucket of [`REQUEST_BOUNDS`], the last bucket for those
/// past every bound, and the times added up, in nanoseconds.
#[derive(Debug, Default)]
pub(super) struct Series {
    buckets: [AtomicU64; REQUEST_BOUNDS.len() + 1],
    nanos: AtomicU64,
}

impl Series {
    /// One more sample, of `took`.
    pub(super) fn record(&self, took: Duration) {
        let bucket = REQUEST_BOUNDS
            .iter()
            .take_while(|bound| took > **bound)
            .count();
        let nanos = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
        let _ = self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        let _ = self.nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    /// The samples so far.
    pub(super) fn times(&self) -> OpTimes {
        let mut times = OpTimes::default();
        for (at_most, bucket) in times.at_most.iter_mut().zip(&self.buckets) {
            times.count += bucket.load(Ordering::Relaxed);
            *at_most = times.count;
        }
        times.count += self.buckets[REQUEST_BOUNDS.len()].load(Ordering::Relaxed);
        times.sum = Duration::from_nanos(self.nanos.load(Ordering::Relaxed));
        times
    }
}

/// The times of the requests of each operation: one [`Series`] for each.
#[derive(Debug, Default)]
pub(super) struct Times {
    ops: [Series; RequestOp::ALL.len()],
}

impl Times {
    /// A request of `op` took `took`.
    pub(super) fn record(&self, op: RequestOp, took: Duration) {
        self.ops[op as usize].record(took);
    }

    /// The times of the requests of `op` so far.
    pub(super) fn of(&self, op: RequestOp) -> OpTimes {
        self.ops[op as usize].times()
    }
}

impl S3Store {
    /// The times of the requests of `op` this store has sent so far (module docs of `timed.rs`):
    /// every request, whatever its answer, a failed one included.
    #[must_use]
    pub fn request_times(&self, op: RequestOp) -> OpTimes {
        self.conn.times.of(op)
    }
}

#[cfg(test)]
#[path = "timed_tests.rs"]
mod tests;
