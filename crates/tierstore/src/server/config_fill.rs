//! The key of `[local_cache]` that the fill socket of a build node had: `local_cache.fill_socket`,
//! read and ignored with a line on stderr (no fill socket is served: the file system of an `fs`
//! interface calls the cache in this process, `docs/design/one-service.md` section 5), so that a
//! file written for a release that served one still starts. Its two sizing keys,
//! `fill_socket_concurrency` and `fill_socket_wait`, are not read at all: the file system reads
//! through the read path of `[cache]`, so no pool of fills is left for them to size, and each is
//! warned about as a key this release does not know (`config_unknown.rs`). So are the other keys
//! of the fills that nothing reads any more: `max_concurrent_fills` and `fill_chunk`, which are
//! constants of the cache now (`local_cache::MAX_CONCURRENT_FILLS` and `FILL_CHUNK`), and
//! `prefetch_concurrency`.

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
