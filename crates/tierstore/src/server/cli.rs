//! The arguments and the start-up of the `tierstore` binary.
//!
//! One process runs three things over the same pair of tiers: a [`Proxy`](crate::Proxy) with the given id,
//! the S3 front of that proxy ([`Server`](super::Server)), and an [`EntryReconciler`](crate::EntryReconciler), which works only while it
//! holds the lease in the hot tier, so that any number of these processes may run over the same
//! tiers. With `hot_store.lock_file` it works only while the process also holds an exclusive lock on
//! that file (see [`Gate`](super::cli_reconcile::Gate)): a second process over the same node, started beside the first,
//! serves at once and reconciles when the first has exited. The data path is described by one
//! TOML file given with `--config` (see [`config`](super::config) for the format); the only
//! flags are those of one run ([`Args`]). A flag that used to hold a setting of the file is
//! refused with status 2 and the key that replaces it. The process reads no environment
//! variable, and the secret access key is read from a file, not from the command line or the
//! config file. The file is read into the [`Cli`] settings.
//!
//! The tiers are `memory`, `dir:<path>` and `s3:<bucket>`. A memory tier keeps nothing when the
//! process stops, and its objects carry the time zero. A directory tier keeps its objects, and
//! the multipart uploads in progress, in a directory of the local file system (see
//! [`DirBackend`](crate::DirBackend)), so that they outlive a restart; the directory is made if
//! it does not exist. A tier `s3:<bucket>` is a bucket of an S3-compatible store (see
//! [`S3Backend`]), which the keys of the tier say how to reach, in the table of the tier: `hot_store.endpoint` or `cold_store.endpoint` (`http://host[:port]` or `https://host[:port]`, whose certificate is verified against the system's CA certificates; an AWS S3 endpoint takes the bucket in the host name, any other in the path), or `endpoints` in place of it (a list whose addresses the requests go to in turn),
//! `hot_store.region` or `cold_store.region` (the signing region, `us-east-1` if not given), and
//! `hot_store.credentials_file` or `cold_store.credentials_file` (a file only its owner may
//! read, in the form of `server.access_key_file` below; a secret in the config file would be
//! readable by more users), or in its place a `credential_source` that takes AWS credentials as
//! the AWS SDKs find them (`credential_profile` with it; see `config_tier`). The two tiers have a table of their own, so they may be two stores. These
//! keys are refused for a tier that is not an S3 bucket, since they would do nothing. A request
//! to an S3 tier is bounded by `server.s3_request_timeout`. Both tiers must do multipart uploads,
//! which all three kinds do, and the proxy passes them to the tier that holds the upload.
//!
//! The clients of the S3 front sign with one of its access keys. `server.access_key_file` is the full
//! key, which may do everything the front serves; `server.read_only_key_files` is an array of key-file paths, each a key that may only read objects and list the bucket (see the
//! [`server`](super) docs), such as the key of the daemons that read blobs. The id of a key is
//! what a request names it by, so the ids must all differ. The file of every key and credential
//! key holds the id and the secret either as JSON, `{"access_key_id": "...",
//! "secret_access_key": "..."}` (tierstore also refuses any other
//! field and an empty value), or as two lines, the id and then the secret; it is JSON when its
//! first byte that is not white space is `{`. Only its owner may read the file (mode 0600 or
//! 0400), and no message of the process names a secret.
//!
//! An `oci` interface adds a fourth thing: a read-only OCI distribution front (see
//! [`oci`](super::oci)), served from the same proxy, so that podman pulls an image by digest from
//! the tiers; with `params.require_auth` it asks each client for an access key (HTTP Basic), and
//! plain HTTP off loopback is then refused. With `params.tls_cert_file` and `params.tls_key_file` it is HTTPS (the certificate must carry an
//! IP subjectAltName for the address and be valid now, and the key file must not be readable by
//! every user; the start checks). With neither it is plain HTTP, at any address; off loopback
//! the start prints one warning line on stderr, and a certificate is advised. One of the two
//! params without the other, and a certificate, key or prefix that cannot work, exit with status
//! 2; a file that cannot be read
//! with status 1. The start line gets ` oci-listen=<address> (http)` or ` (https)`.
//! The start line ends with ` commit=<the commit the binary was built from>`.
//!
//! The `s3` interfaces and the `oci` interfaces may each be given more than once (`port` is one
//! address, `addresses` a list; see [`config`](super::config)): a socket is bound for each
//! address, an IPv6 one for IPv6 only (see
//! [`listen`](super::listen)), and one server and one drain serve them
//! all. An address given twice is refused with status 2, and a start that cannot bind every address
//! is refused with status 1. The start line names every address, separated by commas.
//!
//! On SIGTERM or SIGINT the process drains (see the [`server`](super) docs): `/readyz` says 503,
//! it serves for `--drain-lb-wait`, stops accepting and closes idle connections, waits for the
//! requests in flight, the answers it is sending and the connections it closes for at most
//! `--drain-deadline`, gives the reconciler's lease up and
//! exits with status 0. A start that fails exits with status 1, or with 3 for a cache file system
//! that fails its check, or with 4 when the `dir` hot tier is held by another instance (see
//! `instance_lock.rs`). Arguments that are not valid exit
//! with status 2: those the parser refuses, a flag that went, two keys that have one id, and a
//! config file that is refused.
//!
//! A start that has a hand-off socket first takes its turn (`handoff/turn.rs`): of two starts at
//! the same time one waits until the other has bound its control socket, and then takes the
//! sockets over. A `dir` hot tier is locked for the life of the process, so that a second
//! instance over it is refused.
//!
//! tierstore does not test or probe the tiers it is given, but for one check of an `s3:<bucket>`
//! hot tier whose `conditional_delete` is `true` (`start_probe`): no other probe key is written
//! and no other check of what a store answers is made. It opens the proxy and binds the address.
//! Opening the proxy reads and writes the hot tier's own state (the node's registration and its
//! journal), so a hot tier that cannot be reached fails the start with status 1 (`opening the
//! proxy: ...`); the cold tier is first asked by the first request that needs it. What a store must do is stated in the
//! operations guide ("What tierstore requires of a store"), and is not verified.
//! `cold_store.skip_checks` and `server.backend_check_wait`, which belonged to the start-up
//! self-test the earlier releases ran, are still accepted in a file and ignored, with one warning
//! each on stderr (see `deprecated.rs`), so that a file that sets them starts.
//!
//! A file of the cache-node shape (`[local_cache]` and `[cold_store]` and no `[hot_store]`) is a
//! different start: a read cache in front of one upstream, with none of the above (no proxy, no
//! reconciler). `cache_cli.rs` has its start and its check of the cache directory; the exit
//! statuses are the same, and a file system under the cache that fails its check is status 3.

use std::ffi::OsString;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;

use crate::{
    Backend, Clock, DirBackend, MemoryBackend, ProxyConfig, ReconcilerConfig, SystemClock,
};

use super::ServerConfig;
use super::build_info::{CAPABILITIES, COMMIT, RELEASE_VERSION, VERSION, capabilities_text};
use super::cache_cli::next_image::{exec_next, handed_offer};
use super::cache_cli::serve_cache_until_signalled;
use super::cli_heartbeat::HeartbeatFlags;
pub(super) use super::cli_oci::{DEFAULT_OCI_PREFIX, oci_setup, oci_setup_of};
pub use super::cli_serve::{Addresses, HandingError, run, run_handing, run_serving};
pub(crate) use super::cli_text::parse_duration;
pub(super) use super::cli_text::{COMMANDS_HELP, probe_run_id};
use super::combined_cli::serve_combined_until_signalled;
use super::config::{Settings, keys_for_flags};
use super::config_entry::EntryTuning;
use super::config_interface::UpstreamTable;
use super::config_io::IoTuning;
use super::config_reconcile::ReconcileTuning;
use super::config_tier::SourceSetting;
use super::config_tuning::{HotTuning, S3Client};
use super::deprecated;
#[cfg(test)]
use super::front::read_key;
use super::front::{InvalidFlags, S3Tls, server_config};
use super::handoff::Handoff;
use super::instance_lock::{InstanceLockError, before_opening};
use super::launch::{Launch, Refused, resolve};
use super::listen::joined;
use super::local_cache::large::stack as read_path;
use super::local_cache::{LocalTierFailure, SystemDisk};
use super::lock::check_lock_path;
use super::oci::{self, OciAuth, OciLimits, OciMetrics, OciPrefix, Upstream};

#[path = "cli_s3.rs"]
mod s3_tier;
pub(super) use s3_tier::S3Flags;
pub(super) use s3_tier::s3_backend;
use s3_tier::s3_tier;

/// A start-up error, for the operator.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub(super) const DEFAULT_MAX_REQUEST_BYTES: u64 = 256 << 20;

/// The streamed bodies taken at once: 32 of them hold at most 32 x (16 MiB + a few pieces).
pub(super) const DEFAULT_MAX_CONCURRENT_PUTS: u32 = 32;

/// The keys of one DeleteObjects call deleted at once (`server.delete_concurrency`'s default).
pub(super) const DEFAULT_DELETE_CONCURRENCY: u32 = 16;

/// How long a put that finds all the slots taken waits with none freed before it is answered 503
/// (`server.put_permit_wait`'s default, `15s`).
pub(super) const DEFAULT_PUT_PERMIT_WAIT: Duration = Duration::from_secs(15);

/// The longest line of an `aws-chunked` body that is read whole (`server.aws_chunked_max_line_bytes`'s
/// default): the header of a chunk with its signature is under 100 bytes.
pub(super) const DEFAULT_AWS_CHUNKED_MAX_LINE_BYTES: u64 = 1024;

/// The least average rate of a body, in bytes a second.
pub(super) const DEFAULT_PUT_MIN_BYTES_PER_SEC: u64 = 1024;

/// The signing region of an S3 tier whose region is not given.
pub(super) const DEFAULT_REGION: &str = "us-east-1";

/// The flags of a start of the tierstore node, an S3 server in front of a small, fast store and a
/// large, cheap one. Everything that describes the data path is in the file `--config` names; a
/// flag that used to hold a setting of it is refused with the key that replaces it.
#[derive(Clone, Debug, PartialEq, Parser)]
#[command(name = "tierstore", version = RELEASE_VERSION, after_help = COMMANDS_HELP)]
pub struct Args {
    /// The configuration file: a TOML file that holds the interfaces, the tiers, the key files
    /// and the limits (`docs/configuration.md` lists every key). A start without it is refused
    /// with status 2.
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// With `--config`: loads and checks the file as a start does (the file, and the key files it
    /// names) and exits with status 0 and no output, or prints the refusal and exits with status
    /// 2. Nothing is bound, opened or asked of the network. Without `--config` it is a usage
    /// error. The host updater's hook runs it before an update; it is not in `--help`, as an
    /// operator writes the file and enables the service.
    #[arg(long, hide = true)]
    pub check_config: bool,
    /// Prints the capabilities of this build, one to a line, and exits with status 0 without
    /// starting anything. It needs no other flag and is refused with any (status 2). A host
    /// updater asks it of a release before it hands over to it.
    // Never read: `main` finds the flag in the raw arguments before they are parsed. The field is
    // here so that the parser and the docs checks know the flag; it is not in `--help`.
    #[arg(long, hide = true)]
    pub capabilities: bool,
    /// Kept for the units and scripts of the releases before: the same as `server.drain_lb_wait`
    /// of the file, which is where it is set now. A start that gets both the flag and the key is
    /// refused with status 2. A number and `ms`, `s`, `m` or `h`.
    #[arg(long, hide = true, value_parser = parse_duration)]
    pub drain_lb_wait: Option<Duration>,
    /// Kept for the units and scripts of the releases before: the same as `server.drain_deadline`
    /// of the file. Given with the key it is refused, as `--drain-lb-wait` is.
    #[arg(long, hide = true, value_parser = parse_duration)]
    pub drain_deadline: Option<Duration>,
    /// Given by a cache node of a Mac to its next image on SIGUSR2, not by an operator: its offer
    /// is on descriptor 0, the one value taken (`server::next_image`; another shape is status 2).
    #[arg(long, hide = true, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=0))]
    pub handed: Option<u8>,
}

/// The settings of a storage node, made of its configuration file (see
/// [`Cli::from_config_text`]): the tiers, the proxy, the reconciler, the S3 front and the OCI
/// front.
///
/// It serves one bucket to the clients that sign with its full access key or with one of its
/// read-only keys, writes new objects to the hot tier, copies them to the cold tier in the
/// background, and frees the hot tier when it fills.
#[derive(Clone, Debug, PartialEq)]
pub struct Cli {
    /// The addresses the S3 API, `/healthz`, `/readyz` and `/usagez` are served on: those of the
    /// `s3` interfaces (for instance `0.0.0.0:P` and `[::]:P`, which a firewall
    /// redirect to the port needs): one server and one drain serve
    /// them all. An address that is given twice is refused.
    pub listen: Vec<SocketAddr>,
    /// The id of this proxy, which names its registration in the hot tier and the entries it
    /// holds. Give each process over the same tiers one of its own.
    pub proxy_id: String,
    /// The certificate and key that make the S3 front serve HTTPS (`server.tls_cert_file` and
    /// `server.tls_key_file`).
    pub tls: S3Tls,
    /// The slot port this instance runs as, 1 to 65535: the private port of one of the two slots
    /// of a hand-over, which the slot unit passes as `server.slot %i`. It is the `slot` label of
    /// `tierstore_build_info` on `/metricz`, by which the update hook's probe through the public
    /// port knows which instance answered. It binds nothing (an `s3` interface does); without it the
    /// gauge has no such label.
    pub slot: Option<u16>,
    /// The SHA-256 of the file the settings were read from ([`build_info::config_sha256`]), which
    /// `/metricz` shows as `tierstore_config_info`; none for settings not read from a file.
    ///
    /// [`build_info::config_sha256`]: super::build_info::config_sha256
    pub config_sha256: Option<String>,
    /// The hot tier: `memory` (its objects are lost when the process stops), `dir:<path>` (a
    /// directory, made if it does not exist) or `s3:<bucket>` (a bucket of an S3-compatible
    /// store, which needs `hot_store.endpoint`, and `hot_store.credentials_file` or a
    /// `hot_store.credential_source`).
    pub hot: String,
    /// The tier of the markers of the hot store (the marks bucket, `hot_store.marks_bucket`), in
    /// the form of `hot`: `s3:<bucket>` with the endpoint, region and credentials of the hot tier
    /// (`<hot bucket>-marks` unless the key names another), `dir:<hot path>-marks` beside the hot
    /// directory, or `memory` for a hot tier that is.
    pub hot_marks: String,
    /// The cold tier: `memory`, `dir:<path>` or `s3:<bucket>` (which needs `cold_store.endpoint`
    /// and `cold_store.credentials_file` or a `cold_store.credential_source`). Multipart uploads go straight to it, part by part, so it
    /// must do them; all three kinds do.
    pub cold: String,
    /// The endpoint of the hot tier when it is `s3:<bucket>`: `http(s)://host[:port]`, no path.
    pub hot_endpoint: Option<String>,
    /// The endpoints after `hot_endpoint` when `hot_store.endpoints` lists several: each request
    /// goes to the next of all of them in turn.
    pub hot_more_endpoints: Vec<String>,
    /// The region in the credential scope of the requests to the hot tier when it is
    /// `s3:<bucket>`; `us-east-1` if not given.
    pub hot_region: Option<String>,
    /// The file that holds the access key of the hot tier when it is `s3:<bucket>`: JSON,
    /// `{"access_key_id": "...", "secret_access_key": "..."}`, or the access key id on the first
    /// line and the secret access key on the second. Only its owner may read it (mode 0600).
    pub hot_credentials_file: Option<PathBuf>,
    /// Where the credentials of the hot tier come from when not from `hot_credentials_file`
    /// (`hot_store.credential_source`, `hot_store.credential_profile`).
    pub hot_credential_source: Option<SourceSetting>,
    /// The endpoint of the cold tier when it is `s3:<bucket>`: `http(s)://host[:port]`, no path.
    pub cold_endpoint: Option<String>,
    /// The endpoints after `cold_endpoint` when `cold_store.endpoints` lists several.
    pub cold_more_endpoints: Vec<String>,
    /// The region in the credential scope of the requests to the cold tier when it is
    /// `s3:<bucket>`; `us-east-1` if not given.
    pub cold_region: Option<String>,
    /// The file that holds the access key of the cold tier when it is `s3:<bucket>`, in the
    /// form of `hot_store.credentials_file`. Only its owner may read it (mode 0600).
    pub cold_credentials_file: Option<PathBuf>,
    /// As `hot_credential_source`, for the cold tier (`cold_store.credential_source`).
    pub cold_credential_source: Option<SourceSetting>,
    /// Whether the hot tier's conditional delete (a delete only if the content tag is the one
    /// read) is sent as a DELETE with `If-Match` (`hot_store.conditional_delete`). For an
    /// `s3` tier the default is `false` (a read of the tag, then a plain DELETE: right on every
    /// store, with a window for a replacement between the two); `true` is for a store that
    /// enforces `If-Match` on a DELETE, as Amazon S3 does. `memory` and `dir` tiers delete
    /// conditionally as one atomic step: their default is `true`, and `false` is refused.
    pub hot_conditional_delete: Option<bool>,
    /// As `hot_conditional_delete`, for the cold tier (`cold_store.conditional_delete`).
    pub cold_conditional_delete: Option<bool>,
    /// The limit on a request to an `s3:<bucket>` tier: a number and `ms`, `s`, `m` or `h`. A
    /// request with a small body, or none, may take this long in all; a ranged read may take
    /// longer while bytes keep arriving; a write may take this long plus the time its body
    /// takes at 1 MiB a second; and the part of a multipart upload, which is as slow as the
    /// client that sends it, is cut only if it makes no progress for this long. The completion
    /// of a multipart upload has a small body, so it may take this long in all, and a store may
    /// take minutes to put a large object together: set this longer than the longest.
    pub s3_request_timeout: Duration,
    /// The connect timeout, body rate, idle-connection timeout and read retries of the client of
    /// an S3 tier (the `server.s3_*` keys other than `s3_request_timeout`).
    pub s3_client: S3Client,
    /// The counts, rounds and sizes of the proxy and the reconciler that `[hot_store]` sets.
    pub hot_tuning: HotTuning,
    /// The sockets, the pauses and the piece queue that `[server]` tunes.
    pub io_tuning: IoTuning,
    /// The waits, delays and limits of the entry protocol that `[hot_store]` sets.
    pub entry_tuning: EntryTuning,
    /// The bytes the hot tier is meant to hold; the water marks are shares of it.
    pub hot_bytes: u64,
    /// The percent of `hot_store.budget` above which the oldest copied objects are evicted from the
    /// hot tier.
    pub high_water: u8,
    /// The percent of `hot_store.budget` down to which the eviction goes on.
    pub low_water: u8,
    /// The percent of `hot_store.budget` above which a read of a cold object does not copy
    /// it back into the hot tier.
    pub critical: u8,
    /// The name of the bucket served.
    pub bucket: String,
    /// The region in the credential scope of a request's signature.
    pub region: String,
    /// The file that holds the full access key, which may do everything the server serves:
    /// JSON, `{"access_key_id": "...", "secret_access_key": "..."}` (both fields and no other),
    /// or the access key id on the first line and the secret access key on the second. Only its
    /// owner may read it (mode 0600).
    pub access_key_file: PathBuf,
    /// A file that holds a read-only access key, in the form of `server.access_key_file`: a key that
    /// may get and head objects, list the bucket and head the bucket, and is refused every
    /// write, delete and multipart call with 403 `AccessDenied`. Give the flag once for each
    /// such key (the daemons' key, say); the ids of all keys must differ, or the start is
    /// refused with status 2. Only its owner may read it (mode 0600).
    pub read_only_key_file: Vec<PathBuf>,
    /// A file that holds a presigning key and its ceiling, JSON of `access_key_id`,
    /// `secret_access_key` and `ceiling` (`prefix`, `max_expires_secs`, `max_object_bytes`; all
    /// required, so a key without a ceiling is refused at start): the key may sign presigned PUT
    /// URLs for one object each under the prefix, and nothing else; a request signed with it in
    /// the header is refused. Give the flag once for each such key; all key ids must differ. Only
    /// its owner may read it (mode 0600).
    pub presign_key_file: Vec<PathBuf>,
    /// A file that holds a GC key, JSON of exactly `access_key_id`, `secret_access_key` and
    /// `prefix` (ending in `/`): a scoped key with a list, a delete and an abort right on the
    /// prefix, that lists (ListObjectsV2 and ListMultipartUploads, each with a prefix inside its
    /// own), heads, deletes and aborts uploads there and does nothing else; it is refused on a
    /// presigned URL. List each such key once; all key ids must differ. Only its owner may read
    /// it (mode 0600).
    pub gc_key_file: Vec<PathBuf>,
    /// A file that holds a scoped key, JSON of exactly `access_key_id`, `secret_access_key`,
    /// `read_prefixes`, `write_prefixes` and `delete_prefixes` (lists of prefixes, each ending in
    /// `/`; all five required, the lists may be empty but not all three): a header-signed key that
    /// gets, heads and lists under its read prefixes, creates objects and multipart uploads under
    /// its write prefixes (create-only: no `If-Match`, no copy; it aborts uploads there) and deletes objects under its
    /// delete prefixes; it also signs presigned GET URLs for objects under its read prefixes. List
    /// each such key once; all key ids must differ. Only its owner may read it (mode 0600).
    pub scoped_key_file: Vec<PathBuf>,
    /// The longest `X-Amz-Expires` that a presigned URL may have, whatever the ceiling of its key
    /// says: a number and `ms`, `s`, `m` or `h`.
    pub presign_max_expires: Duration,
    /// Deprecated and ignored: the read grant was removed (use a presigned GET URL). The key
    /// `server.grant_key_files` is accepted and its files are not read, so that a file that sets it
    /// still starts; stderr says it is ignored.
    pub grant_key_file: Vec<PathBuf>,
    /// Deprecated, and ignored, like `server.grant_key_files`: `server.grant_max_lifetime`.
    pub grant_max_lifetime: Option<Duration>,
    /// How long, after the drain began, the server goes on serving everything, so that the
    /// 503 of `/readyz` is seen: a number and `ms`, `s`, `m` or `h`.
    pub drain_lb_wait: Duration,
    /// How long the drain waits for requests in flight, for the answers being sent, and for the
    /// connections it closes, once the settle is over.
    pub drain_deadline: Duration,
    /// The most objects the reconciler copies to the cold tier at once.
    pub copy_parallel: u32,
    /// How long the reconciler's lease lasts without a renewal.
    pub lease_ttl: Duration,
    /// The idle wait, lease timing, listing page and process waits of the reconciler's loop that
    /// `[hot_store]` sets.
    pub reconcile_tuning: ReconcileTuning,
    /// The heartbeat of the proxy: `hot_store.heartbeat`, `hot_store.departure` and
    /// `hot_store.deadline_margin`.
    pub heartbeat: HeartbeatFlags,
    /// The lock file of this node: an absolute path on a local file system, in a directory that
    /// nothing removes (not under `/run`), the same for every process of one node. The reconciler
    /// works only while this process holds an exclusive lock on the file; a process that finds
    /// it held serves reads and writes through its own proxy and tries the lock again every
    /// second. Without it the reconciler works as soon as the process starts.
    pub lock_file: Option<PathBuf>,
    /// The hand-off of the listening sockets (`server.handoff_socket` and `server.handoff_wait`):
    /// with one, [`run_serving`] takes the sockets of the instance that answers on the control
    /// socket, or binds its own where none answers, and then offers them there itself. `None`, the
    /// default, binds and makes no control socket.
    pub handoff: Option<Handoff>,
    /// How old the usage the reconciler publishes may be before `/usagez` says 503 with the
    /// reason (`/readyz` does not look at it): a number and `ms`, `s`, `m` or `h`, longer than
    /// `hot_store.lease_ttl`, so that a reconciler that takes over the lease does not show. A usage that
    /// is older than 30 seconds is ignored by the puts as if the hot tier were not full, so a
    /// reconciler that has stopped would otherwise show nowhere; the puts are not refused. A
    /// process that has run this long without any usage is judged the same way.
    pub usage_stale_after: Duration,
    /// The longest body of a request, in bytes: the longest object, and the longest part of a
    /// multipart upload. An upper bound on the length of what is streamed, not a bound on
    /// memory: the body of a put or of a part is passed on to the tiers as it arrives and is
    /// never held whole. A presigning key with a larger `max_object_bytes` is held to this too: the smaller of the two
    /// applies, so raise this with the key's cap. A body over it is refused with 413 and nothing is stored; a request
    /// that says in its `Content-Length` that its body is longer is refused before any byte of
    /// it is read.
    pub max_request_bytes: u64,
    /// The most request bodies taken at once: put bodies and upload parts, and the bodies read
    /// whole (at most 8 MiB each, which take their slot at their first byte). One more waits for a
    /// slot, shared fairly between the clients that wait, and is answered 503 `SlowDown` with
    /// `Retry-After: 1` once `server.put_permit_wait` passes with no slot freed; a put body is not
    /// read, while it waits or after. A body in flight holds a
    /// few pieces of at most the size the connection delivers (tens of KiB), and an S3 tier up to
    /// 16 MiB more, so 32 bodies hold about half a GiB at most, with S3 tiers, and a few MiB with
    /// directory tiers.
    pub max_concurrent_puts: u32,
    /// The domains of virtual-hosted-style addressing (`server.domains`): a request whose `Host`
    /// is `<bucket>.<domain>` for one of them reads the bucket from the host and takes the whole
    /// path as the key, as S3 does. A host under none of them (an IP address, the bare domain, a
    /// load balancer's name), and every request when the list is empty (the default), is
    /// path-style, `/<bucket>/<key>`. Lower case is kept; an entry is a domain name, not a URL. The
    /// names must resolve to the server (a wildcard record) and, behind TLS, the certificate must
    /// cover `*.<domain>`.
    pub domains: Vec<String>,
    /// The most keys of one DeleteObjects call (`POST /<bucket>?delete`, up to 1000 keys) that are
    /// deleted at once, each by the same path as a single DeleteObject. The call as a whole is not
    /// limited by this, only how many of its deletes run together, so that one call cannot take
    /// every connection of the tiers' stores; raise it for a store that deletes fast, lower it for
    /// one that throttles. At least 1.
    pub delete_concurrency: u32,
    /// How long a request body that arrives when `server.max_concurrent_puts` bodies are already
    /// being taken waits with no slot freed: a number and `ms`, `s`, `m` or `h`. While slots are
    /// freed the body waits for its turn; once this long passes with none freed (counted from
    /// when it began to wait or from the last slot freed, whichever is later), it is answered 503
    /// `SlowDown` with `Retry-After: 1`. The request's body is not read while it waits, so a slow
    /// tier makes clients queue here instead of retrying at once. 0 answers 503 at once.
    pub put_permit_wait: Duration,
    /// The least average rate, in bytes a second, at which a request body may come in, counted
    /// over the time the server spends waiting for the client to send the next piece, once that
    /// time has passed `server.put_rate_grace`. Time the server spends not waiting for the client (a
    /// tier that is slow to answer or to take the body) is not counted. A slower body is
    /// answered 400 `RequestTimeout`, nothing of it is stored and the upload it began at an S3
    /// tier is aborted. It ends senders that send a byte inside every idle timeout. 0 turns
    /// it off.
    pub put_min_bytes_per_sec: u64,
    /// How much time spent waiting for the client a body is let to go before
    /// `server.put_min_bytes_per_sec` is held to it: a number and `ms`, `s`, `m` or `h`.
    pub put_rate_grace: Duration,
    /// How long a request body may go without a byte arriving, and how long a client may go
    /// without taking a byte of an answer, before the request ends: a number and `ms`, `s`,
    /// `m` or `h`. A body that arrives slowly but steadily is not cut by this timeout, however long
    /// the whole takes (`server.put_min_bytes_per_sec` sets the slowest rate it is let to have). A request whose body stalls is answered 400 `RequestTimeout` and its connection
    /// is closed; a connection whose client stops reading an answer is closed. Both are
    /// logged on stderr, and a drain waits no longer than this for a stalled client.
    pub body_idle_timeout: Duration,
    /// The longest line of an `aws-chunked` request body that the server holds to read it: the
    /// header of a chunk (its size and its signature) and a line of the trailer. The data of a
    /// chunk is passed on as it arrives and is not a line, so no chunk is too long. A body with
    /// a longer line is refused with 400 `InvalidRequest`. The headers of a chunk are under 100
    /// bytes, and the trailer of an SDK is one checksum, so the default leaves a wide margin.
    pub aws_chunked_max_line_bytes: u64,
    /// The fewest bytes a secret access key may have, whichever kind of key it is (full,
    /// read-only, presigning, GC or scoped): a server whose key file holds a shorter
    /// secret does not start.
    pub min_secret_bytes: u32,
    /// Deprecated and ignored: tierstore no longer tests its tiers at start-up
    /// (`cold_store.skip_checks`). Accepted with any text, which is not used, so that a file that
    /// sets it still starts; stderr says it is ignored.
    pub skip_backend_check: Vec<String>,
    /// Deprecated and ignored, like `cold_store.skip_checks`: `server.backend_check_wait`, a
    /// number and `ms`, `s`, `m` or `h`, as it always was (a value that is not a duration is still
    /// refused); the value is not used.
    pub backend_check_wait: Option<Duration>,
    /// Serves a read-only OCI distribution front at this address, from the same tiers (see the
    /// [`oci`](super::oci) docs): `GET` and `HEAD` of `/v2/`, of `/v2/<name>/manifests/<digest>`
    /// and of `/v2/<name>/blobs/<digest>`, so that podman and other registry clients pull an
    /// image by digest. Anonymous unless `params.require_auth` is true. Objects are read at
    /// `<params.prefix>blobs/sha256/<hex>`. With `params.tls_cert_file` and `params.tls_key_file` it is
    /// HTTPS, and clients dial an IP address, so the certificate must carry an IP subjectAltName
    /// for this address (any IP, if it is unspecified), which the start checks. With neither it
    /// is plain HTTP, served at any address: on loopback (127/8 or `::1`) a node's own engine
    /// pulls from its own store and the traffic never leaves the host; off loopback the start
    /// prints one warning line, since a plain connection can be read and changed on its path,
    /// and the certificate and key are advised. The addresses of every `oci` interface, as
    /// for the `s3` interfaces; the certificate must name each of them. Empty: no such listener is
    /// opened.
    pub oci_listen: Vec<SocketAddr>,
    /// The certificate chain (PEM) of an `oci` interface, leaf first, issued by the CA the clients
    /// trust. Read once at start: a new certificate takes a restart. Given with
    /// `params.tls_key_file` or not at all.
    pub oci_tls_cert: Option<PathBuf>,
    /// The private key (PEM) of `params.tls_cert_file`. A file any user can read (a mode with the
    /// "other" bits set) is refused at start; a group may read it.
    pub oci_tls_key: Option<PathBuf>,
    /// The prefix of the keys the OCI front reads, ending in `/` (`oci/` if not given): an
    /// object is at `<prefix>blobs/sha256/<64 lowercase hex digits>`. A prefix inside
    /// `_journal/` or `_tiering/` is refused at start (exit 2).
    pub oci_prefix: Option<String>,
    /// The most connections the OCI front has open at once (64 if not given); the others wait
    /// in the kernel's backlog. Memory is bounded by connections times the buffer a connection
    /// holds (up to 4 MiB: a blob chunk or a manifest), so the default is about 256 MiB at worst.
    pub oci_max_connections: Option<u32>,
    /// The longest an OCI connection lives (1h if not given): a number and `ms`, `s`, `m` or
    /// `h`. A request being answered when it ends is finished first. The time a client has to
    /// send a request, and the time it may leave an answer unread, are those of the S3 front's
    /// timeouts (a minute, and `server.body_idle_timeout`).
    pub oci_connection_lifetime: Option<Duration>,
    /// `params.require_auth`: asks each client of the OCI front for an access key of this server (HTTP Basic: the id
    /// as the user name, the secret as the password), and answers 401 without one. A key that
    /// reads (the read-only key, the full key, a scoped key with a read prefix over the front's
    /// objects) may pull, and one that writes (the full key, a scoped key with such a write
    /// prefix) may push. Off by default: the front is anonymous. Needs TLS, or loopback only.
    pub oci_require_auth: bool,
    /// The most bytes of a stored chunk that the end of an OCI push reads in one call (1048576,
    /// 1 MiB, if not given; at least 1), so that a chunk of any size is held a piece at a time.
    pub oci_stage_read: Option<u64>,
    /// `params.max_manifest_bytes`: the largest manifest the OCI front stores, serves or pulls
    /// (4194304, 4 MiB, if not given; at least 1).
    pub oci_max_manifest_bytes: Option<u64>,
    /// `params.read_chunk_bytes`: the most bytes the OCI front asks of the store at once when it
    /// serves a blob (4194304, 4 MiB, if not given; at least 1).
    pub oci_read_chunk_bytes: Option<u64>,
    /// `params.echo_bytes`: the longest piece of a request that an OCI error repeats (256 if not
    /// given; at least 1).
    pub oci_echo_bytes: Option<u64>,
    /// `params.upstream`: the registry the OCI front pulls a missing object from.
    pub(super) oci_upstream: Option<UpstreamTable>,
}

/// The share of a budget that a percent is.
fn share(percent: u8) -> f64 {
    f64::from(percent) / 100.0
}

/// What the settings make.
pub(super) struct Built {
    pub(super) server: ServerConfig,
    pub(super) proxy: ProxyConfig,
    pub(super) reconciler: ReconcilerConfig,
    pub(super) entry: EntryTuning,
    pub(super) hot: Arc<dyn Backend>,
    pub(super) cold: Arc<dyn Backend>,
    /// The marks bucket of the hot store and its name (the bucket of an `s3` tier, `memory` for a
    /// memory tier), if the node has one: the leader works the markers under the format
    /// `active-marks` that names it.
    pub(super) marks: Option<(String, Arc<dyn Backend>)>,
    pub(super) oci: Option<OciSetup>,
}

/// The OCI front, as far as the flags and files go: the proxy it reads is not open yet.
pub(super) struct OciSetup {
    /// The addresses, which are at least one.
    pub(super) listen: Vec<SocketAddr>,
    /// `None` serves plain HTTP.
    pub(super) acceptor: Option<tokio_rustls::TlsAcceptor>,
    pub(super) prefix: OciPrefix,
    pub(super) metrics: Arc<OciMetrics>,
    pub(super) limits: OciLimits,
    /// The keys the front asks of a client, with `params.require_auth`; `None` serves anonymously.
    pub(super) auth: Option<OciAuth>,
    /// The most bytes of a stored chunk read in one call at the end of a push.
    pub(super) stage_read: u64,
    /// The manifest limit, the blob read chunk and the error echo length.
    pub(super) sizes: oci::OciSizes,
    /// The registry a missing manifest or blob is pulled from; `None` pulls nothing.
    pub(super) upstream: Option<Upstream>,
}

impl Cli {
    /// Where the hot tier is, for the heartbeat's log lines: the endpoints of an S3 tier, joined
    /// by a comma, and for any other tier its `--hot` value.
    pub(super) fn hot_where(&self) -> String {
        match self.hot_endpoint.as_deref() {
            Some(first) => std::iter::once(first)
                .chain(self.hot_more_endpoints.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(","),
            None => self.hot.clone(),
        }
    }

    /// The flags of the hot tier that are for an S3 bucket.
    fn hot_s3(&self) -> S3Flags<'_> {
        S3Flags {
            endpoint: self.hot_endpoint.as_deref(),
            more_endpoints: &self.hot_more_endpoints,
            region: self.hot_region.as_deref(),
            credentials: self.hot_credentials_file.as_deref(),
            source: self.hot_credential_source.as_ref(),
            conditional_delete: self.hot_conditional_delete,
        }
    }

    /// The flags of the cold tier that are for an S3 bucket.
    fn cold_s3(&self) -> S3Flags<'_> {
        S3Flags {
            endpoint: self.cold_endpoint.as_deref(),
            more_endpoints: &self.cold_more_endpoints,
            region: self.cold_region.as_deref(),
            credentials: self.cold_credentials_file.as_deref(),
            source: self.cold_credential_source.as_ref(),
            conditional_delete: self.cold_conditional_delete,
        }
    }
}

/// The tier a flag names, with the flags that go with it: a bucket of an S3-compatible store,
/// or one of the kinds that `tier` opens, which have no use for those flags.
pub(super) fn open_tier(
    flag: &str,
    spec: &str,
    s3: &S3Flags<'_>,
    timeout: Duration,
    client: &S3Client,
) -> Result<Arc<dyn Backend>, String> {
    match spec.strip_prefix("s3:") {
        Some(bucket) => s3_tier(flag, spec, bucket, s3, (timeout, client)),
        None if s3.given() => {
            let why = "its endpoint, region and credentials flags are for an `s3:<bucket>` tier";
            Err(format!("{flag} {spec:?}: {why}"))
        }
        None => tier_tuned(flag, spec, client),
    }
}

/// The second handle on the hot store, for its marks bucket: the tier `cli.hot_marks` names, with
/// the endpoint, region and credentials of the hot tier. The proxy calls it only while the format
/// object says `active-marks` and records [`marks_name`]. A bucket
/// of an S3 store is reached when it is first used, so this asks the store nothing; a `dir` hot
/// tier has none yet (`None`): opening its directory beside the hot one makes it, and a unit with
/// `ProtectSystem=strict` and the hot directory alone in `ReadWritePaths=` could not, so the
/// release that uses it opens it.
///
/// # Errors
/// As [`open_tier`], for the form that is not a `dir`.
pub(super) fn open_marks(cli: &Cli, timeout: Duration) -> Result<Option<Arc<dyn Backend>>, String> {
    if cli.hot_marks.starts_with("dir:") {
        return Ok(None);
    }
    let spec = &cli.hot_marks;
    let marks = open_tier("--hot", spec, &cli.hot_s3(), timeout, &cli.s3_client)?;
    Ok(Some(marks))
}

/// The name the format record gives the marks bucket that `spec` (`cli.hot_marks`) opens: the bucket
/// of `s3:<bucket>`, and `memory` for a memory tier's. A `dir` tier has no handle yet, so no name.
pub(super) fn marks_name(spec: &str) -> Option<String> {
    let bucket = spec.strip_prefix("s3:");
    bucket
        .or_else(|| (spec == "memory").then_some(spec))
        .map(str::to_owned)
}

/// Refuses `false` as the conditional-delete setting of a `memory` or `dir:<path>` tier, which
/// delete conditionally in one atomic step: flags that cannot go together (exit status 2).
///
/// # Errors
/// [`InvalidFlags`] naming the flag, when `setting` is `Some(false)` for such a tier.
pub(super) fn check_conditional_delete(
    flag: &str,
    spec: &str,
    setting: Option<bool>,
) -> Result<(), InvalidFlags> {
    let atomic = spec == "memory" || spec.starts_with("dir:");
    if setting == Some(false) && atomic {
        let why = "conditional-delete false is only for an `s3:<bucket>` tier: a `memory` or \
                   `dir:<path>` tier deletes conditionally in one atomic step";
        return Err(InvalidFlags(format!("{flag} {spec:?}: {flag}-{why}")));
    }
    Ok(())
}

/// The tier a flag names, of the kinds that need no flags besides the tier's own.
#[cfg(test)]
fn tier(flag: &str, spec: &str) -> Result<Arc<dyn Backend>, String> {
    tier_tuned(flag, spec, &S3Client::default())
}

/// [`tier`], a `dir:<path>` tier with the chunk sizes `client` gives.
fn tier_tuned(flag: &str, spec: &str, client: &S3Client) -> Result<Arc<dyn Backend>, String> {
    match (spec, spec.strip_prefix("dir:")) {
        ("memory", _) => Ok(Arc::new(MemoryBackend::new())),
        (_, Some(path)) => match dir_tier(path, client) {
            Ok(dir) => Ok(Arc::new(dir)),
            Err(why) => Err(format!("{flag} {spec:?}: {why}")),
        },
        _ => {
            let why = "only `memory`, `dir:<path>` and `s3:<bucket>` are tiers";
            Err(format!("{flag} {spec:?}: {why}"))
        }
    }
}

/// The directory tier at `path`, with the chunk sizes `client` gives.
///
/// # Errors
/// The directory cannot be opened.
pub(super) fn dir_tier(path: &str, client: &S3Client) -> Result<DirBackend, Error> {
    let dir = DirBackend::open(path)?;
    Ok(dir.with_chunks(client.dir_copy_chunk, client.dir_read_chunk))
}

/// Checks the flags that depend on each other, and makes the settings they stand for.
/// The name the reconciler of a process takes in the lease and in the entries it holds: not the
/// proxy's own id, so that a delete that finds an entry held by the lease holder never takes a
/// client put of the same process for a copy.
pub(super) fn reconciler_name(proxy_id: &str) -> String {
    format!("{proxy_id}/reconciler")
}

/// Refuses settings of a storage node that do not fit together whatever the disk and the stores
/// say: the water marks out of order, a usage staleness not longer than the lease, a zero
/// request timeout, and heartbeat values out of their relations. A start and `--check-config`
/// both run it, so both refuse such a file with exit status 2.
///
/// # Errors
/// [`InvalidFlags`] naming the flag.
pub(super) fn relations(cli: &Cli) -> Result<(), InvalidFlags> {
    let refused = |why: &str| Err(InvalidFlags(why.to_owned()));
    if cli.low_water >= cli.high_water {
        return refused("--low-water must be below --high-water");
    }
    if cli.high_water > cli.critical {
        return refused("--high-water must not be above --critical");
    }
    if cli.usage_stale_after <= cli.lease_ttl {
        return refused("--usage-stale-after must be longer than --lease-ttl");
    }
    if cli.s3_request_timeout.is_zero() {
        return refused("--s3-request-timeout must be longer than zero");
    }
    cli.heartbeat.check().map_err(InvalidFlags)
}

pub(super) fn build(cli: &Cli) -> Result<Built, Error> {
    relations(cli)?;
    if let Some(path) = &cli.lock_file {
        check_lock_path(path).map_err(|why| format!("--lock-file {path:?} {why}"))?;
    }
    deprecated::warn(&cli.skip_backend_check, cli.backend_check_wait);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut server = server_config(&cli.front(), Arc::clone(&clock), true)?;
    server.usage_stale_after = cli.usage_stale_after;
    let timeout = cli.s3_request_timeout;
    check_conditional_delete("--hot", &cli.hot, cli.hot_conditional_delete)?;
    check_conditional_delete("--cold", &cli.cold, cli.cold_conditional_delete)?;
    let hot = open_tier("--hot", &cli.hot, &cli.hot_s3(), timeout, &cli.s3_client)?;
    let cold = open_tier("--cold", &cli.cold, &cli.cold_s3(), timeout, &cli.s3_client)?;
    let marks = open_marks(cli, timeout)?;
    let mut proxy = ProxyConfig::new(&cli.proxy_id, cli.hot_bytes, Arc::clone(&clock));
    proxy.marks.clone_from(&marks);
    proxy.marks_name = marks_name(&cli.hot_marks);
    proxy.hot_endpoint = cli.hot_where();
    proxy.critical = share(cli.critical);
    let tuning = &cli.hot_tuning;
    proxy.usage_refresh = tuning.usage_refresh;
    proxy.upload_listing_calls = tuning.upload_listing_calls;
    let mut reconciler =
        ReconcilerConfig::new(&reconciler_name(&cli.proxy_id), cli.hot_bytes, clock);
    reconciler.high_water = share(cli.high_water);
    reconciler.low_water = share(cli.low_water);
    reconciler.parallel = cli.copy_parallel as usize;
    cli.reconcile_tuning.apply(&mut reconciler);
    reconciler.lease_ttl = cli.lease_ttl;
    reconciler.compare_range = tuning.compare_range;
    reconciler.abandoned_upload_after = tuning.abandoned_upload_after;
    cli.heartbeat.apply(&mut proxy);
    cli.entry_tuning.apply_proxy(&mut proxy);
    let oci = oci_setup(cli, &server, true)?;
    server.oci_metrics = oci.as_ref().map(|setup| Arc::clone(&setup.metrics));
    Ok(Built {
        server,
        proxy,
        reconciler,
        entry: cli.entry_tuning,
        hot,
        cold,
        marks: marks
            .zip(marks_name(&cli.hot_marks))
            .map(|(store, name)| (name, store)),
        oci,
    })
}

/// Resolves on SIGTERM or SIGINT. The handlers are in place when this returns.
pub(super) fn signals() -> std::io::Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    })
}

async fn serve_until_signalled(cli: Cli) -> Result<(), Error> {
    let stop = signals()?;
    let announce = |bound: Addresses| {
        let mut line = format!("tierstore {VERSION} listen={}", joined(&bound.s3_all));
        if bound.oci.is_some() {
            let mode = bound.oci_mode.unwrap_or_default().as_str();
            line.push_str(&format!(" oci-listen={} ({mode})", joined(&bound.oci_all)));
        }
        super::build_info::stderr_log::answer(&format!("{line} commit={COMMIT}\n"));
        super::config_load::content::say_default_note();
        // The fronts serve: the unit (`Type=notify`) is ready, and a unit ordered after it starts.
        #[cfg(target_os = "linux")]
        super::treefs::tell_ready();
    };
    run_serving(&cli, stop, announce).await?;
    Ok(())
}

fn blocking<T>(start: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    let runtime = super::runtime::serving(crate::blocking::slots())?;
    runtime.block_on(start)
}

/// `--capabilities`: the capabilities of this build, one to a line, on stdout and status 0 (see
/// [`CAPABILITIES`]); or, when `args` (the program name first) hold anything else, the first of
/// it named on stderr and status 2, with nothing on stdout.
fn capabilities(args: &[OsString]) -> ExitCode {
    match args.iter().skip(1).find(|arg| *arg != "--capabilities") {
        Some(other) => {
            let other = other.to_string_lossy();
            tracing::error!("tierstore: --capabilities takes no other flag, got {other}");
            ExitCode::from(2)
        }
        None => {
            super::build_info::stderr_log::answer(&capabilities_text(CAPABILITIES));
            ExitCode::SUCCESS
        }
    }
}

/// The command line of the binary as clap describes it, for a reference made from it: the flags
/// of a start ([`Args`]), then each verb that clap parses (`format-epoch`, `entries`, `attachments`
/// and `gc`), each with the program name it is parsed under as its bin name
/// (`Command::get_bin_name`). The verbs read by hand (`update-hook`, `config-hook` and `fs`) are
/// not among them.
#[must_use]
pub fn commands() -> Vec<clap::Command> {
    let start = <Args as clap::CommandFactory>::command().bin_name("tierstore");
    std::iter::once(start)
        .chain(super::verbs::commands())
        .collect()
}

/// The binary: flags in, exit status out.
#[must_use]
pub fn main(args: Vec<OsString>) -> ExitCode {
    // Before anything can say something: the operator messages go through `tracing`.
    super::build_info::stderr_log::install();
    // The verbs (the host updater's hook, the operator's `format-epoch` and `entries`): each is
    // answered before any flag is parsed.
    if let Some(status) = super::verbs::answer(&args) {
        return status;
    }
    // Before the flags are parsed: it needs none of the flags a start requires.
    if args.iter().skip(1).any(|arg| arg == "--capabilities") {
        return capabilities(&args);
    }
    let launch = match resolve(args) {
        Ok(launch) => launch,
        Err(Refused::Usage(usage)) => {
            let _ = usage.print();
            return ExitCode::from(if usage.use_stderr() { 2 } else { 0 });
        }
        Err(Refused::Config(why)) => {
            tracing::error!("tierstore: {why}");
            return ExitCode::from(2);
        }
    };
    let Launch {
        settings,
        check_only,
        handed,
    } = launch;
    if check_only {
        return check_config(&settings);
    }
    // The start's turn and a `dir` hot tier's instance lock, held to the end of the process (the
    // turn until the control socket is bound): before anything is opened.
    let _held = match before_opening(&settings, handed) {
        Ok(held) => held,
        Err(why) => return failed(&why),
    };
    let handed = match handed_offer(handed, &settings) {
        Ok(handed) => handed,
        Err(status) => return status,
    };
    // The lanes of the blocking calls and the budgets of the resources, before the runtime and any
    // call (`crate::blocking`, `runtime::limits`).
    crate::blocking::install(settings.blocking_threads());
    super::runtime::limits::install(&settings);
    let started = match settings {
        Settings::Storage(cli) => blocking(serve_until_signalled(*cli)),
        Settings::Cache(c) => blocking(serve_cache_until_signalled(*c, handed)).and_then(exec_next),
        Settings::Combined(node) => blocking(serve_combined_until_signalled(*node)),
        Settings::Cold(node) => blocking(super::cli_serve::cold::serve_cold_until_signalled(*node)),
    };
    match started {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => failed(&why),
    }
}

/// Says why a start failed on stderr, and the exit status for it.
fn failed(why: &Error) -> ExitCode {
    // The messages of the checks name flags; the operator wrote keys.
    tracing::error!("tierstore: {}", keys_for_flags(&why.to_string()));
    ExitCode::from(exit_status(why))
}

/// `--check-config`: what a start refuses before it opens anything, asked of the settings of a
/// file: the front's settings, which reads the key files it names, and the limits a start
/// checks first. Status 0 if there is nothing to refuse (a key the file has that this release does
/// not know is a warning on stderr, once for each key, and no refusal); else the start's message
/// on stderr and status 2. It binds nothing and asks nothing of a tier. It does not make the
/// checks that a start makes of the disk and the stores: the budget of a cache against the size
/// of its file system (`free_floor`), the cache directory, the credentials of a tier.
fn check_config(settings: &Settings) -> ExitCode {
    match checked(settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            tracing::error!("tierstore: {}", keys_for_flags(&why.to_string()));
            ExitCode::from(2)
        }
    }
}

/// The refusal of a zero `s3_request_timeout` in the file of a cache node or of a node over the
/// cold tier: flags that cannot go together (exit status 2), at a start as at `--check-config`.
pub(super) fn zero_timeout() -> Error {
    InvalidFlags("--s3-request-timeout must be longer than zero".to_owned()).into()
}

/// What `--check-config` finds wrong with the settings, if anything.
pub(super) fn checked(settings: &Settings) -> Result<(), Error> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    match settings {
        Settings::Storage(cli) => {
            relations(cli)?;
            let server = server_config(&cli.front(), clock, false)?;
            // The `oci_*` fields: the prefix, the lifetime and the TLS files, as a start checks them.
            oci_setup(cli, &server, false).map(drop)
        }
        Settings::Cache(cache) if cache.s3_request_timeout.is_zero() => Err(zero_timeout()),
        Settings::Cache(cache) => {
            let server = server_config(&cache.front, clock, false)?;
            // The `[oci]` table, with the checks a start makes of it.
            oci_setup_of(&cache.oci, &server, false)?;
            // The read path (`[cache]`'s, or the local cache's): its root, and the budgets of
            // `[cache]` on their file system, as a start checks them.
            Ok(read_path::check(cache, &SystemDisk)?)
        }
        Settings::Combined(combined) => {
            relations(&combined.node)?;
            let server = server_config(&combined.node.front(), clock, false)?;
            oci_setup(&combined.node, &server, false).map(drop)
        }
        Settings::Cold(cold) if cold.s3_request_timeout.is_zero() => Err(zero_timeout()),
        Settings::Cold(cold) => {
            let server = server_config(&cold.front, clock, false)?;
            oci_setup_of(&cold.oci, &server, false).map(drop)
        }
    }
}

/// The exit status of a start that failed: 2 for flags that cannot go together, 3 for a cache
/// directory whose file system answered the check of the cache wrongly, 4 for a `dir` hot tier
/// that another instance holds (the instance lock, `instance_lock.rs`), 1 for anything else (a
/// hot tier that could not be reached when the proxy was opened among it: a restart may mend that).
pub(super) fn exit_status(why: &Error) -> u8 {
    if why.downcast_ref::<InvalidFlags>().is_some() {
        return 2;
    }
    if let Some(InstanceLockError::Held { .. }) = why.downcast_ref() {
        return 4;
    }
    if why.downcast_ref::<LocalTierFailure>().is_some() {
        return 3;
    }
    // The start of the mount of a cache node's `fs` interface: 3 for a cache on a stacked file
    // system, as `tierstore fs` says.
    #[cfg(target_os = "linux")]
    if let Some(start) = why.downcast_ref::<super::treefs::StartError>() {
        return start.status();
    }
    1
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "oci_cli_tests.rs"]
mod oci_tests;

#[cfg(test)]
#[path = "grant_cli_tests.rs"]
mod grant_tests;

#[cfg(test)]
#[path = "oci_upstream_cli_tests.rs"]
mod oci_upstream_tests;
