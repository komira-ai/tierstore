//! The settings of a [`LocalCache`]: [`CacheConfig`], its constructor with the binary's defaults,
//! and the room a budget may have.

use std::path::PathBuf;
use std::time::Duration;

#[cfg(doc)]
use crate::Backend;
use crate::ContentAddressed;
use crate::server::outbox::node::OutboxSettings;

#[cfg(doc)]
use super::LocalCache;
use super::layout::Name;
use super::{
    AckLevel, FILL_CHUNK, FILL_SOCKET_CONCURRENCY, FILL_SOCKET_WAIT, FORGET_LIMIT, KEEP_DEADLINE,
    KEEP_WAIT, LOCK_INTERVAL, MAX_CONCURRENT_FILLS, MAX_CONCURRENT_KEEPS, PASS_INTERVAL,
    SCRUB_TICK, WHOLE_FILL_LIMIT, keep, large, listing, percent_of,
};

/// The settings of a [`LocalCache`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CacheConfig {
    /// The directory of the cache: made if it is not there.
    pub path: PathBuf,
    /// The bytes the cache is meant to hold.
    pub budget: u64,
    /// The percent of the budget above which a pass evicts.
    pub high_water: u8,
    /// The percent of the budget a pass evicts down to.
    pub low_water: u8,
    /// The percent of the budget above which a fill is skipped.
    pub critical: u8,
    /// The most bytes of objects that trees may pin (see [`LocalCache::pin`]); a pin that would
    /// take the pinned bytes over it is refused. Half the budget unless the settings say otherwise.
    pub pin_limit: u64,
    /// The percent of the file system that is kept free: below it a pass evicts.
    pub free_floor: u8,
    /// The prefixes and whether the keys under each are kept; the longest prefix that holds a
    /// key decides, and a key under none is not kept.
    pub policies: Vec<(String, bool)>,
    /// The bytes a fill reads at a time.
    pub fill_chunk: u64,
    /// The most an object may be for a ranged read of it to fill it whole; of a larger one the
    /// read fills the cells around its range (`extents::front`).
    pub whole_limit: u64,
    /// The most fills that run at once. A miss that finds all of them running is served from
    /// the upstream and keeps nothing. At least one (0 is read as 1).
    pub max_concurrent_fills: usize,
    /// The most fills that the core's requests run at once: a pool of its own, which the S3 path's
    /// `max_concurrent_fills` never draws on. A request that finds them all running waits for one
    /// (see `fill_socket_wait`). At least one (0 is read as 1).
    pub fill_socket_concurrency: usize,
    /// The longest a request of the core waits for a permit of its pool before it is
    /// answered `busy`.
    pub fill_socket_wait: Duration,
    /// The most create-only puts that are copied to the stage directory at once, apart from the
    /// fills. A put that finds them all running is not kept. At least one (0 is read as 1).
    pub max_concurrent_keeps: usize,
    /// The buffers of the pool the S3 front reads the present cells of a large object into
    /// (`large.rs`): a read holds two, and waits while the pool has fewer free. At least two.
    pub read_buffers: usize,
    /// The longest a put waits, after the upstream has the object, for its copy to be put in the
    /// cache; zero (the default) does not wait. Past it the put is answered and the keep goes on
    /// in the background; the object is at the upstream either way, so a read that misses costs
    /// only the trip.
    pub keep_wait: Duration,
    /// The longest a keep runs, from the upstream's acknowledgement, before it is abandoned (its
    /// stage file removed, its permit and room given back, its place in the table of the fills
    /// freed) and counted as `deadline`. Not below `keep_wait`.
    pub keep_deadline: Duration,
    /// The most bytes of a put's body that may wait for the disk before its copy is dropped
    /// (counted as `slow`), so that the upstream never waits for the disk. The first chunk is always
    /// taken. It bounds the memory of the copy of one put: the keeps that run at once hold at most
    /// `max_concurrent_keeps` times this.
    pub keep_queue_bytes: u64,
    /// Whether the cache takes writes and sends them to the upstream. Off, every write call is
    /// `Unsupported`. The binary sets the front's `cache_writes` from the same setting, so that
    /// the front does not refuse the writes either.
    pub write_through: bool,
    /// The level a write reaches once the upstream has acknowledged it
    /// (`local_cache.upstream_level`): `Hot` unless the upstream is the final store. The S3 front
    /// names it in the answer to a write that asks for a level, and refuses one that asks for more
    /// (see `server::ops::ack`).
    pub upstream_level: AckLevel,
    /// The prefix of each policy and the level of acknowledgement it sets (`policy.ack`), if it
    /// sets one; the longest prefix that holds a key decides.
    pub acks: Vec<(String, Option<AckLevel>)>,
    /// The most keys a read-only cache remembers it deleted or replaced through the upstream
    /// (see the module `hold`). Past it the cache is emptied when it takes the lock.
    pub forget_limit: usize,
    /// How long the eviction loop waits between two passes (`maintain`).
    pub pass_interval: Duration,
    /// How long the loop that holds the lock of the directory waits between two tries (`hold`).
    pub lock_interval: Duration,
    /// The time between two ticks of the scrub. The scrub reads `scrub_rate` bytes a second, so
    /// `scrub_rate` times this to the second at each tick.
    pub scrub_tick: Duration,
    /// The most pages of the upstream one listing reads to make up for the names it leaves out.
    /// At least one (0 is read as 1).
    pub listing_calls: u32,
    /// How old a hit may be, since its entry was filled or last checked, before it is checked
    /// against the upstream with one HEAD (see the module `revalidate`), for a key whose policy
    /// has no setting in [`CacheConfig::revalidate_prefixes`]. `None`, the default, never checks:
    /// a hit is served from the disk until the entry is evicted. An object named by its hash
    /// (`<prefix>l/<hex>` of [`CacheConfig::content_addressed`]) is never checked.
    pub revalidate_after: Option<Duration>,
    /// The policies of [`CacheConfig::policies`] that set their own `revalidate_after`, by prefix:
    /// a key whose policy (the longest prefix of `policies` that holds it) is listed here is
    /// checked by that setting instead of [`CacheConfig::revalidate_after`]. A prefix that is not
    /// one of `policies` decides nothing.
    pub revalidate_prefixes: Vec<(String, Duration)>,
    /// Whether a create-only put asks the upstream for the key (one HEAD) before it reads the body
    /// (a plain put never does). `None`, the default, asks only an upstream that refuses a key it
    /// holds after the whole body ([`Backend::refuses_held_key_after_body`]), which the HEAD spares
    /// the transfer of a blob it has; an S3 store refuses by `If-None-Match` and is not asked.
    pub head_before_put: Option<bool>,
    /// The folder and hash of the objects named by their hash (`[content_addressed]`; `cas/` and
    /// SHA-256 by default): a key `<prefix>l/<64 hex>` is filled only if its bytes hash to the
    /// name, kept under the name, and served with no second look at the upstream; every other key
    /// is an ordinary object.
    pub content_addressed: ContentAddressed,
    /// The outbox of the writes the S3 front answers before the upstream has them
    /// (`[local_cache.outbox]`), if the file has one: opened once the cache holds its lock
    /// (`server::outbox::node`).
    pub(in crate::server) outbox: Option<OutboxSettings>,
    /// Whether [`LocalCache::open_locked`], when it takes the lock and finds a saved index that a
    /// fill left behind (the process that held the directory was stopped before it wrote the file
    /// again: after a crash), opens read-only on that file and leaves the read of the directory
    /// to the first tick ([`LocalCache::hold`]), instead of reading it before it returns. Only a
    /// caller that runs `hold` sets it (the binary's start); false by default.
    pub(in crate::server) defer_take: bool,
}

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
            outbox: None,
            defer_take: false,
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
