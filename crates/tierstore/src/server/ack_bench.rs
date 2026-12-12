//! The node whose puts `tierstore-measure` times at each level of `x-tierstore-ack`
//! (`docs/design/ack-levels.md`, section 16, slice 10): the real S3 front, which checks the
//! signature of a request and hashes its body, over a cache whose outbox has one prefix open to
//! write-behind, [`OPEN_PREFIX`].
//!
//! It is a measurement's node, not a way to run one: nothing of the `tierstore` binary or its
//! configuration reaches it. No configuration file can open a prefix in this release: `writers = "node"` is refused at load
//! until the claim slices land. The node here opens the prefix in code, with no claim, as the
//! tests of the front do. It serves no socket: only the requests of its caller reach it, one
//! [`AckBench::send`] at a time, so the time a call takes is the time of the front, the cache and
//! the outbox, with no connection in it.
//!
//! A request is made and signed by [`AckBench::prepare`], outside the time a measurement takes,
//! and sent by [`AckBench::send`]. [`AckBench::flush`] waits until every record has gone to the
//! upstream, so that a measurement's cells do not share an outbox that is filling.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::header::HeaderMap;
use hyper::{Request, StatusCode};
use sha2::{Digest as _, Sha256};
use tierstore_limits::Manager;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::server::auth::Signer;
use crate::server::local_cache::{AckLevel, CacheConfig, LocalCache, SystemDisk};
use crate::server::ops::ack::HEADER;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::node::{OpenPrefix, Ordered, Outbox, OutboxSettings};
use crate::server::{Server, ServerConfig};
use crate::{Backend, Clock, TokioSleeper};

/// The prefix whose keys the node opens to write-behind.
pub const OPEN_PREFIX: &str = "wb/";

/// The bucket the node serves.
const BUCKET: &str = "bench";

/// The id of the node's full key.
const KEY_ID: &str = "AKIDBENCH";

/// The secret of the node's full key.
const SECRET: &str = "bench-secret-0123456789-abcdefghij";

/// The host the requests are signed for, which their signature covers.
const HOST: &str = "bench.local";

/// The path of the flush call.
const FLUSH: &str = "/_tierstore/v1/flush";

/// The budget of the cache, in bytes: 1 GiB.
const CACHE_BUDGET: u64 = 1 << 30;

/// The budget of the outbox, in bytes: 16 GiB, so that no bound of the design's 7.3 is reached by
/// a measurement that flushes between its cells.
const OUTBOX_BUDGET: u64 = 16 << 30;

/// What the node could not do.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AckBenchError {
    /// The cache directory could not be opened.
    #[error("the cache in {}: {source}", .path.display())]
    Cache {
        /// The directory of the cache.
        path: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },
    /// The outbox could not be opened.
    #[error("the outbox in {}: {message}", .path.display())]
    Outbox {
        /// The directory of the outbox.
        path: PathBuf,
        /// What the outbox said.
        message: String,
    },
    /// The put could not be made into a signed request (the key is no path).
    #[error("a put of {key} is no request: {message}")]
    Request {
        /// The path of the request.
        key: String,
        /// Why it is no request.
        message: String,
    },
    /// The front answered other than 200.
    #[error("{target} was answered {status}: {body}")]
    Answered {
        /// The path of the request.
        target: String,
        /// The status of the answer.
        status: u16,
        /// The body of the answer.
        body: String,
    },
}

/// A put signed and ready to send: made outside the time a measurement takes.
#[derive(Debug)]
pub struct PreparedPut {
    /// The path of the request, for an error to name.
    target: String,
    /// The signed request.
    request: Request<Full<Bytes>>,
}

/// The node: the S3 front over a cache whose outbox has [`OPEN_PREFIX`] open, and the copier that
/// runs until [`AckBench::stop`].
pub struct AckBench {
    server: Arc<Server>,
    config: ServerConfig,
    halt: Arc<Notify>,
    running: JoinHandle<()>,
}

impl fmt::Debug for AckBench {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AckBench")
            .field("bucket", &self.config.bucket)
            .finish_non_exhaustive()
    }
}

impl AckBench {
    /// Opens the node in `dir`: the cache in `dir/cache` (write-through, the defaults of
    /// [`CacheConfig::new`], no policy, a budget of 1 GiB), the outbox in `dir/outbox` (the
    /// design's defaults, a budget of 16 GiB, [`OPEN_PREFIX`] open and ordered in its own group,
    /// no `state_prefix`), over `upstream`, and spawns the outbox's copier on `runtime`. `clock`
    /// is the time requests are signed and checked at.
    ///
    /// # Errors
    /// [`AckBenchError::Cache`] when the cache directory cannot be opened,
    /// [`AckBenchError::Outbox`] when the outbox's directory cannot be listed or replayed.
    pub fn open(
        dir: &Path,
        upstream: Arc<dyn Backend>,
        clock: Arc<dyn Clock>,
        runtime: &tokio::runtime::Handle,
    ) -> Result<Self, AckBenchError> {
        let path = dir.join("cache");
        let mut cache_config = CacheConfig::new(path.clone(), CACHE_BUDGET, Vec::new());
        cache_config.write_through = true;
        let opened = LocalCache::open(
            cache_config,
            upstream,
            Arc::new(SystemDisk),
            Arc::clone(&clock),
        );
        let cache = opened.map_err(|source| AckBenchError::Cache { path, source })?;
        let path = dir.join("outbox");
        let mut settings = OutboxSettings::at(path.clone(), OUTBOX_BUDGET);
        settings.open = vec![OpenPrefix {
            prefix: OPEN_PREFIX.to_owned(),
            order: None,
            claim_segments: None,
        }];
        settings.ordered = vec![Ordered {
            prefix: OPEN_PREFIX.to_owned(),
            order: None,
        }];
        let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(path.clone()));
        let opened = Outbox::open(
            files,
            &settings,
            Arc::new(cache.clone()),
            Arc::clone(&clock),
            Arc::new(TokioSleeper),
            Manager::unlimited(),
        );
        let outbox = opened.map_err(|error| AckBenchError::Outbox {
            path,
            message: error.to_string(),
        })?;
        let outbox = Arc::new(outbox);
        // A cache opened here holds no lock and is read-write, and no outbox is attached to it
        // yet, so the outbox is attached whatever this says.
        let _ = cache.attach_outbox(Arc::clone(&outbox));
        let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, Arc::clone(&clock));
        config.rate_clock = clock;
        config.cache = Some(cache.clone());
        config.cache_writes = true;
        let server = Server::new(Arc::new(cache), config.clone());
        let halt = Arc::new(Notify::new());
        let running = runtime.spawn({
            let halt = Arc::clone(&halt);
            async move { outbox.run(&halt).await }
        });
        Ok(Self {
            server,
            config,
            halt,
            running,
        })
    }

    /// A put of the key [`OPEN_PREFIX`] + `name` asking for `level`, create-only (`if-none-match:
    /// *`) when `create_only`, of `body`, with its `content-length`, signed with the node's key as a
    /// client signs it: the hash of the payload is the hex of the SHA-256 of `body`.
    ///
    /// # Errors
    /// [`AckBenchError::Request`] when the key makes no request path.
    pub fn prepare(
        &self,
        name: &str,
        level: AckLevel,
        create_only: bool,
        body: &[u8],
    ) -> Result<PreparedPut, AckBenchError> {
        let uri = format!("/{BUCKET}/{OPEN_PREFIX}{name}");
        let length = body.len().to_string();
        let create = [("if-none-match", "*")];
        let mut extra = vec![
            (HEADER, level.as_str()),
            ("content-length", length.as_str()),
        ];
        extra.extend_from_slice(&create[..usize::from(create_only)]);
        self.signed("PUT", &uri, &extra, body)
    }

    /// The request `method` of `uri` with the headers `extra`, signed with the node's key at the
    /// time of its clock.
    fn signed(
        &self,
        method: &str,
        uri: &str,
        extra: &[(&str, &str)],
        body: &[u8],
    ) -> Result<PreparedPut, AckBenchError> {
        let signer = Signer {
            host: HOST,
            region: &self.config.region,
            key: (KEY_ID, SECRET),
        };
        let payload = hex::encode(Sha256::digest(body));
        let now = self.config.clock.now();
        match signer.request(now, (method, uri), extra, &payload, body) {
            Ok(request) => Ok(PreparedPut {
                target: uri.to_owned(),
                request,
            }),
            Err(error) => Err(AckBenchError::Request {
                key: uri.to_owned(),
                message: error.to_string(),
            }),
        }
    }

    /// Sends `put` to the front and reads the whole answer: the level its `x-tierstore-ack`
    /// names, or `None` when it names none this release knows.
    ///
    /// # Errors
    /// [`AckBenchError::Answered`] for a status other than 200.
    pub async fn send(&self, put: PreparedPut) -> Result<Option<AckLevel>, AckBenchError> {
        let headers = self.deliver(Ok(put)).await?;
        let named = headers.get(HEADER).and_then(|value| value.to_str().ok());
        Ok(named.and_then(AckLevel::named))
    }

    /// Calls `POST /_tierstore/v1/flush` with `{}`: waits, at most the outbox's `barrier_wait`
    /// (30 s), until every record has gone to the upstream.
    ///
    /// # Errors
    /// [`AckBenchError::Answered`] when the flush gave up: a record is kept for the operator, or
    /// the wait ended first.
    pub async fn flush(&self) -> Result<(), AckBenchError> {
        let put = self.signed("POST", FLUSH, &[], b"{}");
        self.deliver(put).await.map(|_headers| ())
    }

    /// Sends the signed request `put`, if it is one, and reads the whole answer: its headers when
    /// the status is 200.
    async fn deliver(
        &self,
        put: Result<PreparedPut, AckBenchError>,
    ) -> Result<HeaderMap, AckBenchError> {
        let PreparedPut { target, request } = put?;
        let (parts, body) = self.server.handle(request).await.into_parts();
        // An answer of the front that is held whole (the answer to a put or a flush is) has no
        // error to give; the empty body stands for one that had.
        let bytes = body
            .collect()
            .await
            .map(|whole| whole.to_bytes())
            .unwrap_or_default();
        if parts.status == StatusCode::OK {
            return Ok(parts.headers);
        }
        Err(AckBenchError::Answered {
            target,
            status: parts.status.as_u16(),
            body: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }

    /// Stops the copier as a stop of the process does, and waits for it.
    pub async fn stop(self) {
        self.halt.notify_one();
        let _ = self.running.await;
    }
}

#[cfg(test)]
#[path = "ack_bench_tests.rs"]
mod tests;
