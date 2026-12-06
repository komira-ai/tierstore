//! The key of `[local_cache]` that the fill socket of a cache node had: `local_cache.fill_socket`,
//! read and ignored with a line on stderr (no fill socket is served: the file system of an `fs`
//! interface calls the cache in this process, `docs/design/one-service.md` section 5), so that a
//! file written for a release that served one still starts. Its sizing keys,
//! `fill_socket_concurrency` and `fill_socket_wait`, keep their names and bound the fills of the
//! partial entries of the S3 front (`local_cache/extents/front.rs`, `config_cache_tuning.rs`), as
//! `fill_chunk` sets the size of the ranged reads of those fills. The keys of the fills that
//! nothing reads any more, `max_concurrent_fills` and `prefetch_concurrency`, are warned about as
//! keys this release does not know (`config_unknown.rs`).

use super::config_cache::LocalCacheTable;

/// The line a file with `local_cache.fill_socket` is told on stderr.
pub(super) const IGNORED_FILL_SOCKET: &str = "tierstore: local_cache.fill_socket is ignored: no \
     fill socket is served, the file system of an fs interface calls the cache in this process";

/// Says on the operator's stderr that `local_cache.fill_socket` of `table` is ignored, if it has
/// one.
pub(super) fn warn_ignored_fill_socket(table: &LocalCacheTable) {
    if table.fill_socket.is_some() {
        tracing::warn!("{IGNORED_FILL_SOCKET}");
    }
}

#[cfg(test)]
#[path = "config_fill_tests.rs"]
mod tests;
