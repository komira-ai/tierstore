//! The text of `/metricz` (the module docs of `server` say what it holds).

use std::sync::Arc;

use super::handoff::Sessions;
use super::{Server, build_info, heap};

/// Gauges a part of the process reads at each scrape, as the lines of `/metricz`.
pub(crate) type Gauges = Arc<dyn Fn() -> String + Send + Sync>;

impl Server {
    /// The text of `/metricz`: the block of every source of counters the process has (the
    /// proxy's, the OCI front's, the local cache's), one after the other, each ending in a
    /// newline, or one line that names them all when there is none; then the late requests of a
    /// drain (`tierstore_drain_late_requests_total`), the families of the front (`bounds.rs`),
    /// the budgets of the process's resources and their carve-outs (`limits.rs`, none unless the
    /// server was given the manager of its process), the hand-off's conversations
    /// (`handoff/sessions.rs`; none where no offer reports to them),
    /// the gauges of the blocking calls (`crate::blocking`, none unless the server was given the
    /// lanes of its process), the kernel's queue of the mount's connection
    /// (`treefs/kernel_queue.rs`, none unless the server was given the mount's), the figures of
    /// the process (`process.rs`, none unless the server was given a source of them), the bytes
    /// its allocator has committed
    /// (`tierstore_heap_resident_bytes`, `heap.rs`), then, always, `tierstore_build_info`
    /// ([`build_info::gauge`]), and last `tierstore_config_info` for a process started from a
    /// file. Every block that exists renders, never one of them; a storage node has the proxy's,
    /// a cache node the cache's, and either may have the OCI front's.
    pub(super) fn metrics_probe(&self) -> String {
        let blocks = [
            self.config.proxy.as_ref().map(|proxy| proxy.metrics()),
            self.config.oci_metrics.as_ref().map(|oci| oci.render()),
            self.config.cache.as_ref().map(|cache| cache.metrics()),
        ];
        let mut text = String::new();
        for block in blocks.into_iter().flatten() {
            text.push_str(&block);
            if !block.ends_with('\n') {
                text.push('\n');
            }
        }
        if text.is_empty() {
            text = "# this server has no proxy, no OCI read front and no local cache\n".to_owned();
        }
        let late = self.late_requests();
        text.push_str("# TYPE tierstore_drain_late_requests_total counter\n");
        text.push_str(&format!("tierstore_drain_late_requests_total {late}\n"));
        text.push_str(&self.front_families());
        let limits = self.config.limits.as_ref();
        text.push_str(&limits.map_or_else(String::new, super::runtime::limits::render));
        text.push_str(&self.config.handoff_sessions.render());
        let blocking = self.config.blocking.as_ref();
        text.push_str(&blocking.map_or_else(String::new, |slots| slots.render()));
        let fuse = self.config.fuse_queue.as_ref();
        text.push_str(&fuse.map_or_else(String::new, |gauges| gauges()));
        text.push_str(&self.process.read().render());
        text.push_str(&heap::gauge());
        let (version, commit) = (build_info::VERSION, build_info::COMMIT);
        text.push_str(&build_info::gauge(version, commit, self.config.slot));
        let file = self.config.config_sha256.as_deref();
        text.push_str(&file.map_or_else(String::new, build_info::config_gauge));
        text
    }
}

impl Server {
    /// The count the hand-off's control socket reports its conversations to, which `/metricz`
    /// shows once an offer reports to it.
    pub(super) fn handoff_sessions(&self) -> Arc<Sessions> {
        Arc::clone(&self.config.handoff_sessions)
    }
}
