//! The configuration file of the `tierstore` binary: `--config <path>`, a TOML file that holds
//! what describes the data path, in named tables. It is the only way to say it: the binary takes
//! no flag for it (see [`REMOVED`] for the refusal of one that used to).
//!
//! The file is read into the settings of a start ([`Cli`], or those of a build node), with the
//! defaults the keys document.
//!
//! There are four shapes, told apart by the tables the file has:
//!
//! - a storage node: `[hot_store]` and `[cold_store]`;
//! - a build node: `[local_cache]` and `[cold_store]` and no `[hot_store]`, a read cache in
//!   front of one upstream (see [`config_cache`](super::config_cache) and
//!   [`local_cache`](super::local_cache));
//! - a storage node with a cache: all three tables, a disk cache in front of the node's own
//!   proxy (see [`config_combined`](super::config_combined));
//! - a node over the cold tier: `[cold_store]` alone, the fronts served over the cold store
//!   (see `config_cold.rs`).
//!
//! The tables:
//!
//! - `[[interface]]`: the fronts, one entry each: a `type` (`s3`, `oci`,
//!   `mount-provider` or `fs`) and `params` (see [`config_interface`](super::config_interface)). At least one `s3` entry is needed. A
//!   build node serves the registry from its cache.
//!   The keys of the release before, `server.listen` and the `[oci]` table, are still read and
//!   make an `s3` and an `oci` interface (see [`config_interface`](super::config_interface)).
//! - `[server]`: the id, the bucket and region, the key files, the limits on requests and bodies.
//! - `[hot_store]`: the hot tier and what only it has: its budget and water marks, the
//!   reconciler and its lease, and the heartbeat of the proxy.
//! - `[cold_store]`: the cold tier.
//! - `[local_cache]`: the cache directory, its budget and marks (a build node, or a storage node
//!   that keeps a cache in front of itself).
//! - `[[policy]]`: the per-prefix settings. With `[local_cache]` `cache = true` keeps the keys
//!   under the prefix in the cache; without it a policy is read and checked and has no effect,
//!   and `cache = true` is refused.
//!
//! Any other table or key is read past: the load succeeds, ignores it and warns on stderr with
//! its name and never its value. A key whose name says it holds a secret is refused, unknown or
//! not: keys and credentials are paths of files (a key ending in `_file` or `_files`).
//!
//! The flags of a run are `--config`, `--check-config` and `--capabilities` (the last two are
//! for a host updater), and the two parts of the drain, which are keys of `[server]` too
//! (`drain_lb_wait`, `drain_deadline`); the flag stays for the units of the releases before, and a
//! start that gets a part by both is refused.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use super::cli::{
    Cli, DEFAULT_AWS_CHUNKED_MAX_LINE_BYTES, DEFAULT_DELETE_CONCURRENCY,
    DEFAULT_MAX_CONCURRENT_PUTS, DEFAULT_MAX_REQUEST_BYTES, DEFAULT_PUT_MIN_BYTES_PER_SEC,
    DEFAULT_PUT_PERMIT_WAIT, DEFAULT_REGION,
};
use super::cli_heartbeat::HeartbeatFlags;
use super::config_cache::read_path::{CacheTable, over_upstream, read_path_of};
use super::config_cache::{CacheSettings, LocalCacheTable};
use super::config_combined::{CombinedSettings, combined};
#[path = "config_cold.rs"]
pub(super) mod cold;
#[path = "config_fs.rs"]
pub(super) mod fs;
use super::config_entry::entry_tuning;
use super::config_fill::warn_ignored_fill_socket;
use super::config_handoff::handoff_of;
use super::config_hot_only::{refuse_hot_keys, warn_retired_keys};
pub(super) use super::config_interface::OciFlags;
use super::config_interface::{
    InterfaceTable, Interfaces, OciTable, interfaces, no_tree_store, with_legacy,
};
use super::config_io::io_tuning;
use super::config_load::facts::FactsId;
use super::config_load::facts::proxy_id_of;
use super::config_policy::{Policy, check_policies};
use super::config_reconcile::reconcile_tuning;
pub(super) use super::config_tier::{SourceName, TierParts, tier};
use super::config_tuning::{S3Client, hot_tuning, s3_client};
use super::config_units::{Dur, Size};
use super::front::{FrontSettings, S3Tls};
use super::hosted::valid_domain;
use super::keys::DEFAULT_MIN_SECRET_BYTES;
use super::listen::Addrs;
use super::local_cache::trees::{TreesTable, check_trees};
use super::lock::check_lock_path;
use cold::ColdSettings;
pub(super) use fs::Host;

/// The key of each flag that the file holds, or held before the flags went: the flag's name
/// without `--`, then the keys that stand for it, the first of them the one an error message
/// names in its place. A tier flag (`--hot`) has a key for each part of its spec. `--listen`,
/// `--oci-listen` and `--print-config` have no entry: see [`removed`].
pub(super) const KEYS: &[(&str, &[&str])] = &[
    ("proxy-id", &["server.proxy_id"]),
    ("slot", &["server.slot"]),
    (
        "hot",
        &["hot_store.kind", "hot_store.path", "hot_store.bucket"],
    ),
    (
        "cold",
        &["cold_store.kind", "cold_store.path", "cold_store.bucket"],
    ),
    (
        "hot-endpoint",
        &["hot_store.endpoint", "hot_store.endpoints"],
    ),
    ("hot-region", &["hot_store.region"]),
    ("hot-credentials-file", &["hot_store.credentials_file"]),
    ("hot-credential-source", &["hot_store.credential_source"]),
    ("hot-credential-profile", &["hot_store.credential_profile"]),
    (
        "cold-endpoint",
        &["cold_store.endpoint", "cold_store.endpoints"],
    ),
    ("cold-region", &["cold_store.region"]),
    ("cold-credentials-file", &["cold_store.credentials_file"]),
    ("cold-credential-source", &["cold_store.credential_source"]),
    (
        "cold-credential-profile",
        &["cold_store.credential_profile"],
    ),
    ("s3-request-timeout", &["server.s3_request_timeout"]),
    ("hot-bytes", &["hot_store.budget"]),
    ("high-water", &["hot_store.high_water"]),
    ("low-water", &["hot_store.low_water"]),
    ("critical", &["hot_store.critical"]),
    ("bucket", &["server.bucket"]),
    ("region", &["server.region"]),
    ("access-key-file", &["server.access_key_file"]),
    ("tls-cert", &["server.tls_cert_file"]),
    ("tls-key", &["server.tls_key_file"]),
    ("read-only-key-file", &["server.read_only_key_files"]),
    ("presign-key-file", &["server.presign_key_files"]),
    ("gc-key-file", &["server.gc_key_files"]),
    ("scoped-key-file", &["server.scoped_key_files"]),
    ("presign-max-expires", &["server.presign_max_expires"]),
    ("grant-key-file", &["server.grant_key_files"]),
    ("grant-max-lifetime", &["server.grant_max_lifetime"]),
    ("copy-parallel", &["hot_store.copy_parallel"]),
    ("lease-ttl", &["hot_store.lease_ttl"]),
    ("heartbeat", &["hot_store.heartbeat"]),
    ("departure", &["hot_store.departure"]),
    ("deadline-margin", &["hot_store.deadline_margin"]),
    ("lock-file", &["hot_store.lock_file"]),
    ("usage-stale-after", &["hot_store.usage_stale_after"]),
    ("max-request-bytes", &["server.max_request_bytes"]),
    ("max-concurrent-puts", &["server.max_concurrent_puts"]),
    ("put-permit-wait", &["server.put_permit_wait"]),
    ("put-min-bytes-per-sec", &["server.put_min_bytes_per_sec"]),
    ("put-rate-grace", &["server.put_rate_grace"]),
    ("body-idle-timeout", &["server.body_idle_timeout"]),
    (
        "aws-chunked-max-line-bytes",
        &["server.aws_chunked_max_line_bytes"],
    ),
    ("hot-conditional-delete", &["hot_store.conditional_delete"]),
    (
        "cold-conditional-delete",
        &["cold_store.conditional_delete"],
    ),
    ("min-secret-bytes", &["server.min_secret_bytes"]),
    ("skip-backend-check", &["cold_store.skip_checks"]),
    ("backend-check-wait", &["server.backend_check_wait"]),
    // The params of an `oci` interface; the names end in `_file`, as every key that holds a path to a
    // secret does.
    ("oci-tls-cert", &["params.tls_cert_file"]),
    ("oci-tls-key", &["params.tls_key_file"]),
    ("oci-prefix", &["params.prefix"]),
    ("oci-max-connections", &["params.max_connections"]),
    ("oci-connection-lifetime", &["params.connection_lifetime"]),
    ("oci-require-auth", &["params.require_auth"]),
    ("oci-stage-read", &["params.stage_read"]),
    ("oci-max-manifest-bytes", &["params.max_manifest_bytes"]),
    ("oci-read-chunk-bytes", &["params.read_chunk_bytes"]),
    ("oci-echo-bytes", &["params.echo_bytes"]),
];

/// The default of `server.drain_lb_wait`, which a start takes when neither the key nor
/// `--drain-lb-wait` is given: 10 s, where a load balancer may be in front of the node.
#[cfg(not(target_os = "macos"))]
pub(super) const DEFAULT_DRAIN_LB_WAIT: Duration = Duration::from_secs(10);

/// The default of `server.drain_lb_wait` on macOS: 1 s, as the node is a loopback service there
/// and no load balancer waits to see the 503.
#[cfg(target_os = "macos")]
pub(super) const DEFAULT_DRAIN_LB_WAIT: Duration = Duration::from_secs(1);

/// The default of `server.drain_deadline`: 15 minutes.
#[cfg(not(target_os = "macos"))]
pub(super) const DEFAULT_DRAIN_DEADLINE: Duration = Duration::from_secs(15 * 60);

/// The default of `server.drain_deadline` on macOS: 60 s, which the launchd job's `ExitTimeOut`
/// is sized for.
#[cfg(target_os = "macos")]
pub(super) const DEFAULT_DRAIN_DEADLINE: Duration = Duration::from_secs(60);

/// Why a start from the file `--config` names is refused. Every one of
/// them but an unreadable file is a start that a restart cannot mend; all exit with status 2.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("reading the config file {}: {source}", .path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// What the system said.
        source: std::io::Error,
    },
    /// The file is not TOML, or lacks a key it must have, or has a value of the wrong type (the
    /// message names the key). The message holds the place and the key, never
    /// the line or the value: the line may hold a secret, and the message goes to a journal.
    #[error("line {line}, column {column}: {what}")]
    Syntax {
        /// The line of the fault, from 1.
        line: usize,
        /// The column of the fault, from 1.
        column: usize,
        /// What is wrong, without the value.
        what: String,
    },
    /// A key that holds a secret.
    #[error(
        "{key}: a secret is never in the file; give the path of the file that holds it (a key whose name ends in _file)"
    )]
    InlineSecret {
        /// The key, with its table.
        key: String,
    },
    /// A key whose value, or whose absence, the settings cannot be made of.
    #[error("{key}: {why}")]
    Invalid {
        /// The key, with its table.
        key: String,
        /// What is wrong with it.
        why: String,
    },
    /// A flag that the file replaced: the message says which key holds what the flag held.
    #[error("{0}")]
    Removed(String),
    /// A start without `--config`.
    #[error(
        "--config is needed: the settings are in a file (docs/configuration.md), and tierstore takes no flag for them"
    )]
    NoConfig,
    /// `--check-config` checks the file `--config` names; there is nothing to check without it.
    #[error("--check-config checks the file that --config names; give --config")]
    CheckWithoutConfig,
    /// A refusal inside the file `path`.
    #[error("config file {}: {source}", .path.display())]
    In {
        /// The file.
        path: PathBuf,
        /// What is wrong in it.
        source: Box<ConfigError>,
    },
}

/// What the run itself gives, beside the file: the flags of the drain, which a unit of the
/// releases before still passes, the directory the service manager made for the service, and the
/// system the file's names and paths are looked up in.
#[derive(Clone, Debug, Default)]
pub(super) struct PerRun {
    /// `--drain-lb-wait`, if given; the file's `server.drain_lb_wait` is refused beside it.
    pub drain_lb_wait: Option<Duration>,
    /// `--drain-deadline`, if given; the file's `server.drain_deadline` is refused beside it.
    pub drain_deadline: Option<Duration>,
    /// The service's state directory (systemd's `STATE_DIRECTORY`), if the unit has one: where
    /// `server.handoff_socket` is by default (see [`config_handoff`](super::config_handoff)).
    pub state_dir: Option<PathBuf>,
    /// Where an `fs` interface's user and group names and the file systems of its paths are looked
    /// up (see [`fs`]): the system, or a test's.
    pub host: Host,
}

/// What a tier is made of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    /// Objects kept in the process only.
    #[default]
    Memory,
    /// A directory of the local file system: needs `path`.
    Dir,
    /// A bucket of an S3-compatible store: needs `bucket`, `endpoint`, and `credentials_file`
    /// or a `credential_source`.
    S3,
}

/// The whole file.
#[derive(Debug, Deserialize)]
pub(super) struct File {
    pub server: ServerTable,
    #[serde(default)]
    pub hot_store: Option<TierTable>,
    #[serde(default)]
    pub cold_store: Option<TierTable>,
    /// The fronts: `[[interface]]`.
    #[serde(default)]
    pub interface: Vec<InterfaceTable>,
    /// The registry front as the release before wrote it; an `oci` interface (read-only, see
    /// [`with_legacy`]).
    #[serde(default)]
    pub oci: Option<OciTable>,
    /// The cache of a build node.
    #[serde(default)]
    pub local_cache: Option<LocalCacheTable>,
    #[serde(default)]
    pub policy: Vec<Policy>,
    /// The node-local trees of a build node.
    #[serde(default)]
    pub trees: Option<TreesTable>,
    /// The new cache of a build node (see `config_read_path`).
    #[serde(default)]
    pub cache: Option<CacheTable>,
}

/// `[server]`: what the process is, its limits, and two retired no-op `grant_*` keys. A key that
/// is left out has its default.
#[derive(Debug, Deserialize)]
pub(super) struct ServerTable {
    /// The address of the S3 front as the release before wrote it: an `s3` interface (see
    /// [`with_legacy`]).
    #[serde(default)]
    pub listen: Option<Addrs>,
    /// The id of this proxy, as the file gives it; exactly one of this and `proxy_id_from_facts`.
    #[serde(default)]
    pub proxy_id: Option<String>,
    /// The id of this proxy as a prefix and the host id of the facts file that hostkeeper writes.
    #[serde(default)]
    pub proxy_id_from_facts: Option<FactsId>,
    /// The proxy id the file makes, which [`settings`] sets from the two keys above.
    #[serde(skip)]
    pub id: String,
    #[serde(default)]
    pub slot: Option<u16>,
    pub bucket: String,
    pub region: Option<String>,
    pub access_key_file: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_key_file: Option<PathBuf>,
    #[serde(default)]
    pub read_only_key_files: Vec<PathBuf>,
    #[serde(default)]
    pub presign_key_files: Vec<PathBuf>,
    #[serde(default)]
    pub gc_key_files: Vec<PathBuf>,
    #[serde(default)]
    pub scoped_key_files: Vec<PathBuf>,
    pub presign_max_expires: Option<Dur>,
    #[serde(default)]
    pub grant_key_files: Vec<PathBuf>,
    #[serde(default)]
    pub grant_max_lifetime: Option<Dur>,
    pub max_request_bytes: Option<u64>,
    pub max_concurrent_puts: Option<u32>,
    #[serde(default)]
    pub domains: Vec<String>,
    pub delete_concurrency: Option<u32>,
    pub put_permit_wait: Option<Dur>,
    pub put_min_bytes_per_sec: Option<u64>,
    pub put_rate_grace: Option<Dur>,
    pub body_idle_timeout: Option<Dur>,
    pub aws_chunked_max_line_bytes: Option<u64>,
    pub min_secret_bytes: Option<u32>,
    pub s3_request_timeout: Option<Dur>,
    /// Deprecated and ignored (the start-up self-test was removed); accepted so that an old file
    /// still loads.
    #[serde(default)]
    pub backend_check_wait: Option<Dur>,
    pub s3_connect_timeout: Option<Dur>,
    pub s3_min_bytes_per_sec: Option<u64>,
    pub s3_pool_idle_timeout: Option<Dur>,
    pub s3_read_retries: Option<u32>,
    pub s3_read_retry_wait: Option<Dur>,
    pub s3_endpoint_attempts: Option<u32>,
    // The keys of `config_io`.
    pub header_timeout: Option<Dur>,
    pub accept_pause: Option<Dur>,
    pub listen_backlog: Option<i32>,
    pub door_grace: Option<Dur>,
    pub door_look: Option<Dur>,
    pub put_pieces_queued: Option<u32>,
    pub oci_handshake_timeout: Option<Dur>,
    pub pin_verify_max_bytes: Option<Size>,
    pub max_connections: Option<u32>,
    pub max_concurrent_reads: Option<u32>,
    pub max_blocking_threads: Option<u32>,
    pub s3_chunks_waiting: Option<u32>,
    pub dir_copy_chunk: Option<Size>,
    pub dir_read_chunk: Option<Size>,
    pub s3_single_put_max: Option<Size>,
    pub s3_part_bytes: Option<Size>,
    /// How long, after the drain began, the server goes on serving everything, so that a load
    /// balancer sees the 503 of `/readyz`; the default is `DEFAULT_DRAIN_LB_WAIT`.
    #[serde(default)]
    pub drain_lb_wait: Option<Dur>,
    /// How long the drain waits for requests in flight and for the connections it closes, once
    /// the settle is over; the default is `DEFAULT_DRAIN_DEADLINE`.
    #[serde(default)]
    pub drain_deadline: Option<Dur>,
    // The keys of `config_handoff`.
    #[serde(default)]
    pub handoff_socket: Option<PathBuf>,
    #[serde(default)]
    pub handoff_wait: Option<Dur>,
}

/// `[hot_store]` or `[cold_store]`: the tier and how to reach it, and the keys only one of the
/// two has (the others are refused in the other).
#[derive(Debug, Default, Deserialize)]
pub(super) struct TierTable {
    pub kind: Kind,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub credentials_file: Option<PathBuf>,
    /// Where the credentials of an `s3` tier come from (see `config_tier`); `file` (the default)
    /// is `credentials_file`.
    #[serde(default)]
    pub credential_source: Option<SourceName>,
    /// The profile of the shared AWS files, for `credential_source = "profile"` or `"auto"`.
    #[serde(default)]
    pub credential_profile: Option<String>,
    /// Whether a conditional delete is sent as a DELETE with `If-Match`; the default is the one
    /// of the kind (`true` for `memory` and `dir`, `false` for `s3`), and `false` is refused for
    /// the two that delete in one atomic step.
    #[serde(default)]
    pub conditional_delete: Option<bool>,
    // Only `[hot_store]` has these.
    /// The bucket of the markers (see `config_tier`); only for kind `s3`, where the default is
    /// `<bucket>-marks`.
    #[serde(default)]
    pub marks_bucket: Option<String>,
    #[serde(default)]
    pub budget: Option<Size>,
    #[serde(default)]
    pub high_water: Option<u8>,
    #[serde(default)]
    pub low_water: Option<u8>,
    #[serde(default)]
    pub critical: Option<u8>,
    #[serde(default)]
    pub copy_parallel: Option<u32>,
    #[serde(default)]
    pub lease_ttl: Option<Dur>,
    #[serde(default)]
    pub reconcile_interval: Option<Dur>,
    #[serde(default)]
    pub lock_file: Option<PathBuf>,
    #[serde(default)]
    pub idle_min: Option<Dur>,
    #[serde(default)]
    pub idle_max: Option<Dur>,
    #[serde(default)]
    pub lease_renew: Option<Dur>,
    #[serde(default)]
    pub lease_margin: Option<Dur>,
    #[serde(default)]
    pub listing_page_size: Option<u32>,
    #[serde(default)]
    pub stop_wait: Option<Dur>,
    #[serde(default)]
    pub lock_retry: Option<Dur>,
    #[serde(default)]
    pub first_beat_poll: Option<Dur>,
    #[serde(default)]
    pub usage_stale_after: Option<Dur>,
    #[serde(default)]
    pub journal_linger: Option<Dur>,
    #[serde(default)]
    pub journal_retention: Option<Dur>,
    #[serde(default)]
    pub journal_batch_entries: Option<u32>,
    #[serde(default)]
    pub usage_refresh: Option<Dur>,
    #[serde(default)]
    pub journal_page_size: Option<u32>,
    /// Accepted and ignored: nothing reads it since the reservations went.
    #[serde(default)]
    pub copy_rounds: Option<u32>,
    #[serde(default)]
    pub compare_range: Option<Size>,
    #[serde(default)]
    pub delete_rounds: Option<u32>,
    /// Accepted and ignored: nothing reads it since the reservations went.
    #[serde(default)]
    pub listing_heads: Option<u32>,
    #[serde(default)]
    pub upload_listing_calls: Option<u32>,
    #[serde(default)]
    pub abandoned_upload_after: Option<Dur>,
    pub retry_min: Option<Dur>,
    #[serde(default)]
    pub retry_max: Option<Dur>,
    #[serde(default)]
    pub stray_grace: Option<Dur>,
    #[serde(default)]
    pub stray_interval: Option<Dur>,
    #[serde(default)]
    pub copy_back_ttl: Option<Dur>,
    #[serde(default)]
    pub usage_interval: Option<Dur>,
    #[serde(default)]
    pub usage_scan_interval: Option<Dur>,
    #[serde(default)]
    pub proxy_usage_stale_after: Option<Dur>,
    #[serde(default)]
    pub format_refresh: Option<Dur>,
    #[serde(default)]
    pub delete_wait: Option<Dur>,
    #[serde(default)]
    pub delete_poll_min: Option<Dur>,
    #[serde(default)]
    pub delete_poll_max: Option<Dur>,
    #[serde(default)]
    pub stray_rate: Option<u32>,
    #[serde(default)]
    pub copy_back_max: Option<u32>,
    #[serde(default)]
    pub scan_pages: Option<u32>,
    #[serde(default)]
    pub candidate_limit: Option<u32>,
    #[serde(default)]
    pub tag_record_limit: Option<u32>,
    #[serde(default)]
    pub entry_rounds: Option<u32>,
    pub heartbeat: Option<Dur>,
    #[serde(default)]
    pub departure: Option<Dur>,
    #[serde(default)]
    pub held_ttl: Option<Dur>,
    pub copy_concurrency: Option<u32>,
    pub marks_page: Option<u32>,
    pub orphan_after: Option<Dur>,
    pub tombstone_hold: Option<Dur>,
    pub lock_lease: Option<Dur>,
    pub evict_min_age: Option<Dur>,
    #[serde(default)]
    pub emergency_cold_landing: Option<bool>,
    #[serde(default)]
    pub step_attempts: Option<u32>,
    #[serde(default)]
    pub step_retry_min: Option<Dur>,
    #[serde(default)]
    pub step_retry_max: Option<Dur>,
    // The keys of the reads and listings that read markers (`config_entry`).
    pub read_window: Option<Dur>,
    pub read_retries: Option<u32>,
    pub list_marker_pages: Option<u32>,
    pub want_retry: Option<Dur>,
    pub want_recent_limit: Option<u32>,
    pub copy_back_max_bytes: Option<Size>,
    #[serde(default)]
    pub deadline_margin: Option<Dur>,
    #[serde(default)]
    pub registration_retention: Option<Dur>,
    // Only `[cold_store]` has these.
    /// Deprecated and ignored (the start-up self-test was removed); accepted so that an old file
    /// still loads.
    #[serde(default)]
    pub skip_checks: Option<Vec<String>>,
    /// The endpoints of an `s3` tier, in place of `endpoint` (give exactly one of the two): each
    /// request goes to the next in turn. All must be the same store.
    #[serde(default)]
    pub endpoints: Option<Vec<String>>,
}

pub(super) fn invalid(key: &str, why: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        key: key.to_owned(),
        why: why.into(),
    }
}

/// The keys of `table` that are in `keys` and given, refused with `why`.
pub(super) fn refuse(table: &str, why: &str, keys: &[(&str, bool)]) -> Result<(), ConfigError> {
    match keys.iter().find(|(_, given)| *given) {
        Some((key, _)) => Err(invalid(&format!("{table}.{key}"), why)),
        None => Ok(()),
    }
}

/// The value of a key that must be given.
pub(super) fn require<T>(table: &str, key: &str, value: Option<T>) -> Result<T, ConfigError> {
    match value {
        Some(value) => Ok(value),
        None => Err(invalid(&format!("{table}.{key}"), "it is needed")),
    }
}

/// `value` if it is between `low` and `high`, both included.
pub(super) fn within<T: PartialOrd + fmt::Display>(
    table: &str,
    key: &str,
    value: T,
    low: T,
    high: T,
) -> Result<T, ConfigError> {
    if value < low || value > high {
        let why = format!("{value} is not between {low} and {high}");
        return Err(invalid(&format!("{table}.{key}"), why));
    }
    Ok(value)
}

/// The duration of a key, or the default of its flag.
pub(super) fn duration(value: Option<Dur>, default: Duration) -> Duration {
    value.map_or(default, |dur| dur.0)
}

/// What a file makes: the settings of one of the four shapes.
#[derive(Debug)]
pub(super) enum Settings {
    /// A storage node: the settings of a file with both tiers.
    Storage(Box<Cli>),
    /// A build node: a read cache, which has no flags.
    Cache(Box<CacheSettings>),
    /// A storage node with a local cache in front of its proxy, which has no flags.
    Combined(Box<CombinedSettings>),
    /// A node over the cold tier alone, which has no flags.
    Cold(Box<ColdSettings>),
}

#[cfg(test)]
impl Settings {
    /// The settings of a storage node, if that is what these are.
    pub(super) fn into_storage(self) -> Option<Cli> {
        match self {
            Settings::Storage(cli) => Some(*cli),
            Settings::Cache(_) | Settings::Combined(_) | Settings::Cold(_) => None,
        }
    }

    /// The settings of a build node, if that is what these are.
    pub(super) fn into_cache(self) -> Option<CacheSettings> {
        match self {
            Settings::Storage(_) | Settings::Combined(_) | Settings::Cold(_) => None,
            Settings::Cache(cache) => Some(*cache),
        }
    }

    /// The settings of a storage node with a local cache, if that is what these are.
    pub(super) fn into_combined(self) -> Option<CombinedSettings> {
        match self {
            Settings::Combined(combined) => Some(*combined),
            Settings::Storage(_) | Settings::Cache(_) | Settings::Cold(_) => None,
        }
    }

    /// The settings of a node over the cold tier alone, if that is what these are.
    pub(super) fn into_cold(self) -> Option<ColdSettings> {
        match self {
            Settings::Cold(cold) => Some(*cold),
            Settings::Storage(_) | Settings::Cache(_) | Settings::Combined(_) => None,
        }
    }
}

/// The settings a file stands for, with the knobs of this run, by the shape its tables make.
///
/// `host` is the host id of the facts file when `server.proxy_id_from_facts` is given and the
/// file was read (see [`load`]); a loader of text, which reads no file, passes none.
pub(super) fn settings(
    file: File,
    per_run: PerRun,
    host: Option<&str>,
) -> Result<Settings, ConfigError> {
    let File {
        mut server,
        hot_store,
        cold_store,
        interface,
        oci,
        local_cache,
        policy,
        trees,
        cache: read_table,
    } = file;
    server.id = proxy_id_of(
        server.proxy_id.as_deref(),
        server.proxy_id_from_facts.as_ref(),
        host,
    )?;
    let trees = check_trees(trees.as_ref(), hot_store.is_none() && local_cache.is_some())?;
    if let Some(hot) = &hot_store {
        warn_retired_keys(hot);
    }
    if let Some(cache) = &local_cache {
        warn_ignored_fill_socket(cache);
    }
    let listed = with_legacy(interface, server.listen.take(), oci)?;
    let fronts = interfaces(&listed)?;
    let read_path = read_path_of(read_table, hot_store.is_none() && local_cache.is_some())?;
    match (hot_store, cold_store, local_cache) {
        (Some(hot), Some(cold), None) => {
            check_policies(&policy, false)?;
            no_tree_store(&fronts, "a storage node")?;
            let cli = storage(server, (hot, cold), fronts, per_run)?;
            Ok(Settings::Storage(Box::new(cli)))
        }
        (None, Some(cold), Some(cache)) => {
            let cache = CacheSettings::new(server, (cache, cold), fronts, &policy, per_run, trees)?;
            Ok(Settings::Cache(Box::new(over_upstream(read_path, cache)?)))
        }
        (Some(hot), Some(cold), Some(cache)) => {
            no_tree_store(&fronts, "a storage node with a cache")?;
            let tiers = (hot, cold);
            let node = combined(server, tiers, cache, fronts, &policy, per_run)?;
            Ok(Settings::Combined(Box::new(node)))
        }
        (None, Some(cold), None) => {
            let node = ColdSettings::new(server, &cold, fronts, &policy, per_run)?;
            Ok(Settings::Cold(Box::new(node)))
        }
        _ => {
            let why = "the file needs [cold_store]: with [hot_store] (the storage-node shape), with [local_cache] (the build-node shape), with both, or alone (a node over the cold tier)";
            Err(invalid("hot_store, cold_store, local_cache", why))
        }
    }
}

/// The settings of a storage-node file (and of the node of a file that also has `[local_cache]`).
pub(super) fn storage(
    server: ServerTable,
    tiers: (TierTable, TierTable),
    fronts: Interfaces,
    per_run: PerRun,
) -> Result<Cli, ConfigError> {
    let (hot, cold) = tiers;
    refuse_hot_keys(&cold)?;
    let skipping = [("skip_checks", hot.skip_checks.is_some())];
    refuse("hot_store", "only [cold_store] has it", &skipping)?;
    let hot_parts = tier("hot_store", &hot)?;
    let cold_parts = tier("cold_store", &cold)?;
    let budget = require("hot_store", "budget", hot.budget)?.0;
    let hot_budget = within("hot_store", "budget", budget, 1, u64::MAX)?;
    let percent = |key: &str, value: Option<u8>, default: u8| {
        within("hot_store", key, value.unwrap_or(default), 1, 100)
    };
    let high_water = percent("high_water", hot.high_water, 80)?;
    let low_water = percent("low_water", hot.low_water, 70)?;
    let critical = percent("critical", hot.critical, 95)?;
    let copy_parallel = hot.copy_parallel.unwrap_or(16);
    let copy_parallel = within("hot_store", "copy_parallel", copy_parallel, 1, u32::MAX)?;
    let hot_tuning = hot_tuning(&hot)?;
    let lock_file = hot.lock_file.clone();
    if let Some(path) = &lock_file {
        check_lock_path(path)
            .map_err(|why| invalid("hot_store.lock_file", format!("{path:?} {why}")))?;
    }
    let lease_ttl = duration(hot.lease_ttl, Duration::from_secs(30));
    let reconcile_tuning = reconcile_tuning(&hot, lease_ttl)?;
    let entry_tuning = entry_tuning(&hot, lease_ttl, reconcile_tuning.lease_margin)?;
    let handoff = handoff_of(&server, lock_file.as_deref(), per_run.state_dir.as_deref())?;
    let oci = fronts.oci;
    let shared = front_of(server, fronts.s3, per_run)?;
    let front = shared.front;
    Ok(Cli {
        listen: front.listen,
        proxy_id: front.proxy_id,
        slot: front.slot,
        config_sha256: front.config_sha256,
        hot: hot_parts.spec,
        hot_marks: hot_parts.marks,
        cold: cold_parts.spec,
        hot_endpoint: hot_parts.endpoint,
        hot_more_endpoints: hot_parts.more_endpoints,
        hot_region: hot_parts.region,
        hot_credentials_file: hot_parts.credentials_file,
        hot_credential_source: hot_parts.credential_source,
        cold_endpoint: cold_parts.endpoint,
        cold_more_endpoints: cold_parts.more_endpoints,
        cold_region: cold_parts.region,
        cold_credentials_file: cold_parts.credentials_file,
        cold_credential_source: cold_parts.credential_source,
        hot_conditional_delete: hot_parts.conditional_delete,
        cold_conditional_delete: cold_parts.conditional_delete,
        s3_request_timeout: shared.s3_request_timeout,
        s3_client: shared.s3_client,
        hot_tuning,
        entry_tuning,
        hot_bytes: hot_budget,
        high_water,
        low_water,
        critical,
        bucket: front.bucket,
        region: front.region,
        access_key_file: front.access_key_file,
        read_only_key_file: front.read_only_key_file,
        presign_key_file: front.presign_key_file,
        gc_key_file: front.gc_key_file,
        scoped_key_file: front.scoped_key_file,
        presign_max_expires: front.presign_max_expires,
        grant_key_file: front.grant_key_file,
        grant_max_lifetime: front.grant_max_lifetime,
        drain_lb_wait: front.drain_lb_wait,
        drain_deadline: front.drain_deadline,
        tls: front.tls,
        copy_parallel,
        lease_ttl,
        lock_file,
        reconcile_tuning,
        handoff,
        usage_stale_after: duration(hot.usage_stale_after, Duration::from_secs(120)),
        heartbeat: HeartbeatFlags::from_table(&hot),
        max_request_bytes: front.max_request_bytes,
        max_concurrent_puts: front.max_concurrent_puts,
        domains: front.domains,
        delete_concurrency: front.delete_concurrency,
        put_permit_wait: front.put_permit_wait,
        put_min_bytes_per_sec: front.put_min_bytes_per_sec,
        put_rate_grace: front.put_rate_grace,
        body_idle_timeout: front.body_idle_timeout,
        aws_chunked_max_line_bytes: front.aws_chunked_max_line_bytes,
        min_secret_bytes: front.min_secret_bytes,
        io_tuning: front.io,
        skip_backend_check: cold.skip_checks.unwrap_or_default(),
        backend_check_wait: shared.backend_check_wait,
        oci_listen: oci.listen,
        oci_tls_cert: oci.tls_cert,
        oci_tls_key: oci.tls_key,
        oci_prefix: oci.prefix,
        oci_max_connections: oci.max_connections,
        oci_connection_lifetime: oci.connection_lifetime,
        oci_require_auth: oci.require_auth,
        oci_stage_read: oci.stage_read,
        oci_max_manifest_bytes: oci.max_manifest_bytes,
        oci_read_chunk_bytes: oci.read_chunk_bytes,
        oci_echo_bytes: oci.echo_bytes,
        oci_upstream: oci.upstream,
    })
}

/// The settings of `[server]` that both shapes have, and the two limits of the tiers' requests
/// that are in the same table.
pub(super) struct Shared {
    pub front: FrontSettings,
    pub s3_request_timeout: Duration,
    pub s3_client: S3Client,
    pub backend_check_wait: Option<Duration>,
}

/// The `server.slot` key: a port, so not zero (a number past 65535 does not parse as one).
fn slot_of(slot: Option<u16>) -> Result<Option<u16>, ConfigError> {
    match slot {
        Some(0) => Err(invalid("server.slot", "0 is not between 1 and 65535")),
        other => Ok(other),
    }
}

/// The `server.domains` key: each entry a domain name (see `valid_domain`), kept in lower case.
fn domains_of(domains: &[String]) -> Result<Vec<String>, ConfigError> {
    let kept = domains.iter().enumerate().map(|(at, text)| {
        valid_domain(text).ok_or_else(|| {
            let place = at + 1;
            let why = format!(
                "entry {place} is not a domain name such as s3.example.com (labels of letters, \
                 digits and hyphens, separated by dots; no scheme, port or path)"
            );
            invalid("server.domains", why)
        })
    });
    kept.collect()
}

/// The settings `[server]` makes: a key that is left out has the default of its flag.
pub(super) fn front_of(
    server: ServerTable,
    listen: Vec<SocketAddr>,
    per_run: PerRun,
) -> Result<Shared, ConfigError> {
    let mut s3_client = s3_client(&server)?;
    let io = io_tuning(&server, &mut s3_client)?;
    let max_request_bytes = server
        .max_request_bytes
        .unwrap_or(DEFAULT_MAX_REQUEST_BYTES);
    let max_request_bytes = within(
        "server",
        "max_request_bytes",
        max_request_bytes,
        1,
        u64::MAX,
    )?;
    let max_concurrent_puts = server
        .max_concurrent_puts
        .unwrap_or(DEFAULT_MAX_CONCURRENT_PUTS);
    let max_concurrent_puts = within(
        "server",
        "max_concurrent_puts",
        max_concurrent_puts,
        1,
        u32::MAX,
    )?;
    let domains = domains_of(&server.domains)?;
    let delete_concurrency = server
        .delete_concurrency
        .unwrap_or(DEFAULT_DELETE_CONCURRENCY);
    let delete_concurrency = within(
        "server",
        "delete_concurrency",
        delete_concurrency,
        1,
        u32::MAX,
    )?;
    let front = FrontSettings {
        listen,
        proxy_id: server.id,
        slot: slot_of(server.slot)?,
        config_sha256: None,
        bucket: server.bucket,
        region: server.region.unwrap_or_else(|| DEFAULT_REGION.to_owned()),
        access_key_file: server.access_key_file,
        tls: S3Tls {
            tls_cert: server.tls_cert_file,
            tls_key: server.tls_key_file,
        },
        read_only_key_file: server.read_only_key_files,
        presign_key_file: server.presign_key_files,
        gc_key_file: server.gc_key_files,
        scoped_key_file: server.scoped_key_files,
        presign_max_expires: duration(server.presign_max_expires, Duration::from_secs(15 * 60)),
        grant_key_file: server.grant_key_files,
        grant_max_lifetime: server.grant_max_lifetime.map(|wait| wait.0),
        max_request_bytes,
        max_concurrent_puts,
        domains,
        delete_concurrency,
        put_permit_wait: duration(server.put_permit_wait, DEFAULT_PUT_PERMIT_WAIT),
        put_min_bytes_per_sec: server
            .put_min_bytes_per_sec
            .unwrap_or(DEFAULT_PUT_MIN_BYTES_PER_SEC),
        put_rate_grace: duration(server.put_rate_grace, Duration::from_secs(30)),
        body_idle_timeout: duration(server.body_idle_timeout, Duration::from_secs(30)),
        aws_chunked_max_line_bytes: server
            .aws_chunked_max_line_bytes
            .unwrap_or(DEFAULT_AWS_CHUNKED_MAX_LINE_BYTES),
        min_secret_bytes: server.min_secret_bytes.unwrap_or(DEFAULT_MIN_SECRET_BYTES),
        drain_lb_wait: drain_part(
            "drain_lb_wait",
            "--drain-lb-wait",
            server.drain_lb_wait,
            per_run.drain_lb_wait,
            DEFAULT_DRAIN_LB_WAIT,
        )?,
        drain_deadline: drain_part(
            "drain_deadline",
            "--drain-deadline",
            server.drain_deadline,
            per_run.drain_deadline,
            DEFAULT_DRAIN_DEADLINE,
        )?,
        io,
    };
    Ok(Shared {
        front,
        s3_request_timeout: duration(server.s3_request_timeout, Duration::from_secs(60)),
        s3_client,
        backend_check_wait: server.backend_check_wait.map(|wait| wait.0),
    })
}

/// One part of the drain: the key of `[server]`, or the flag of a unit of the releases before, or
/// `default`.
///
/// # Errors
/// A part that the file and the flag both give, which names the key and the flag.
fn drain_part(
    key: &str,
    flag: &str,
    file: Option<Dur>,
    given: Option<Duration>,
    default: Duration,
) -> Result<Duration, ConfigError> {
    match (file, given) {
        (Some(_), Some(_)) => Err(invalid(
            &format!("server.{key}"),
            format!("is set in the file and by {flag} too; give it once, in the file"),
        )),
        (Some(file), None) => Ok(file.0),
        (None, given) => Ok(given.unwrap_or(default)),
    }
}

#[cfg(test)]
pub(super) use super::config_load::{from_text, settings_from_text};
pub(super) use super::config_load::{keys_for_flags, load, removed};

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
