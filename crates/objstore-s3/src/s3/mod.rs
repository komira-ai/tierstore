//! An [`ObjectStore`] over the S3 REST API: SigV4 signing, over plain HTTP or over TLS, with the
//! bucket in the path or in the host name ([`Addressing`]; `endpoint.rs`).
//!
//! Written against S3 as MinIO and RustFS serve it, and as AWS serves it. An `https` endpoint's
//! certificate is verified against the system's CA certificates and those of
//! [`S3Config::ca_pem`]; nothing turns the check off. It signs every payload it has (the store
//! checks the body against the signed hash; a part streamed from a source, whose hash is
//! not known when the request is signed, is sent with `UNSIGNED-PAYLOAD`, see `parts.rs`),
//! refuses a ranged read answered with
//! anything but the exact range asked for, and deletes the exact object version on a
//! store with Object Lock, so a retained object is refused rather than hidden behind a
//! delete marker.
//!
//! [`ObjectStore::put_stream`] of an object of a known length is one PUT whose body is streamed
//! as it is given (never held whole), up to [`S3Tuning::single_put_max`] (by default
//! [`SINGLE_PUT_MAX`], 5 GiB, S3's limit for one PUT); a longer one is a multipart upload
//! (`multipart.rs`): parts of [`part_size_of`] the store's [`S3Tuning::part_bytes`] sent one at a
//! time, each held in memory only while it is sent, and the upload aborted on any failure.
//!
//! Beyond the trait, [`S3Store`] has the calls an object used for coordination needs
//! (`tagged.rs`): [`S3Store::head`] (size, entity tag, time of last write),
//! [`S3Store::get_all`], [`S3Store::put_if_match`] and [`S3Store::delete_if_match`] (`If-Match`),
//! [`S3Store::list_stamped`] (a listing with the time of last write).
//!
//! A caller that drives a multipart upload itself has the four calls one at a time
//! (`parts.rs`): [`S3Store::create_multipart`], [`S3Store::upload_part_stream`] (the part
//! is sent as it is read from a stream, never held whole), [`S3Store::complete_multipart`]
//! and [`S3Store::abort_multipart`]; [`S3Store::list_multipart_uploads`] lists the uploads
//! that are neither completed nor aborted.
//!
//! A create-only write can name the SHA-256 of its body for the store to check, and a HEAD reads
//! the digest an object was written with back (`checksum.rs`):
//! [`S3Store::put_stream_new_sha256`] and [`S3Store::head_sha256`].
//!
//! Every single PUT names itself with a token of its own, and one that got no answer from the
//! store (its body or its transport failed) is followed by one look at the key, which deletes an
//! object of the wrong length that the PUT made, and only that one (`cut_put.rs`,
//! [`S3Store::cut_puts`]). The look, and the abort of a multipart upload that failed, run in
//! tasks of their own, bounded in number and in time, after the write has given its error;
//! aborts that fail are kept, a bounded list, and sent again when the store answers again
//! (`cleanup.rs`, [`S3Store::cleanups`]). A streamed write can send digests of its body for the
//! store to check ([`S3Store::put_stream_new_checked`], [`S3Store::put_stream_replacing_checked`]).
//!
//! A copy within the bucket is the store's own (`copy.rs`): [`S3Store::copy_object`] and
//! [`S3Store::upload_part_copy`], with the source's conditions sent for the store to test.
//!
//! A directory bucket of S3 Express One Zone (a bucket whose name ends in `--x-s3`) is reached
//! with sessions (`express.rs`): a task of the store's own asks for them with CreateSession and
//! renews each before it ends, never on a request's path, and every request is signed for the
//! service `s3express` with the session's keys, its token as `x-amz-s3session-token`. The time
//! of each request the store sends is counted by its operation (`timed.rs`,
//! [`S3Store::request_times`]), and, in the pools of its connections, which stores that share
//! them share too (`slots.rs`), by its operation and outcome, with each request's wait for a place
//! and how long it held it ([`Connections::wait_times`], [`Connections::answer_times`],
//! [`Connections::held_times`]).

mod answer;
#[cfg(test)]
mod answer_tests;
mod bound;
mod checksum;
mod class;
mod cleanup;
mod copy;
mod credentials;
mod cut_put;
mod endpoint;
mod express;
mod failover;
#[cfg(feature = "testkit")]
pub mod fake;
mod health;
mod multipart;
mod parts;
#[cfg(test)]
mod read_limit_tests;
mod signed;
mod sigv4;
mod slots;
mod streamed;
mod tagged;
mod timed;
mod times;
mod tuning;
mod xml;

pub use answer::{
    AnswerKind, ERROR_BODY_MAX, LIST_ANSWER_MAX, OBJECT_ANSWER_MAX, PARTS_ANSWER_MAX,
    RefusedAnswers, SMALL_ANSWER_MAX, UPLOADS_ANSWER_MAX,
};
pub use checksum::StoredSha256;
pub use class::RequestClass;
pub use cleanup::Cleanups;
pub use copy::{CopyAnswer, CopyConditions, CopySource};
pub use credentials::{AwsEnv, CredentialSource, Credentials, CredentialsError};
pub use cut_put::CutPuts;
pub use endpoint::Addressing;
pub use health::EndpointState;
pub use multipart::{
    MAX_PART_BYTES, MAX_PARTS, MIN_PART_BYTES, PART_BYTES, SINGLE_PUT_MAX, part_size, part_size_of,
};
pub use parts::{OpenUpload, PartsPage, StoredPart, UploadsPage};
pub use slots::{
    CONNECTIONS_PER_ENDPOINT, ConnectionCounts, Connections, NoConnection, REQUESTS_WAITING,
};
pub use streamed::{ObjectBody, ObjectRead, PutChecksums};
pub use tagged::{ObjectHead, PutAnswer, StampedObject, StampedPage};
pub use timed::{OpTimes, Outcome, REQUEST_BOUNDS, RequestOp};
pub use tuning::{READ_RETRIES, S3Tuning};

use std::fmt;
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use bytes::{Bytes, BytesMut};
use md5::Md5;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE};
use reqwest::{Method, Response, StatusCode};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::types::Token;
use crate::{
    BodyStream, ByteRange, Capabilities, ContentBoundPut, KeyPrefix, ListPage, ListToken,
    ObjectKey, ObjectStore, ObjectStoreError, PageSize,
};
use credentials::{Live, system_clock};
use endpoint::{Target, system_roots, target_of, tls_config};
use health::{FIRST_ASIDE, Health};
use sigv4::{EMPTY_SHA256, Utc};
use streamed::{check_partial, too_long};

/// How long [`S3Store::wait_answering`] waits between attempts.
pub const WAIT_RETRY: Duration = Duration::from_millis(250);

/// Whether a failed read may be sent again: it failed in transport and not by running
/// out of time (a store that is `request_timeout` slow stays slow, and a resend would
/// multiply the wait of a read that cannot succeed). A read whose endpoint stalled is sent to
/// another endpoint before it gets here, when the stalled one was set aside
/// ([`Conn::failing_over`]).
///
/// Two timeouts are not that. After the request went out, the kernel giving up on a
/// dead connection (`ETIMEDOUT`) says nothing of the store, and a fresh connection may
/// well answer; reqwest's `is_timeout` is true for it, as it is for any `io::Error` of
/// kind `TimedOut` in the cause chain, so that chain is searched. Before the request
/// went out (`is_connect`) every timeout stays refused: the client's connect limit also
/// ends as such an `io::Error`, and a store that does not answer a connect in time is
/// slow or down, not a dead connection. So are [`Stalled`] and the per-request limit
/// this module sets on the client, which put no such `io::Error` in the chain. A request
/// that got no connection ([`NoConnection`]: the store's queue was full, or its wait ran out)
/// is not sent again either: a resend would wait in the same queue.
fn is_retryable(e: &ObjectStoreError) -> bool {
    match e {
        ObjectStoreError::Transport(cause) => {
            if cause.is::<Stalled>() || cause.is::<NoConnection>() {
                return false;
            }
            match cause.downcast_ref::<reqwest::Error>() {
                Some(r) if r.is_connect() => !r.is_timeout(),
                Some(r) => os_timed_out(r) || !r.is_timeout(),
                None => true,
            }
        }
        _ => false,
    }
}

/// Whether an `io::Error` of kind `TimedOut` (the kernel's `ETIMEDOUT` on a dead
/// connection) is anywhere in the causes of `e`.
fn os_timed_out(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut source = e.source();
    while let Some(err) = source {
        if err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut)
        {
            return true;
        }
        source = err.source();
    }
    false
}

/// A read that got no byte from the store for `request_timeout`: no answer, or a body
/// that stopped arriving.
#[derive(Debug)]
struct Stalled;

impl fmt::Display for Stalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("operation timed out: no byte arrived within the request timeout")
    }
}

impl std::error::Error for Stalled {}

/// Where and how to reach one bucket.
#[derive(Clone, Debug)]
pub struct S3Config {
    /// `http://host[:port]` or `https://host[:port]`, with no path: for AWS S3,
    /// `https://s3.<region>.amazonaws.com`.
    pub endpoint: String,
    /// The signing region, the region of the credential scope of every request (MinIO and
    /// RustFS accept `us-east-1` unless configured; AWS S3 wants the bucket's region).
    pub region: String,
    /// The bucket this store addresses.
    pub bucket: String,
    /// How a request names the bucket: by default virtual-hosted style for an AWS S3 endpoint
    /// and path style for any other ([`Addressing::Auto`]).
    pub addressing: Addressing,
    /// PEM certificates an `https` endpoint's certificate may be issued by, besides the
    /// system's: the CA of a private store. `None` trusts the system's alone.
    pub ca_pem: Option<Vec<u8>>,
    /// The credentials requests are signed with: a key pair, or a source of AWS credentials
    /// ([`Credentials::from_source`]).
    pub credentials: Credentials,
    /// What the bucket supports, as the operator declares it; the conformance suite
    /// checks the declaration. `object_lock` needs a bucket created with Object Lock.
    pub capabilities: Capabilities,
    /// Limit on opening a connection.
    pub connect_timeout: Duration,
    /// Limit on a whole request, body included, for a request with no body or a small
    /// one. A ranged read is limited differently: it may take as long as it needs while
    /// bytes keep arriving, and fails when the answer, or the next piece of the body,
    /// takes longer than this to arrive.
    pub request_timeout: Duration,
    /// The slowest rate, in bytes a second, at which a request body may reach the
    /// store: a request with a body may take `request_timeout` plus the body's length
    /// at this rate. `None` gives every request `request_timeout` however large its
    /// body. A store shared with other tenants can take minutes over one large PUT; a
    /// flat limit cuts it however steadily it progresses. Reads do not use this rate:
    /// they are limited by progress (see `request_timeout`), which needs no length.
    pub min_body_rate: Option<NonZeroU64>,
}

/// Why an [`S3Config`] was refused.
#[derive(Debug, thiserror::Error)]
pub enum S3ConfigError {
    /// The endpoint is not `http://host[:port]` or `https://host[:port]`, or cannot be
    /// addressed as [`S3Config::addressing`] says.
    #[error("endpoint {endpoint:?}: {why}")]
    Endpoint {
        /// The refused endpoint.
        endpoint: String,
        /// What is wrong with it.
        why: &'static str,
    },
    /// The bucket name is not a valid S3 bucket name.
    #[error(
        "bucket name {0:?} must be 3 to 63 of a-z 0-9 . - and start and end with a letter or digit"
    )]
    Bucket(String),
    /// [`S3Config::ca_pem`] is not PEM.
    #[error("ca_pem: not PEM certificates")]
    CaPem(#[source] rustls::pki_types::pem::Error),
    /// [`S3Config::ca_pem`] holds no certificate.
    #[error("ca_pem: it holds no certificate")]
    CaPemEmpty,
    /// A certificate of [`S3Config::ca_pem`] cannot be read as a certificate to trust.
    #[error("ca_pem: a certificate that cannot be read")]
    CaCertificate(#[source] rustls::Error),
    /// The TLS client could not be set up.
    #[error("setting up TLS")]
    Tls(#[source] rustls::Error),
    /// The HTTP client could not be built.
    #[error("building the HTTP client")]
    Client(#[source] reqwest::Error),
    /// [`S3Store::new_sharing`] was given endpoints that are not those of the connections shared.
    #[error("the endpoints are not those of the connections shared")]
    SharedConnections,
}

/// One S3 bucket.
pub struct S3Store {
    /// Shared with the tasks of the work after failed writes (the look after a PUT that got
    /// no answer, the abort of a multipart upload, a pass over the failed aborts), which run
    /// after their write has ended; the `Cleaner` in it holds it only weakly.
    conn: Arc<Conn>,
}

/// What every request to the bucket needs: the client, the addresses, the signing key.
struct Conn {
    /// One client for all the endpoints; it keeps a connection pool for each `host:port`.
    client: reqwest::Client,
    /// The endpoints, at least one. Each request goes to the next of those in turn (`health.rs`).
    targets: Vec<Target>,
    /// Which of `targets` are in turn, and which are set aside; shared with their probes.
    health: Arc<Health>,
    bucket: String,
    region: String,
    credentials: Live,
    capabilities: Capabilities,
    request_timeout: Duration,
    min_body_rate: Option<NonZeroU64>,
    tuning: S3Tuning,
    /// The sessions of a directory bucket of S3 Express One Zone, `None` for any other bucket
    /// (`express.rs`).
    express: Option<express::Sessions>,
    /// The time of each request sent, by its operation (`timed.rs`).
    times: timed::Times,
    /// What the looks after PUTs that got no answer did (`cut_put.rs`).
    cut: cut_put::CutCounts,
    /// The caps of the answers read whole, and the answers refused for size (`answer.rs`).
    answers: answer::Answers,
    /// The work after failed writes, in tasks of its own (`cleanup.rs`).
    cleaner: cleanup::Cleaner,
    /// The places of the connections to each endpoint, and the queue of the requests waiting for
    /// one (`slots.rs`); shared with the stores of [`S3Store::new_sharing`].
    connections: slots::Connections,
}

impl fmt::Debug for S3Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Store")
            .field("base", &self.conn.targets[0].base.as_str())
            .field(
                "also",
                &self.conn.targets[1..]
                    .iter()
                    .map(|t| t.base.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("bucket", &self.conn.bucket)
            .field("capabilities", &self.conn.capabilities)
            .finish_non_exhaustive()
    }
}

impl S3Store {
    /// A store for `config.bucket`. Does no network I/O; with an `https` endpoint it reads the
    /// system's CA certificates.
    pub fn new(config: S3Config) -> Result<Self, S3ConfigError> {
        Self::new_tuned(config, S3Tuning::default())
    }

    /// A store for `config.bucket` with the idle-connection and read-retry settings `tuning`
    /// gives. Does no network I/O; with an `https` endpoint it reads the system's CA
    /// certificates.
    pub fn new_tuned(config: S3Config, tuning: S3Tuning) -> Result<Self, S3ConfigError> {
        Self::new_rotating(config, tuning, &[])
    }

    /// As [`S3Store::new_tuned`], reaching the bucket through `config.endpoint` and then the
    /// endpoints of `also`, in that order: each request goes to the next endpoint in turn, and
    /// is signed for the `Host` it goes to. All of them must be the same store. An endpoint
    /// given twice is refused. With an empty `also` this is [`S3Store::new_tuned`].
    ///
    /// An endpoint that stalled (no answer within `request_timeout`) or refused a connection is
    /// set aside: the requests skip it for 2 s, doubling with each failure after that up to
    /// 30 s, until a probe of it on a task of its own is answered. The last endpoint in turn is
    /// never set aside. [`S3Store::endpoints`] says which are aside.
    pub fn new_rotating(
        config: S3Config,
        tuning: S3Tuning,
        also: &[String],
    ) -> Result<Self, S3ConfigError> {
        Self::build(config, tuning, also, None, |builder| builder, system_roots)
    }

    /// As [`S3Store::new_rotating`], with the connections of `shared` (another store's,
    /// [`S3Store::connections`]) in place of pools of its own: the requests of both stores to an
    /// endpoint take their places from one pool and wait in one queue, so the stores together keep
    /// to [`S3Tuning::connections_per_endpoint`] in use (each keeps its own idle ones). The sizes
    /// of `shared` hold, not those of `tuning`. The endpoints must be those of `shared`, in the
    /// same order.
    ///
    /// # Errors
    /// As [`S3Store::new_rotating`], and [`S3ConfigError::SharedConnections`] for endpoints that
    /// are not those of `shared`.
    pub fn new_sharing(
        config: S3Config,
        tuning: S3Tuning,
        also: &[String],
        shared: &Connections,
    ) -> Result<Self, S3ConfigError> {
        let given = std::iter::once(&config.endpoint).chain(also);
        if !given.map(String::as_str).eq(shared.endpoints()) {
            return Err(S3ConfigError::SharedConnections);
        }
        Self::build(
            config,
            tuning,
            also,
            Some(shared.clone()),
            |builder| builder,
            system_roots,
        )
    }

    /// The connections of the store, for another store of the same endpoints to share
    /// ([`S3Store::new_sharing`]).
    #[must_use]
    pub fn connections(&self) -> Connections {
        self.conn.connections.clone()
    }

    /// What the connections of the store (and of those sharing them) are doing now: the requests
    /// that hold a connection of each endpoint, those waiting for one, and those refused because
    /// the queue was full (`slots.rs`).
    #[must_use]
    pub fn connection_counts(&self) -> ConnectionCounts {
        self.conn.connections.counts()
    }

    /// As [`S3Store::new_rotating`], with `client` given the client builder to change before it
    /// is built (the loopback service's tests resolve a host name to it), and `roots` the reader
    /// of the system's CA certificates, called only when an endpoint is `https`.
    fn build(
        config: S3Config,
        tuning: S3Tuning,
        also: &[String],
        shared: Option<Connections>,
        client: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
        roots: impl FnOnce() -> Vec<rustls::pki_types::CertificateDer<'static>>,
    ) -> Result<Self, S3ConfigError> {
        if !valid_bucket(&config.bucket) {
            return Err(S3ConfigError::Bucket(config.bucket));
        }
        let mut targets: Vec<Target> = Vec::with_capacity(1 + also.len());
        for endpoint in std::iter::once(&config.endpoint).chain(also) {
            let target = target_of(endpoint, &config.bucket, config.addressing)?;
            if targets.iter().any(|t| t.host == target.host) {
                return Err(S3ConfigError::Endpoint {
                    endpoint: endpoint.clone(),
                    why: "given twice",
                });
            }
            targets.push(target);
        }
        // A source of credentials may be STS, over https.
        let system = if config.credentials.renews() || targets.iter().any(Target::is_tls) {
            roots()
        } else {
            Vec::new()
        };
        let tls = tls_config(config.ca_pem.as_deref(), system)?;
        let connections = shared.unwrap_or_else(|| {
            let endpoints = targets.iter().map(|t| t.endpoint.clone()).collect();
            Connections::new(
                endpoints,
                tuning.connections_per_endpoint,
                tuning.requests_waiting,
            )
        });
        let (connect, idle) = (config.connect_timeout, tuning.pool_idle_timeout);
        let builder = client_builder(connect, idle, tls.clone())
            .pool_max_idle_per_host(connections.per_endpoint());
        let client = client(builder).build().map_err(S3ConfigError::Client)?;
        // The credential endpoints have a client of their own, which no proxy of the
        // environment is used for: the container and instance metadata endpoints are on the
        // host or its link, where a proxy cannot reach. It follows no redirect: an endpoint is
        // asked only at the address its variable names and the checks allow, and a redirect is
        // an answer that is not 200.
        let http = || {
            let client = client_builder(connect, idle, tls)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build();
            Ok(credentials::Http {
                client: client.map_err(S3ConfigError::Client)?,
                timeout: config.request_timeout,
            })
        };
        let credentials = Live::new(&config.credentials, http, &config.region, system_clock())?;
        // A seed of the process's own: the clients of one store do not draw the same times aside.
        let seed = RandomState::new().hash_one(targets.len());
        let probe_hold = config.request_timeout.saturating_add(FIRST_ASIDE);
        let health = Arc::new(Health::new(targets.len(), seed, probe_hold));
        let directory = express::is_directory_bucket(&config.bucket);
        let conn = |weak: &std::sync::Weak<Conn>| Conn {
            client,
            targets,
            health,
            bucket: config.bucket,
            region: config.region,
            credentials,
            capabilities: config.capabilities,
            request_timeout: config.request_timeout,
            min_body_rate: config.min_body_rate,
            tuning,
            express: directory.then(|| express::Sessions::new(weak.clone(), system_clock())),
            times: timed::Times::default(),
            cut: cut_put::CutCounts::default(),
            answers: answer::Answers::new(),
            cleaner: cleanup::Cleaner::new(weak.clone()),
            connections,
        };
        Ok(Self {
            conn: Arc::new_cyclic(conn),
        })
    }
}

/// A client builder with the given limits and idle pool timeout, speaking TLS as `tls` says.
/// `request_timeout` is not a client-wide limit: that would bound the whole of a long read. Each
/// request sets its own (`Conn::send`, `Conn::send_read`).
fn client_builder(
    connect_timeout: Duration,
    pool_idle_timeout: Duration,
    tls: rustls::ClientConfig,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .pool_idle_timeout(pool_idle_timeout)
        .tls_backend_preconfigured(tls)
}

/// A send that failed, and whether it did so before the store could have seen the request.
pub(super) struct Failed {
    pub(super) error: ObjectStoreError,
    /// The request certainly never reached a store, so sending it again cannot land it twice.
    pub(super) unsent: bool,
    /// No byte of an answer came within the limit of the request: the endpoint stalled.
    pub(super) stalled: bool,
}

/// The failure `e` of a send.
///
/// The request is sent again only for an error of the connector (`is_connect`): the connection
/// to the endpoint was refused, had no route, could not resolve, or did not come up in
/// `connect_timeout`. hyper-util's client reports that kind only for an error of the connector's
/// `connect` call, which runs before the request is handed to a connection, so not one byte of
/// the request, its head or its body, was written. Every other error leaves that open and is
/// not sent again here: a timeout of the whole request, a reset or an end of the connection
/// after the request was handed over, and "connection closed before message completed", which
/// hyper also gives when the request was written to a connection the store had already half
/// closed or died on while it read. The client cannot tell that from a store that did the work
/// and died before it answered, and a resend of a conditional PUT that landed would break the
/// protocol of the markers. (hyper-util's own client already sends again a request that hyper
/// returns unwritten on a pooled connection that turned out closed.)
///
/// A timeout of the request's own limit, after the connection was made, is a stall of the
/// endpoint ([`Failed::stalled`]); the kernel giving up on a dead connection (`ETIMEDOUT`) is not:
/// it says nothing of the endpoint.
pub(super) fn failed(e: reqwest::Error) -> Failed {
    Failed {
        unsent: e.is_connect(),
        stalled: !e.is_connect() && e.is_timeout() && !os_timed_out(&e),
        error: transport(e),
    }
}

impl Conn {
    /// The limit on a whole request with a `body_len`-byte body.
    fn timeout_for(&self, body_len: usize) -> Duration {
        let Some(rate) = self.min_body_rate else {
            return self.request_timeout;
        };
        let nanos = (body_len as u128).saturating_mul(1_000_000_000) / u128::from(rate.get());
        self.request_timeout.saturating_add(Duration::from_nanos(
            u64::try_from(nanos).unwrap_or(u64::MAX),
        ))
    }

    /// Signs and sends one request, limited as a whole to [`Conn::timeout_for`] its
    /// body. `key` of `None` addresses the bucket. A send that never reached a store, or a GET or
    /// HEAD that stalled, is made again to the next endpoint (see [`Conn::failing_over`]); the
    /// body is held as `Bytes`, so every send has all of it, and each is signed again for the
    /// `Host` it goes to.
    async fn send(
        &self,
        method: Method,
        key: Option<&ObjectKey>,
        query: &[(&str, String)],
        headers: Vec<(&'static str, String)>,
        body: Bytes,
    ) -> Result<Response, ObjectStoreError> {
        // PERF: hashing a 128 MiB segment takes a fraction of a second on this task's
        // thread; move it off the runtime if upload latency shows it.
        let payload = if body.is_empty() {
            EMPTY_SHA256.to_owned()
        } else {
            hex::encode(Sha256::digest(&body))
        };
        let timeout = self.timeout_for(body.len());
        let idempotent = matches!(method, Method::GET | Method::HEAD);
        let op = RequestOp::of(&method, key, query);
        self.failing_over(op, idempotent, |keys, target| {
            let req = self
                .signed_payload(
                    &keys,
                    target,
                    method.clone(),
                    key,
                    query,
                    headers.clone(),
                    &payload,
                )
                .timeout(timeout);
            // The client sends no `Content-Length` for a body of no bytes, and S3 answers a PUT
            // without one 411, so a PUT of no bytes states it; other requests of no body are sent
            // without one.
            let req = if !body.is_empty() {
                req.body(body.clone())
            } else if method == Method::PUT {
                req.header(CONTENT_LENGTH, 0)
            } else {
                req
            };
            async move { req.send().await.map_err(failed) }
        })
        .await
    }

    /// Signs and sends a GET with no whole-request limit: the answer's headers must
    /// arrive within `request_timeout`; the body is then read with [`Conn::within`] a
    /// piece at a time. `sent` is called each time the GET is handed to a connection, once it
    /// holds a place of the pool and before it is signed: once, or again for each send to the
    /// next endpoint.
    async fn send_read(
        &self,
        key: &ObjectKey,
        headers: Vec<(&'static str, String)>,
        sent: &(dyn Fn() + Sync),
    ) -> Result<Response, ObjectStoreError> {
        let resp = self
            .failing_over(RequestOp::Get, true, |keys, target| {
                sent();
                let req = self.signed_payload(
                    &keys,
                    target,
                    Method::GET,
                    Some(key),
                    &[],
                    headers.clone(),
                    EMPTY_SHA256,
                );
                async move {
                    match self.within(req.send()).await {
                        Ok(sent) => sent.map_err(failed),
                        Err(stalled) => Err(Failed {
                            error: stalled,
                            unsent: false,
                            stalled: true,
                        }),
                    }
                }
            })
            .await?;
        #[cfg(test)]
        read_limit_tests::took_head();
        Ok(resp)
    }

    /// Runs `step`, failing as a stalled read if it takes longer than `request_timeout`.
    async fn within<T>(&self, step: impl Future<Output = T>) -> Result<T, ObjectStoreError> {
        tokio::time::timeout(self.request_timeout, step)
            .await
            .map_err(|_| ObjectStoreError::Transport(Arc::new(Stalled)))
    }

    /// The body of a 2xx answer that may be at most `limit` bytes, read a piece at a time: it
    /// may take as long as it needs while a piece arrives within `request_timeout` of the one
    /// before. An answer whose `Content-Length` is past `limit` fails before any of its body is
    /// read, and a body that goes past `limit` (one with no length, or one that lies about it)
    /// fails at the piece that takes it there, with the rest unread.
    async fn read_body_within(
        &self,
        mut resp: Response,
        limit: u64,
    ) -> Result<Bytes, ObjectStoreError> {
        if resp.content_length().is_some_and(|length| length > limit) {
            return Err(too_long(limit));
        }
        let mut body = BytesMut::new();
        while let Some(piece) = self.within(resp.chunk()).await?.map_err(transport)? {
            #[cfg(test)]
            read_limit_tests::took_body(piece.len());
            if body.len() as u64 + piece.len() as u64 > limit {
                return Err(too_long(limit));
            }
            body.extend_from_slice(&piece);
        }
        Ok(body.freeze())
    }
}

impl S3Store {
    /// Creates the bucket, with Object Lock if the store claims it. Succeeds if this
    /// key pair already owns the bucket. For setup and tests; the store's users never call it.
    pub async fn create_bucket(&self) -> Result<(), ObjectStoreError> {
        let mut headers = Vec::new();
        if self.conn.capabilities.object_lock {
            headers.push(("x-amz-bucket-object-lock-enabled", "true".to_owned()));
        }
        let resp = self
            .conn
            .send(Method::PUT, None, &[], headers, Bytes::new())
            .await?;
        match resp.status() {
            StatusCode::OK => Ok(()),
            _ => match failure(resp).await {
                ObjectStoreError::Service { code, .. } if code == "BucketAlreadyOwnedByYou" => {
                    Ok(())
                }
                e => Err(e),
            },
        }
    }

    /// Waits, for at most `within`, until the service answers an HTTP request. Any
    /// answer counts, whatever its status: a running S3 service answers this unsigned
    /// `GET /` with an error such as 403. Only a request that fails to complete (refused,
    /// reset, timed out) is retried, every [`WAIT_RETRY`]. On the deadline it returns
    /// the last attempt's error. The deadline is read on tokio's clock, so a test that
    /// pauses it decides when it comes. For setup and tests, to wait for a store that
    /// is starting; the store's users never call it.
    pub async fn wait_answering(&self, within: Duration) -> Result<(), ObjectStoreError> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self
                .conn
                .client
                .get(self.conn.targets[0].base.clone())
                .timeout(left)
                .send()
                .await
            {
                Ok(_) => return Ok(()),
                Err(e) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(transport(e));
                    }
                    tokio::time::sleep(left.min(WAIT_RETRY)).await;
                }
            }
        }
    }
}

/// One ranged read, sent once.
impl S3Store {
    async fn get_range_once(
        &self,
        key: &ObjectKey,
        range: ByteRange,
    ) -> Result<Bytes, ObjectStoreError> {
        let header = format!("bytes={}-{}", range.offset(), range.last());
        let resp = self.conn.send_read(key, vec![("range", header)], &|| {});
        let resp = resp.await?;
        match resp.status() {
            StatusCode::PARTIAL_CONTENT => {}
            StatusCode::OK => {
                return Err(ObjectStoreError::Protocol(format!(
                    "ranged read of {key} {range:?} answered 200: the store ignored Range"
                )));
            }
            StatusCode::NOT_FOUND => return Err(ObjectStoreError::NotFound(key.clone())),
            StatusCode::RANGE_NOT_SATISFIABLE => {
                return Err(ObjectStoreError::InvalidRange {
                    key: key.clone(),
                    range,
                });
            }
            _ => return Err(self.conn.within(failure(resp)).await?),
        }
        let content_range = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = self.conn.read_body_within(resp, range.size()).await?;
        check_partial(content_range.as_deref(), range, body.len())
            .map_err(|why| ObjectStoreError::Protocol(format!("ranged read of {key}: {why}")))?;
        Ok(body)
    }
}

impl ObjectStore for S3Store {
    fn capabilities(&self) -> Capabilities {
        self.conn.capabilities
    }

    async fn put_new(
        &self,
        key: &ObjectKey,
        body: Bytes,
        retain_until: Option<SystemTime>,
    ) -> Result<(), ObjectStoreError> {
        let mut headers = Vec::new();
        if self.conn.capabilities.conditional_put {
            headers.push(("if-none-match", "*".to_owned()));
        }
        if let Some(until) = retain_until {
            if !self.conn.capabilities.object_lock {
                return Err(ObjectStoreError::Unsupported("Object Lock retention"));
            }
            headers.push(("x-amz-object-lock-mode", "COMPLIANCE".to_owned()));
            headers.push((
                "x-amz-object-lock-retain-until-date",
                Utc::of(until, true).iso8601(),
            ));
            // S3 requires a body checksum on a PUT that sets retention.
            headers.push((
                "content-md5",
                base64::engine::general_purpose::STANDARD.encode(Md5::digest(&body)),
            ));
        }
        let resp = self
            .conn
            .send(Method::PUT, Some(key), &[], headers, body)
            .await?;
        match resp.status() {
            StatusCode::OK => Ok(()),
            StatusCode::PRECONDITION_FAILED if self.conn.capabilities.conditional_put => {
                Err(ObjectStoreError::AlreadyExists(key.clone()))
            }
            _ => Err(failure(resp).await),
        }
    }

    /// One streamed PUT for a body of at most [`S3Tuning::single_put_max`] bytes (create-only
    /// where the store claims it); a multipart upload for a larger one, aborted on any failure.
    async fn put_stream(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
    ) -> Result<(), ObjectStoreError> {
        if self.sends_whole(len) {
            let sent = self.put_whole(key, len, body, self.create_only()).await;
            return sent.map(drop);
        }
        multipart::put(
            &self.conn,
            key,
            len,
            body,
            multipart::Rule::Create,
            (None, None),
        )
        .await
        .map(drop)
    }

    /// One HEAD judges the key; then a create-only write, a replacement of a damaged object on
    /// its entity tag, or nothing, each write naming the digest (see `bound.rs`).
    async fn put_stream_content_bound(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        sha256: [u8; 32],
    ) -> Result<ContentBoundPut, ObjectStoreError> {
        self.put_content_bound(key, len, body, &sha256).await
    }

    async fn get_range(
        &self,
        key: &ObjectKey,
        range: ByteRange,
    ) -> Result<Bytes, ObjectStoreError> {
        let mut wait = self.conn.tuning.read_retry_wait;
        for _ in 0..self.conn.tuning.read_retries {
            match self.get_range_once(key, range).await {
                Err(e) if is_retryable(&e) => {
                    tracing::debug!(%key, error = %e, "ranged read failed in transport; sending it again");
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                answer => return answer,
            }
        }
        self.get_range_once(key, range).await
    }

    /// A HEAD: the `Content-Length` of the object, or `None` for a 404.
    async fn len(&self, key: &ObjectKey) -> Result<Option<u64>, ObjectStoreError> {
        match self.head(key).await {
            Ok(head) => Ok(Some(head.size)),
            Err(ObjectStoreError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn delete(&self, key: &ObjectKey) -> Result<(), ObjectStoreError> {
        let mut query = Vec::new();
        if self.conn.capabilities.object_lock {
            // A bucket with Object Lock is versioned: a plain DELETE would succeed by
            // adding a delete marker and keep the bytes. Delete the current version
            // itself, which the store refuses while it is retained.
            let head = self
                .conn
                .send(Method::HEAD, Some(key), &[], Vec::new(), Bytes::new())
                .await?;
            match head.status() {
                StatusCode::OK => {}
                StatusCode::NOT_FOUND => return Ok(()),
                _ => return Err(failure(head).await),
            }
            if let Some(v) = head
                .headers()
                .get("x-amz-version-id")
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty() && *v != "null")
            {
                query.push(("versionId", v.to_owned()));
            }
        }
        let resp = self
            .conn
            .send(Method::DELETE, Some(key), &query, Vec::new(), Bytes::new())
            .await?;
        match resp.status() {
            StatusCode::NO_CONTENT | StatusCode::OK | StatusCode::NOT_FOUND => Ok(()),
            _ => Err(failure(resp).await),
        }
    }

    async fn list(
        &self,
        prefix: &KeyPrefix,
        after: Option<&ListToken>,
        max_keys: PageSize,
    ) -> Result<ListPage, ObjectStoreError> {
        let body = self.list_body(prefix, after, max_keys).await?;
        xml::list_page(&body)
    }
}

impl S3Store {
    /// The body of the answer to one ListObjectsV2 request.
    async fn list_body(
        &self,
        prefix: &KeyPrefix,
        after: Option<&ListToken>,
        max_keys: PageSize,
    ) -> Result<Bytes, ObjectStoreError> {
        let mut query = vec![
            ("list-type", "2".to_owned()),
            ("prefix", prefix.as_str().to_owned()),
            ("max-keys", max_keys.get().to_string()),
        ];
        match after.map(|t| &t.0) {
            Some(Token::Continue(t)) => query.push(("continuation-token", t.clone())),
            Some(Token::After(key) | Token::Kept { after: key, .. }) => {
                query.push(("start-after", key.as_str().to_owned()))
            }
            None => {}
        }
        let resp = self
            .conn
            .send(Method::GET, None, &query, Vec::new(), Bytes::new())
            .await?;
        if resp.status() != StatusCode::OK {
            return Err(failure(resp).await);
        }
        self.conn.read_answer(resp, AnswerKind::List).await
    }
}

/// A transport failure, without the request URL: the text reaches REAPI clients (a CAS
/// `Unavailable` status), and the URL names the store's address, bucket and key. The
/// kind and causes ("operation timed out", "connection reset") stay.
fn transport(e: reqwest::Error) -> ObjectStoreError {
    ObjectStoreError::Transport(std::sync::Arc::new(e.without_url()))
}

/// The error a non-success answer carries, made from at most [`ERROR_BODY_MAX`] bytes of its body.
async fn failure(resp: Response) -> ObjectStoreError {
    let status = resp.status().as_u16();
    let body = answer::error_body(resp).await;
    let (code, message) = xml::error_code_message(&body);
    ObjectStoreError::Service {
        status,
        code,
        message,
    }
}

fn valid_bucket(b: &str) -> bool {
    let edge_ok = |c: Option<char>| c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    (3..=63).contains(&b.len())
        && b.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
        && edge_ok(b.chars().next())
        && edge_ok(b.chars().last())
}

#[cfg(test)]
mod tests;
