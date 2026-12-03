//! What the OCI front may hold at once, how a request over a bound is answered, and the gauges of
//! each bound on `/metricz`.
//!
//! - **Detached calls.** The store's calls of a push (a chunk, the end of an upload, a manifest)
//!   and of the fill of a blob from the upstream run on a task of their own that a client's
//!   leaving does not end. A request takes one of [`MAX_DETACHED`] slots before the task is
//!   spawned and the task holds it until the call ends; a request that finds every slot taken is
//!   answered 503 `UNAVAILABLE` with `Retry-After`, before anything is stored, and is counted.
//!   Gauges: `tierstore_oci_detached_in_flight` and the counter
//!   `tierstore_oci_detached_refused_total`.
//! - **Chunks of an upload.** An upload holds at most [`MAX_UPLOAD_CHUNKS`] chunks. The listing of
//!   its chunks, which every `PATCH` and the end of the upload read whole, and the keys that the
//!   end of the upload hands to its deletion, are so at most that many entries. A `PATCH` of an
//!   upload that holds that many is answered 400 `BLOB_UPLOAD_INVALID` before its chunk is read or
//!   stored, and is counted; the upload is as it was and may be ended. Gauges:
//!   `tierstore_oci_upload_chunks_most`, the most chunks an upload has been seen to hold, and the
//!   counter `tierstore_oci_upload_chunks_refused_total`.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use hyper::StatusCode;
use hyper::header::HeaderValue;
use serde_json::{Value, json};
use tokio::sync::OwnedSemaphorePermit;

use super::metrics::Outcome;
use super::push::Answer;
use super::{OciFront, error};
use crate::server::detached::DetachedSlots;

#[cfg(doc)]
use crate::server::detached::MAX_DETACHED;

/// The most chunks one upload may hold. An upload's chunk is one object of about 90 bytes of key
/// (`<prefix>uploads/<32 hex>/c<20 digits>`) and a listing entry of about twice that in memory, so
/// a listing of this many is a few MiB; at the 5 MiB a client commonly sends in a chunk, this many
/// chunks are a blob of 250 GiB, and a client that sends the blob in one request or in larger
/// chunks has far fewer.
pub(super) const MAX_UPLOAD_CHUNKS: usize = 50_000;

/// The gauge of the detached calls running.
const DETACHED_IN_FLIGHT: &str = "tierstore_oci_detached_in_flight";

/// The counter of the requests refused for want of a slot of the detached calls.
const DETACHED_REFUSED: &str = "tierstore_oci_detached_refused_total";

/// The gauge of the most chunks an upload has been seen to hold.
const CHUNKS_MOST: &str = "tierstore_oci_upload_chunks_most";

/// The counter of the chunks refused because their upload held [`MAX_UPLOAD_CHUNKS`].
const CHUNKS_REFUSED: &str = "tierstore_oci_upload_chunks_refused_total";

/// The slots of the detached calls of the front, and its counts of the chunks of uploads.
#[derive(Debug, Default)]
pub(super) struct OciBounds {
    pub(super) slots: DetachedSlots,
    chunks_most: AtomicU64,
    chunks_refused: AtomicU64,
}

impl OciBounds {
    /// Notes that an upload was found holding `held` chunks.
    pub(super) fn note_chunks(&self, held: usize) {
        self.chunks_most.fetch_max(held as u64, Ordering::Relaxed);
    }

    /// The most chunks an upload has been seen to hold.
    pub(super) fn chunks_most(&self) -> u64 {
        self.chunks_most.load(Ordering::Relaxed)
    }

    /// The chunks refused because their upload was full.
    pub(super) fn chunks_refused(&self) -> u64 {
        self.chunks_refused.load(Ordering::Relaxed)
    }

    /// The families of the bounds in the Prometheus text format.
    pub(super) fn render(&self) -> String {
        let mut text = String::new();
        let running = self.slots.in_flight();
        let refused = self.slots.refused();
        let _ = writeln!(text, "# TYPE {DETACHED_IN_FLIGHT} gauge");
        let _ = writeln!(text, "{DETACHED_IN_FLIGHT} {running}");
        let _ = writeln!(text, "# TYPE {DETACHED_REFUSED} counter");
        let _ = writeln!(text, "{DETACHED_REFUSED} {refused}");
        let _ = writeln!(text, "# TYPE {CHUNKS_MOST} gauge");
        let _ = writeln!(text, "{CHUNKS_MOST} {}", self.chunks_most());
        let _ = writeln!(text, "# TYPE {CHUNKS_REFUSED} counter");
        let _ = writeln!(text, "{CHUNKS_REFUSED} {}", self.chunks_refused());
        text
    }
}

impl OciFront {
    /// A slot for a detached call: 503 `UNAVAILABLE` with `Retry-After`, counted, if every one of
    /// [`MAX_DETACHED`] is taken.
    pub(super) fn detached_slot(&self) -> Result<OwnedSemaphorePermit, Box<Answer>> {
        self.metrics.bounds.slots.take().ok_or_else(|| {
            let message = "the store is finishing as many calls as it can; retry after a moment";
            let mut response = error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                message,
                Value::Null,
            );
            response
                .headers_mut()
                .insert("retry-after", HeaderValue::from_static("1"));
            Box::new((Outcome::Failed, response))
        })
    }

    /// Refuses a chunk more for an upload that holds `held` chunks, if that is
    /// [`MAX_UPLOAD_CHUNKS`]: 400 `BLOB_UPLOAD_INVALID`, counted.
    pub(super) fn room_for_a_chunk(&self, held: usize) -> Result<(), Box<Answer>> {
        let bounds = &self.metrics.bounds;
        if held < MAX_UPLOAD_CHUNKS {
            return Ok(());
        }
        bounds.chunks_refused.fetch_add(1, Ordering::Relaxed);
        let message = "the upload holds as many chunks as an upload may; end it with a PUT";
        let detail = json!({ "chunks": held, "most": MAX_UPLOAD_CHUNKS });
        let response = error(
            StatusCode::BAD_REQUEST,
            "BLOB_UPLOAD_INVALID",
            message,
            detail,
        );
        Err(Box::new((Outcome::Invalid, response)))
    }
}
