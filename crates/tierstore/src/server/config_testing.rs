//! Fixtures of the tests of the configuration file, which `config_tests.rs` and
//! `launch_tests.rs` share.

use super::cli::Cli;
use super::config::cold::ColdSettings;
use super::config::{
    DEFAULT_DRAIN_DEADLINE, DEFAULT_DRAIN_LB_WAIT, PerRun, Settings, settings_from_text,
};
use super::config_cache::CacheSettings;
use super::config_combined::CombinedSettings;

/// The knobs of a run that gives none of them.
pub(crate) const DEFAULTS: PerRun = PerRun {
    drain_lb_wait: None,
    drain_deadline: None,
    state_dir: None,
    host: crate::server::config::Host::SYSTEM,
};

/// Loads the text of a whole file as the process that reads it does.
pub(crate) fn loads(body: &str, per_run: PerRun) -> Result<(), String> {
    settings_from_text(body, per_run)
        .map(drop)
        .map_err(|why| why.to_string())
}

/// The drain a run that gives no part of it has: the defaults of the keys.
pub(crate) const DEFAULT_DRAIN: (std::time::Duration, std::time::Duration) =
    (DEFAULT_DRAIN_LB_WAIT, DEFAULT_DRAIN_DEADLINE);

/// A storage node's file: two S3 tiers, every key of the key table given, a value that is not
/// the default wherever the key has a default.
pub(crate) const GOLDEN: &str = r#"
[[interface]]
type   = "s3"
params = { addresses = ["192.0.2.10:9300"] }

[[interface]]
type   = "oci"
params = { addresses = ["192.0.2.10:5000"], tls_cert_file = "/etc/tierstore/oci.crt", tls_key_file = "/etc/tierstore/oci.key", prefix = "images/", max_connections = 16, connection_lifetime = "30m" }

[server]
proxy_id              = "tierstore-1"
bucket                = "tierstore"
region                = "eu-west-1"
max_request_bytes     = 134217728
access_key_file       = "/etc/tierstore/access.key"
tls_cert_file         = "/etc/tierstore/s3.crt"
tls_key_file          = "/etc/tierstore/s3.key"
read_only_key_files   = ["/etc/tierstore/daemons.key", "/etc/tierstore/other.key"]
presign_key_files     = ["/etc/tierstore/pack-presign.key"]
gc_key_files          = ["/etc/tierstore/pack-gc.key"]
scoped_key_files      = ["/etc/tierstore/scoped.key"]
presign_max_expires   = "10m"
max_concurrent_puts   = 8
domains               = ["s3.example.com", "Objects.Example.ORG"]
delete_concurrency    = 4
put_permit_wait       = "25s"
put_min_bytes_per_sec = 2048
put_rate_grace        = "45s"
body_idle_timeout     = "20s"
aws_chunked_max_line_bytes = 2048
min_secret_bytes      = 24
s3_request_timeout    = "2m"

[hot_store]
kind               = "s3"
bucket             = "tierstore-hot"
marks_bucket       = "tierstore-marks"
endpoint           = "http://192.0.2.10:9200"
region             = "us-east-1"
credentials_file   = "/etc/tierstore/hot.credentials"
conditional_delete = true
budget             = "500GiB"
high_water         = 85
low_water          = 60
critical           = 97
copy_parallel      = 8
lease_ttl          = "40s"
lock_file          = "/var/lib/tierstore/instance.lock"
usage_stale_after  = "3m"
heartbeat          = "5s"
departure          = "45s"
deadline_margin    = "8s"

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoint         = "http://127.0.0.1:30900"
region           = "us-west-2"
credentials_file = "/etc/tierstore/cold.credentials"
conditional_delete = true
"#;

/// The least a file can say: two tiers that are in memory.
pub(crate) const MINIMAL: &str = r#"
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "p1"
bucket          = "tier-bucket"
access_key_file = "key"

[hot_store]
kind   = "memory"
budget = 1000

[cold_store]
kind = "memory"
"#;

/// An `[[interface]]` entry of type `oci` that listens at `listen`, with `more` after the address
/// (each param after a comma: `, prefix = "cas/"`), as text to append to a file.
pub(crate) fn oci_interface(listen: &str, more: &str) -> String {
    format!("\n[[interface]]\ntype = \"oci\"\nparams = {{ addresses = [\"{listen}\"]{more} }}\n")
}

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

#[path = "live_configs.rs"]
pub(in crate::server) mod live_configs;
