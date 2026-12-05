//! The constructor of a [`CacheConfig`] with the binary's defaults, and the room a budget may have.

use std::path::PathBuf;

use crate::ContentAddressed;

use super::{
    AckLevel, CacheConfig, FILL_CHUNK, FILL_SOCKET_CONCURRENCY, FILL_SOCKET_WAIT, FORGET_LIMIT,
    KEEP_DEADLINE, KEEP_WAIT, LOCK_INTERVAL, MAX_CONCURRENT_FILLS, MAX_CONCURRENT_KEEPS,
    PASS_INTERVAL, SCRUB_TICK, WHOLE_FILL_LIMIT, keep, large, listing, percent_of,
};

impl CacheConfig {
    /// A cache in `path` of `budget` bytes, with the water marks at 90, 75 and 95 percent, a
    /// floor of 10 percent free, a pin limit of half the budget, the fill sizes of the binary, and no writes.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, budget: u64, policies: Vec<(String, bool)>) -> Self {
        Self {
            path: path.into(),
            budget,
            high_water: 90,
            low_water: 75,
            critical: 95,
            pin_limit: budget / 2,
            free_floor: 10,
            policies,
            fill_chunk: FILL_CHUNK,
            whole_limit: WHOLE_FILL_LIMIT,
            max_concurrent_fills: MAX_CONCURRENT_FILLS,
            fill_socket_concurrency: FILL_SOCKET_CONCURRENCY,
            fill_socket_wait: FILL_SOCKET_WAIT,
            max_concurrent_keeps: MAX_CONCURRENT_KEEPS,
            read_buffers: large::READ_BUFFERS,
            keep_wait: KEEP_WAIT,
            keep_deadline: KEEP_DEADLINE,
            keep_queue_bytes: keep::KEEP_QUEUE_BYTES,
            write_through: false,
            upstream_level: AckLevel::Hot,
            acks: Vec::new(),
            forget_limit: FORGET_LIMIT,
            pass_interval: PASS_INTERVAL,
            lock_interval: LOCK_INTERVAL,
            scrub_tick: SCRUB_TICK,
            listing_calls: listing::LISTING_CALLS,
            revalidate_after: None,
            content_addressed: ContentAddressed::default(),
            head_before_put: None,
        }
    }

    /// The most the budget may be on a file system of `total` bytes: its size less the
    /// `free_floor` percent that is kept free.
    #[must_use]
    pub fn room(&self, total: u64) -> u64 {
        total.saturating_sub(percent_of(total, self.free_floor))
    }
}
