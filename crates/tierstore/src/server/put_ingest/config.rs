//! `local_cache.put_ingest` and `local_cache.put_ingest_prefixes`: the root of the put ingest of a
//! cache node (see [`put_ingest`](super)), the directory under which the jobs of a Mac commit their
//! objects into plain directories, and the key prefixes those directories are under. Left out, the
//! node ingests nothing.
//!
//! The root is an absolute path; it must not be the cache directory, inside it or around it, and
//! the node must take writes (`local_cache.write_through = true`), since each object it ingests is
//! a create-only put to the upstream through the cache. The prefixes are checked as the put
//! directory's `fs.put.prefixes` are ([`check_prefix_list`]); left out, they are [`DEFAULT_PREFIXES`],
//! the one layout the ingest took before the key existed, so that a file written before it ingests
//! as it did. A storage node with a cache refuses both keys: its jobs, if any, commit through the
//! put directory of `tierstore fs`.

use std::path::{Path, PathBuf};

use crate::server::config::{ConfigError, invalid, refuse};
use crate::server::config_cache::LocalCacheTable;
use crate::server::config_combined::normalised;
use crate::server::treefs::check_prefix_list;

/// The name of the key of the root.
const KEY: &str = "local_cache.put_ingest";

/// The name of the key of the prefixes.
const PREFIXES_KEY: &str = "local_cache.put_ingest_prefixes";

/// The prefixes of a file that names a root and no prefixes: the layout `cas/b/<build>/<nonce>`
/// that was the only one the ingest took before `local_cache.put_ingest_prefixes` existed.
pub(in crate::server) const DEFAULT_PREFIXES: [&str; 1] = ["cas/b/"];

/// What the put ingest of a cache node runs with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct PutIngestConfig {
    /// The root, normalised.
    pub root: PathBuf,
    /// The key prefixes the put directories under the root are at or under, each ending in `/`.
    pub prefixes: Vec<String>,
}

/// The put ingest `table` asks for, checked; none when it asks for none.
///
/// # Errors
/// A root that is not an absolute path, that is the cache directory, inside it or around it, or
/// that is given while `write_through` is not `true`; prefixes that the put directory would refuse
/// as its `fs.put.prefixes`, or that are given with no root. Each names its key.
pub(in crate::server) fn put_ingest_of(
    table: &LocalCacheTable,
) -> Result<Option<PutIngestConfig>, ConfigError> {
    let Some(root) = &table.put_ingest else {
        if table.put_ingest_prefixes.is_some() {
            let why = format!("names the prefixes of a put ingest, and {KEY} names no root");
            return Err(invalid(PREFIXES_KEY, why));
        }
        return Ok(None);
    };
    let Some(root) = normalised(root) else {
        return Err(invalid(KEY, format!("{root:?} is not an absolute path")));
    };
    if table.write_through != Some(true) {
        let why = "each object the ingest stores is a put to the upstream: it needs local_cache.write_through = true, and a key of the upstream that may write";
        return Err(invalid(KEY, why));
    }
    check_apart(&root, &table.path)?;
    let prefixes = table.put_ingest_prefixes.clone().unwrap_or_else(|| {
        DEFAULT_PREFIXES
            .iter()
            .map(|prefix| (*prefix).to_owned())
            .collect()
    });
    check_prefix_list(PREFIXES_KEY, &prefixes)?;
    Ok(Some(PutIngestConfig { root, prefixes }))
}

/// Refuses a root that is the cache directory `cache`, inside it or around it: the jobs' files and
/// the cache's are kept apart.
fn check_apart(root: &Path, cache: &Path) -> Result<(), ConfigError> {
    let Some(cache) = normalised(cache) else {
        let why = "must be an absolute path to be compared with local_cache.put_ingest";
        return Err(invalid("local_cache.path", why));
    };
    if root.starts_with(&cache) || cache.starts_with(root) {
        let why = format!(
            "{root:?} is the cache directory, inside it or around it: the jobs' files are not the cache's"
        );
        return Err(invalid(KEY, why));
    }
    Ok(())
}

/// Refuses `put_ingest` and `put_ingest_prefixes` in the file of a storage node with a cache.
///
/// # Errors
/// The first key given.
pub(in crate::server) fn refuse_put_ingest(table: &LocalCacheTable) -> Result<(), ConfigError> {
    let why = "only a cache node ingests put directories";
    refuse(
        "local_cache",
        why,
        &[
            ("put_ingest", table.put_ingest.is_some()),
            ("put_ingest_prefixes", table.put_ingest_prefixes.is_some()),
        ],
    )
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
