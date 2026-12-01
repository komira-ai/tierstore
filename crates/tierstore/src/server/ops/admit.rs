//! The admission of a write: the checks of its head and the permit it holds while it is stored.

use crate::server::Server;
use crate::server::admission::{Client, Slot};
use crate::server::presign::Grant;
use crate::server::reply::S3Error;

impl Server {
    /// Lets a streamed body in, before any byte of it is read: refuses a body of unknown length
    /// where the backend needs the length (411), one that says it is longer than the limit
    /// (413, so that nothing is stored and no upload is begun), and one that comes when the
    /// server is taking as many as it may and no slot is freed for
    /// [`put_permit_wait`](crate::server::ServerConfig::put_permit_wait) (503 `SlowDown`, with
    /// `Retry-After`; see [`permit`](Self::permit)). The checks of the head come first, so a
    /// request that is refused for them does not wait; the wait is on the permit alone and no
    /// byte of the body is read during it.
    /// Gives the permit that is held until the body is stored or refused.
    pub(super) async fn admit(
        &self,
        len: Option<u64>,
        presign: Option<&Grant>,
    ) -> Result<Slot, S3Error> {
        let limit = self.config.max_request_bytes;
        let cap = presign.map_or(u64::MAX, |grant| grant.max_object_bytes);
        let limit = limit.min(usize::try_from(cap).unwrap_or(usize::MAX));
        match len {
            None if self.backend.needs_length() => return Err(S3Error::length_required()),
            Some(declared) if declared > limit as u64 => return Err(S3Error::too_large(limit)),
            _ => {}
        }
        self.permit().await
    }

    /// The permit of a write, which [`admit`](Self::admit) gives a body and a copy of an object
    /// holds while it is made, and a copy into a part while it puts the bytes it reads: a slot of
    /// the bodies, taken in the name of the request's client, at once if one is free, otherwise
    /// when one is given to it, or 503 `SlowDown` when
    /// [`put_permit_wait`](crate::server::ServerConfig::put_permit_wait) passes with no slot
    /// freed (`admission`).
    pub(in crate::server) async fn permit(&self) -> Result<Slot, S3Error> {
        let wait = self.config.put_permit_wait;
        let taken = self.puts.take(Client::current(), wait).await;
        taken.ok_or_else(S3Error::busy)
    }
}
