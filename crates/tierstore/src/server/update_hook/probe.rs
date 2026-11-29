//! What the hook reads off the answers of an instance: `/readyz`, and the build gauge, the digest
//! of the configuration file it read and the cap of the tree lists of a mount of `/metricz`.

use super::ports::{PortError, Reply};
use crate::server::local_cache::tree_lists::CAP;

/// The mode a build node's cache says it is in, or none for a node that has no such mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheMode {
    /// `ready read-only`: the instance serves and does not write; it does not hold the lock.
    ReadOnly,
    /// `ready read-write`: it holds the lock.
    ReadWrite,
    /// `ready`: a node with no cache lock (a storage node), which says no mode.
    Plain,
}

/// The mode in a `/readyz` answer; `None` when the instance is not ready: no answer, a status
/// other than 200 (draining is 503), or a body that is none of the three.
#[must_use]
pub fn readiness(reply: &Result<Reply, PortError>) -> Option<CacheMode> {
    let reply = reply.as_ref().ok().filter(|r| r.status == 200)?;
    match reply.body.trim() {
        "ready read-only" => Some(CacheMode::ReadOnly),
        "ready read-write" => Some(CacheMode::ReadWrite),
        "ready" => Some(CacheMode::Plain),
        _ => None,
    }
}

/// The `tierstore_build_info` gauge of an instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    /// The `version` label.
    pub version: String,
    /// The `commit` label, when there is one.
    pub commit: Option<String>,
    /// The `slot` label, when the build says it; the hook does not read it.
    pub slot: Option<u16>,
}

impl Build {
    /// Whether this build runs `version`: the crate version the gauge names, or that, `+` and
    /// the commit (the form hostkeeper's versions take).
    #[must_use]
    pub fn is(&self, version: &str) -> bool {
        let full = self
            .commit
            .as_ref()
            .map(|c| format!("{}+{c}", self.version));
        self.version == version || full.as_deref() == Some(version)
    }
}

/// The value of the label `name` in the text between the braces of a sample.
fn label(labels: &str, name: &str) -> Option<String> {
    let start = labels.find(&format!("{name}=\""))? + name.len() + 2;
    let len = labels[start..].find('"')?;
    Some(labels[start..start + len].to_owned())
}

/// The build gauge in the text of `/metricz`; `None` if there is none or it names no version.
#[must_use]
pub fn build_of(metrics: &str) -> Option<Build> {
    let line = metrics
        .lines()
        .find(|line| line.starts_with("tierstore_build_info{"))?;
    let labels = line.split_once('{')?.1.split_once('}')?.0;
    Some(Build {
        version: label(labels, "version")?,
        commit: label(labels, "commit"),
        slot: label(labels, "slot").and_then(|s| s.parse().ok()),
    })
}

/// The `sha256` label of the `tierstore_config_info` gauge in the text of `/metricz`: the digest
/// of the configuration file the instance read at its start
/// ([`config_sha256`](crate::server::build_info::config_sha256)); `None` if there is no such
/// sample (a release before the gauge, or a server not started from a file).
#[must_use]
pub fn config_of(metrics: &str) -> Option<String> {
    let line = metrics
        .lines()
        .find(|line| line.starts_with("tierstore_config_info{"))?;
    label(line.split_once('{')?.1.split_once('}')?.0, "sha256")
}

/// The gauge `tierstore_fs_tree_list_ram_bytes` of the mount `mount` in the text of `/metricz`
/// (the cap `fs.tree_list_ram_bytes` the mount last told the node); `None` if there is no such
/// sample, or its value is not a whole number.
#[must_use]
pub fn tree_list_ram_bytes_of(metrics: &str, mount: &str) -> Option<u64> {
    metrics.lines().find_map(|line| {
        let (labels, value) = line.strip_prefix(CAP)?.strip_prefix('{')?.split_once('}')?;
        (label(labels, "mount")? == mount).then_some(())?;
        value.trim().parse().ok()
    })
}
