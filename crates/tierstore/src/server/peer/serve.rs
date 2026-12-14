//! The serving side of the peer channel (`docs/design/write-behind-ownership.md` 9): what a node
//! with `peer_listen` answers to the nodes that ask it for a key it may hold the only copy of.
//!
//! A request is `GET` or `HEAD` of `/_tierstore/v1/peer/<key>`, the key percent-encoded as SigV4
//! encodes a path segment (`/` too), signed with the peer key as any request of the S3 front is
//! ([`auth::verify`]); an unsigned request, or one signed with another key, is `403` with the S3
//! error document. The answer comes from [`Outbox::lookup`] of the outbox the cache owns, and
//! from nothing else:
//!
//! - a live record: `200` for the whole body, `206` for a `Range` the record's size allows and
//!   `416` for one it does not (`content-range: bytes */<size>`), with `content-length`, `etag`
//!   (the quoted SHA-256 of the body), `last-modified`, `x-tierstore-ack` (the level of the
//!   record) and the body streamed from the lane, never held whole; a `HEAD` is the `200` with
//!   no body and the size as `content-length`;
//! - a delete not yet copied: `404` with `x-tierstore-peer: tombstone`;
//! - no record: `404` with `x-tierstore-peer: none`;
//! - a process whose cache does not own an outbox (it waits read-only, handed the lock over, or
//!   lost it): `503` with `retry-after: 1`;
//! - any other path or method: `400 InvalidRequest`.
//!
//! [`serve`] takes the socket [`super::open`] bound and serves it until the future is dropped,
//! which is when the outbox's run ends. At most [`MOST_CONNECTIONS`] connections are served at
//! once: the accept loop takes a permit before it accepts, so a flood waits in the socket's queue.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use hyper::body::Incoming as RequestBody;
use hyper::http::request::Parts;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use percent_encoding::percent_decode_str;
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;

use super::{ANSWER, PATH};
use crate::Window;
use crate::server::auth;
use crate::server::local_cache::LocalCache;
use crate::server::ops::ack::{HEADER, level_name};
use crate::server::ops::{asked, object_headers, read_answer};
use crate::server::outbox::node::{Found, LiveRecord, Outbox};
use crate::server::reply::{Answer, S3Error, answer};
use crate::server::request::header;
use crate::server::{ACCEPT_PAUSE, ServerConfig};

/// The most connections the channel serves at once.
pub(super) const MOST_CONNECTIONS: usize = 256;

/// How long a connection has to send the head of its request, and to send the next one.
const HEADER_WAIT: Duration = Duration::from_secs(10);

/// The key of the object a request of the channel asks for: what follows [`PATH`], decoded.
fn key_of(parts: &Parts) -> Option<String> {
    let rest = parts.uri.path().strip_prefix(PATH)?;
    let key = percent_decode_str(rest).decode_utf8().ok()?;
    (!key.is_empty()).then(|| key.into_owned())
}

/// The `404` of a key the outbox has no record of, or a delete of: `word` says which.
fn absent(word: &str) -> Answer {
    let headers = [(ANSWER, word.to_owned())];
    answer(StatusCode::NOT_FOUND, &headers, Bytes::new())
}

/// The answer to the request `parts` for the record `record` of the outbox `outbox`.
fn record_answer(outbox: &Outbox, parts: &Parts, record: Box<LiveRecord>) -> Answer {
    let size = record.meta.size;
    let mut headers = object_headers(&record.meta);
    headers.push((HEADER, level_name(record.level).to_owned()));
    if parts.method == Method::HEAD {
        headers.push(("content-length", size.to_string()));
        return answer(StatusCode::OK, &headers, Bytes::new());
    }
    match Window::of(asked(header(&parts.headers, "range")), size) {
        Window::Whole => read_answer(StatusCode::OK, &headers, size, outbox.body(record, None)),
        Window::Part(range) => {
            let (start, len) = (range.offset(), range.size());
            let last = start + len - 1;
            headers.push(("content-range", format!("bytes {start}-{last}/{size}")));
            let body = outbox.body(record, Some((start, len)));
            read_answer(StatusCode::PARTIAL_CONTENT, &headers, len, body)
        }
        Window::Unsatisfiable => {
            headers.push(("content-range", format!("bytes */{size}")));
            answer(StatusCode::RANGE_NOT_SATISFIABLE, &headers, Bytes::new())
        }
    }
}

/// The answer to the request `parts`, or why it is refused.
fn answered(cache: &LocalCache, config: &ServerConfig, parts: &Parts) -> Result<Answer, S3Error> {
    auth::verify(config, parts)?;
    let reads = matches!(parts.method, Method::GET | Method::HEAD);
    let (Some(key), true) = (key_of(parts), reads) else {
        return Err(S3Error::invalid_request(
            "the peer channel answers GET and HEAD of /_tierstore/v1/peer/<key>",
        ));
    };
    let Some(outbox) = cache.owned_outbox() else {
        return Err(S3Error::slow_down(
            "this process does not hold the cache lock, so it answers no peer call; ask again",
        ));
    };
    Ok(match outbox.lookup(&key) {
        None => absent("none"),
        Some(Found::Deleted) => absent("tombstone"),
        Some(Found::Live(record)) => record_answer(outbox, parts, record),
    })
}

/// The answer to the request `parts` of the channel, whose `id` names it in an error document:
/// the answer of the outbox `cache` owns, or the refusal.
pub(super) fn respond(
    cache: &LocalCache,
    config: &ServerConfig,
    parts: &Parts,
    id: &str,
) -> Answer {
    if !super::ANSWERING {
        let off = S3Error::unsupported("the peer channel is off");
        return off.into_answer(parts.uri.path(), id);
    }
    answered(cache, config, parts).unwrap_or_else(|error| error.into_answer(parts.uri.path(), id))
}

/// What the connections of the channel share.
struct Serving {
    cache: LocalCache,
    /// The settings the signature of a request is checked against: the peer key is its full key.
    config: ServerConfig,
    /// The number the next request is given, for its error document.
    ids: AtomicU64,
}

impl Serving {
    /// The answer to the request `parts`.
    fn answer(&self, parts: &Parts) -> Answer {
        let number = self.ids.fetch_add(1, Ordering::Relaxed);
        respond(&self.cache, &self.config, parts, &format!("{number:016X}"))
    }
}

/// Serves the connection `stream`, holding `permit` until it ends.
async fn connection(
    stream: TcpStream,
    serving: Arc<Serving>,
    _permit: Option<OwnedSemaphorePermit>,
) {
    // The head and a small body are two writes: no waiting for the peer's delayed acknowledgement.
    let _ = stream.set_nodelay(true);
    let service = service_fn(move |request: Request<RequestBody>| {
        let serving = Arc::clone(&serving);
        async move { Ok::<_, Infallible>(serving.answer(&request.into_parts().0)) }
    });
    let served = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_WAIT)
        .serve_connection(TokioIo::new(stream), service);
    // How a connection ended has nothing to tell the other side.
    let _ = served.await;
}

/// Serves the channel of `outbox`, which `cache` owns, on the socket [`super::open`] bound, until
/// the future is dropped (it never ends): the connections go with it. A node with no socket or no
/// key serves nothing, and the future waits for ever.
pub(in crate::server) async fn serve(cache: &LocalCache, outbox: &Arc<Outbox>) {
    let peers = outbox.peers();
    let (Some(listener), Some((id, secret))) = (peers.take_listener(), peers.key()) else {
        return std::future::pending().await;
    };
    let config = ServerConfig::new("peer", id, secret, Arc::clone(outbox.clock()));
    let serving = Arc::new(Serving {
        cache: cache.clone(),
        config,
        ids: AtomicU64::new(0),
    });
    let permits = Arc::new(Semaphore::new(MOST_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        // The permit is taken before the next accept, so a flood waits in the socket's queue and
        // not in tasks. The semaphore is never closed.
        let permit = Arc::clone(&permits).acquire_owned().await.ok();
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(connection(stream, Arc::clone(&serving), permit));
                }
                Err(why) => {
                    tracing::warn!("tierstore: peer: accept: {why}");
                    outbox.sleeper().sleep(ACCEPT_PAUSE).await;
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
