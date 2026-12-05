//! The constructor of a [`CacheConfig`] with the binary's defaults, and the room a budget may have.

use std::path::PathBuf;
use std::time::Duration;

use crate::ContentAddressed;

use super::layout::Name;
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
            revalidate_prefixes: Vec::new(),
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

    /// The policy that decides for `key`: the longest prefix of [`CacheConfig::policies`] that
    /// holds it.
    pub(super) fn policy_of(&self, key: &str) -> Option<&(String, bool)> {
        let holding = self
            .policies
            .iter()
            .filter(|(prefix, _)| key.starts_with(prefix.as_str()));
        holding.max_by_key(|(prefix, _)| prefix.len())
    }

    /// How old a hit of `key`, of the on-disk name `name`, may be before it is checked against the
    /// upstream (see the module `revalidate`): never for an object named by its hash, whose bytes
    /// cannot change; else the setting of the key's policy in
    /// [`CacheConfig::revalidate_prefixes`], or [`CacheConfig::revalidate_after`] when it has none.
    pub(super) fn revalidate_after_of(&self, key: &str, name: &Name) -> Option<Duration> {
        if name.content.is_some() {
            return None;
        }
        let own = self.policy_of(key).and_then(|(prefix, _)| {
            let prefixes = &self.revalidate_prefixes;
            let set = prefixes.iter().find(|(theirs, _)| theirs == prefix);
            set.map(|(_, after)| *after)
        });
        own.or(self.revalidate_after)
    }
}
