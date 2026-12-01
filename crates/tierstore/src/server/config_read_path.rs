//! The read path of a build node: the root and the budget of the new cache, `packs-v2/` (sections
//! 7, 8 and 13 of `docs/design/fetch-cache-serve.md`), whose read path the node builds at its
//! start and attaches to the S3 front's large objects (see `local_cache::large::stack`).
//!
//! A build node (a file with `[local_cache]` and `[cold_store]` and no `[hot_store]`) over a cold
//! store of kind `s3` has one whether or not its file has `[cache]`:
//! - **Without the table**, the read path is the local cache's: `packs-v2/` is made in
//!   `local_cache.path`, and `local_cache.budget` is the one budget of both (the read path's
//!   evictor keeps `packs-v2/` to what the local cache leaves of it, `local_cache::large::stack`).
//! - **With the table**, its keys say where and how much, as a budget of its own:
//!
//! ```toml
//! [cache]
//! root   = "/var/lib/tierstore-cache"   # packs-v2/ is made in it; it may be local_cache.path
//! budget = "185GiB"                     # what packs-v2 holds; half of it while digest-v1 files remain
//! ```
//!
//! The table is a build node's alone. A build node's cold store is of kind `s3`, with or without
//! the table, and a file whose cold store is `memory` or `dir` is refused at load
//! (`over_upstream`): the engine reads the parts of a large object with ranged GETs that carry
//! `If-Match`, which only that kind is read with. Both keys are required: `root` an absolute path,
//! `budget` a size of at least one byte. A key of the table that this release does not know is
//! warned of and left out (`config_unknown`), as in every table. The releases before 0.3.225
//! refuse a file with the table (they refuse a table they do not know), so a host that may roll
//! back to one of them has no table; a release from 0.3.225 that has no default (one before this)
//! builds no read path without it.

use std::path::PathBuf;

use serde::Deserialize;

use super::super::config::{ConfigError, invalid, require, within};
use super::super::config_units::Size;
use super::CacheSettings;
use crate::server::boot_source::BootSource;

/// The name of the table.
const TABLE: &str = "cache";

/// `[cache]`.
#[derive(Debug, Deserialize)]
pub(in crate::server) struct CacheTable {
    /// The directory `packs-v2/` is made in.
    #[serde(default)]
    pub root: Option<PathBuf>,
    /// The bytes the new cache may hold.
    #[serde(default)]
    pub budget: Option<Size>,
}

/// The read path of a build node: what `[cache]` stands for, or, without it, the local cache's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::server) struct ReadPath {
    /// The directory `packs-v2/` is made in (`cache.root`, or `local_cache.path`).
    pub root: PathBuf,
    /// The bytes `packs-v2/` may hold (`cache.budget`, before the overlap halves it), or, when
    /// `shared`, the bytes it and the local cache hold together (`local_cache.budget`).
    pub budget: u64,
    /// Whether the budget is the local cache's own, which the two share (a file without
    /// `[cache]`), rather than a budget of the read path's alone.
    pub shared: bool,
    /// Where the boot id is read from (not a key: [`BootSource::system`], the file of Linux or
    /// the `sysctl` of macOS; a test names a source of its own).
    pub boot: BootSource,
}

/// The read path of the table `table` of a file whose shape is a build node's if `build_node`;
/// none without the table (a build node's default is made by [`over_upstream`]).
///
/// # Errors
/// [`ConfigError::Invalid`] naming the key: the table in a file of another shape (`cache`), a
/// missing or relative `cache.root`, a missing or zero `cache.budget`.
pub(in crate::server) fn read_path_of(
    table: Option<CacheTable>,
    build_node: bool,
) -> Result<Option<ReadPath>, ConfigError> {
    let Some(table) = table else {
        return Ok(None);
    };
    if !build_node {
        let why = "the new cache is a build node's: a file with [local_cache] and [cold_store] \
                   and no [hot_store]";
        return Err(invalid(TABLE, why));
    }
    let root = require(TABLE, "root", table.root)?;
    if !root.is_absolute() {
        return Err(invalid("cache.root", "must be an absolute path"));
    }
    let budget = require(TABLE, "budget", table.budget)?.0;
    let budget = within(TABLE, "budget", budget, 1, u64::MAX)?;
    Ok(Some(ReadPath {
        root,
        budget,
        shared: false,
        boot: BootSource::system(),
    }))
}

/// The settings of the build node `cache` with the read path `read` of its `[cache]` table, or,
/// without the table, the read path of the local cache (see the module), checked against its
/// upstream: a build node reads its cold store with ranged GETs that carry `If-Match`, so the
/// cold store is of kind `s3` whether or not the file has `[cache]`.
///
/// # Errors
/// [`ConfigError::Invalid`] naming `cold_store.kind` and the kind the file gave, when the cold
/// store is not of kind `s3`.
pub(in crate::server) fn over_upstream(
    read: Option<ReadPath>,
    mut cache: CacheSettings,
) -> Result<CacheSettings, ConfigError> {
    let kind = cache.upstream.spec.split(':').next().unwrap_or_default();
    if kind != "s3" {
        let why = format!(
            "a build node reads its cold store with ranged GETs that carry If-Match: it needs \
             kind = \"s3\", not \"{kind}\""
        );
        return Err(invalid("cold_store.kind", why));
    }
    cache.read_path = Some(read.unwrap_or_else(|| ReadPath {
        root: cache.cache.path.clone(),
        budget: cache.cache.budget,
        shared: true,
        boot: BootSource::system(),
    }));
    Ok(cache)
}

#[cfg(test)]
#[path = "config_read_path_tests.rs"]
mod tests;
