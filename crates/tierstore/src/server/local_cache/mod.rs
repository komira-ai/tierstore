//! The local cache of a cache node: a read-through disk cache in front of one upstream.
//!
//! A [`LocalCache`] is a [`Backend`] over an upstream [`Backend`] (an S3 endpoint, in the
//! binary: any S3 store, such as a bucket of MinIO or a storage node's tierstore). By default the S3 front serves it as a read cache and
//! refuses every write before it gets here (see `ServerConfig::cache`), so a cache has no
//! journal, no lease and no reconciler, and nothing to recover but a directory of files it can
//! delete. The only things that run on their own are the fills a miss starts, the eviction
//! pass ([`LocalCache::maintain`]) and the scrub ([`LocalCache::scrub`]).
//!
//! # Writes
//!
//! With [`CacheConfig::write_through`] (`write_through = true` in `[local_cache]`) the cache
//! accepts writes and sends every one of them to the upstream: nothing is acknowledged before
//! the upstream has it, and nothing is only local. The module `write` has what each call does.
//! A put under a `cache = true` policy, create-only or plain, is also kept on the node (module `keep`):
//! the body is copied to `.stage/` as it streams to the upstream, and once the upstream has
//! acknowledged it and said what tag it gave the object, the copy is put in the cache before the
//! answer. That copy is best effort and never fails the put. Without the setting every write
//! call of the [`Backend`] is `Unsupported`, as the front refuses it before.
//!
//! # What is kept
//!
//! A key is kept if the longest prefix of the policies that holds it says `cache = true` and it
//! is not under `_journal/`, `_tiering/` or `_entries/`. A get, ranged get or head of a key
//! under those prefixes is refused with [`Error::Reserved`] without a look at the disk or the
//! upstream, and a listing leaves them out. Every other key that is not kept, and every other
//! listing, goes to the upstream as it is.
//!
//! - A hit (HEAD, GET, ranged GET of an object that is in the cache) is answered from the disk
//!   and makes no call to the upstream, unless the key's setting (its policy's in
//!   [`CacheConfig::revalidate_prefixes`], else [`CacheConfig::revalidate_after`]) is set and the
//!   entry is older than it: then one HEAD checks the entry first (module `revalidate`). An object
//!   named by its hash is never checked.
//! - A miss of the S3 front's GET ([`Backend::open_read`]) is one GET of the upstream, given to
//!   the reader as it arrives; a whole read copies the bytes into the cache as they pass, a ranged
//!   one into a partial entry of the object, whose cells around the range (all of an object of at
//!   most 64 MiB) are filled after the answer, each byte once (modules `tee`, `extents`). A miss
//!   of [`Backend::get_stream`] fills the object, whole (a range: if at most 64 MiB), first. A HEAD
//!   that misses goes to the upstream and fills nothing. With [`LocalCache::route_large`] (module
//!   [`large`]), a front GET of an object over `whole_fill_limit` that misses is the engine's.
//! - The misses of one key fill it once: a `get_stream` waits for a fill that runs, a front GET
//!   reads from the upstream. A fill that no reader waits for any more still ends.
//!
//! # A fill
//!
//! The object is read from the upstream in chunks (ranged reads of `fill_chunk` bytes, so that a
//! fill holds one chunk in memory whatever the object's size), each chunk written to a file in
//! `<path>/.stage/` and hashed as it passes. The file is kept only if it is whole: the upstream
//! gave every byte of the size it said, and a key named by its content (`<prefix>l/<sha256>`) has
//! bytes that hash to the name. Then the sidecar is renamed into place and the file is linked
//! into `obj/` with a create-only link, so a name appears whole or not at all (layout:
//! [`layout`]). A fill that fails is counted by reason and removed.
//!
//! # Fills for the file system
//!
//! The file system's core asks for blobs by calling the cache in this process
//! (`treefs/in_process.rs`): `source` fills a blob that lies inside a larger
//! upstream object, ranged, as the entry named by `<sha256>` (the entry of the object
//! `<prefix>l/<sha256>`, of origin `span`), and a whole `<prefix>l/<sha256>`, with the same fetch
//! as every fill. Those fills have their own permits (`fill_socket_concurrency`) and wait for one
//! up to `fill_socket_wait`; they never take one of `max_concurrent_fills`, and the S3 path never
//! takes theirs. There is one table of running fills for both paths: a request for a digest that
//! has a fill running, whichever path started it, joins it and takes no permit. A cache that does
//! not hold the lock fills nothing for the core.
//!
//! # A read of `get_stream`
//!
//! A reader of the fill is given the bytes as the fill writes them (see `stream.rs`): every read
//! of the cache is a stream of chunks of at most `fill_chunk` bytes, so the memory of a read is a
//! chunk, not the size of the object. The readers of a key read the file the fill stages, all
//! through the one descriptor the fill writes it with (a read and a write at an offset share
//! nothing else), never a copy in memory. The last `fill_chunk` bytes of the window a reader asked
//! for are given only after the fill has said the object is good, so a ranged read of an object of
//! at most 64 MiB waits for the whole fill before its last chunk.
//!
//! - A fill that fails because the data is bad (the bytes do not hash to the name, the object was
//!   written over: a version the upstream says is another (by default a changed tag or size; see
//!   [`Backend::same_version`]), or a short or long body) ends the readers' bodies with an
//!   error, never cleanly.
//! - A fill that a write or a delete through the cache marks (`forget`), or that fails for a
//!   reason of the cache (no room, the directory), is finished for each reader from the
//!   upstream, from the byte after the last one it was given. A reader given a byte goes on only
//!   if the upstream still has the version the byte came from (a HEAD, and another before the
//!   last chunk): it gets the error of the upstream (`NotFound` after a delete) or `Unavailable`
//!   after a write, never a clean end. A reader given no byte is answered as if there had been no
//!   fill. A whole read of a key named by its content is checked against its name (module `stream`).
//! - A read of more than one chunk from the upstream (a key not kept, a range over 64 MiB, the
//!   rest of a read) is held to the version it began with in the same way.
//! - A client that stops reading keeps the unlinked file of an evicted object, and its blocks, on
//!   the disk until the connection's idle time ends it: those blocks are outside the budget.
//!
//! A fill is skipped, and counted, when the object is larger than the budget or the cache, with the
//! bytes of the fills that are running, would pass its critical mark or leave the file system less
//! free than `free_floor`; the reader is served from the upstream. A key that is not named by its
//! content is read twice by HEAD, before the first chunk and after the last: if the upstream says
//! the version changed (see [`Backend::same_version`]), the object was written over during the
//! fill and is not kept, and the readers get an error. A key named by its content whose bytes do
//! not hash to the name is the reader's error, not passed through, whether a fill runs or the read
//! only passes the upstream's bytes on (a range excepted: see the module `stream`). A hit is not
//! hashed again: the scrub does that.
//!
//! At most `max_concurrent_fills` fills run at once, each holding one chunk (`fill_chunk`, 8 MiB) in memory at a time,
//! so the fills hold at most that many chunks. A miss of a key that has no fill running, when every permit is taken,
//! does not wait for one: it is served from the upstream as a pass-through, keeps nothing and is counted in
//! `fills_skipped` and `fills_skipped_busy`. The copy of a whole read of the S3 front gives its permit back when the
//! reader's body ends (before the front gives the reader its last chunk), or once its last queued bytes are written, not when it is
//! kept (module `tee`): a client that reads its objects one after the other on each of `max_concurrent_fills`
//! connections finds a permit free for each miss. The `get_stream` readers of a key that has a fill running share it, no permit.
//! A fill that panics or is cancelled frees its key and its permit, and the readers that waited for it get an error
//! (`Unavailable`, counted as a failed fill with the reason `aborted`).
//!
//! # Entries by extents
//!
//! A pack of which only some ranges are wanted is kept as an entry by extents, in `extents-v1/` beside
//! `obj/`: see the module `extents`.
//!
//! # Eviction
//!
//! The cache keeps its objects under `budget` bytes. Above `high_water` percent of it, and whenever the file system's
//! free space is under `free_floor` percent, a pass ([`LocalCache::evict`]) removes the least recently used objects
//! until the cache is down to `low_water` percent and the free space is back at the floor, with room past it for the
//! largest fill refused for the floor since the last pass (so that a fill is not refused for as long as another writer
//! of the file system keeps it at the floor); the count of objects is
//! bounded the same way (module `index_bounds`). The order of use is in memory, seeded at start from the files' times
//! or loaded from the saved index (module `saved_index`), and written back to the files (`utimensat`, once per object
//! per pass however often it was used) so that a restart keeps it. An object with more than one link is in use by
//! another tree: it is skipped, counted, and stays charged to the budget. So is an object that a tree pins (module
//! `pins`), counted separately. Files in `.stage/` are never evicted and are removed at start. A writer beside the
//! cache on its file system (the put directory) that finds too little free asks for room ([`LocalCache::make_room`]):
//! a pass that evicts until the free space it names is there, then the room of the read path's evictor.
//!
//! # The lock and read-only mode
//!
//! A cache opened with [`LocalCache::open_locked`] takes an exclusive lock on `<path>/.lock`.
//! A second process over the directory (the next release, started beside the one that runs) is
//! read-only until the first exits: it serves the hits its scan, or the saved index it loaded,
//! found, sends every miss and every write to the upstream, and creates, changes and removes
//! nothing in the directory (no clean-up at open, no probe, no fill, no eviction, no file time, no
//! deletion on a read error). When the
//! lock is free, [`LocalCache::tick`] takes it, cleans up, reads again what changed since the
//! open and makes the cache read-write. The module `hold` has the rules.
//!
//! # Scrub
//!
//! A background walk hashes each object, and each span of the tree store's trees, again at a
//! bounded rate and drops the ones whose bytes changed on the disk; see [`scrub`]. A span is also
//! hashed once a process before its first read, unless the process filled it; see `spans`.

pub(super) mod attaches;
mod cache_config;
mod calls;
pub(super) mod descriptors;
mod disk;
mod evict;
mod extents;
mod fill;
pub(super) mod fs_bounds;
pub(super) mod fs_holders;
mod hold;
mod index;
mod index_bounds;
mod ingest_gauges;
mod keep;
pub mod large;
pub(super) mod layout;
mod listing;
mod loaded;
mod metrics;
pub(super) mod opens;
mod pin_set;
mod pins;
mod preparations;
mod queued_reads;
mod reconcile;
mod rescan;
mod revalidate;
mod saved_index;
mod scrub;
mod selfcheck;
pub(in crate::server) mod served;
mod settle;
mod source;
mod span_checks;
mod spans;
mod stall;
mod starts;
mod stream;
mod tee;
pub(super) mod tree_lists;
pub mod trees;
mod upstream_answers;
mod upstream_connections;
mod write;

#[cfg(test)]
mod content_addressed_tests;
#[cfg(test)]
mod copy_through_tests;
#[cfg(test)]
mod evict_tests;
#[cfg(test)]
mod fill_tests;
#[cfg(test)]
mod flights_tests;
#[cfg(test)]
mod forget_tests;
#[cfg(test)]
mod front_tests;
#[cfg(test)]
mod hit_tests;
#[cfg(test)]
mod hold_tests;
#[cfg(test)]
mod keep_head_tests;
#[cfg(test)]
mod keep_lock_tests;
#[cfg(test)]
mod keep_replace_tests;
#[cfg(test)]
mod keep_s3_tests;
#[cfg(test)]
mod keep_tests;
#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod listing_tests;
#[cfg(test)]
mod lost_drop_tests;
#[cfg(test)]
mod lost_tests;
#[cfg(test)]
mod metrics_text_tests;
#[cfg(test)]
mod names_tests;
#[cfg(test)]
pub(in crate::server) mod pack_testing;
#[cfg(test)]
mod pin_set_tests;
#[cfg(test)]
mod pins_tests;
#[cfg(test)]
mod ranges_tests;
#[cfg(test)]
mod read_only_tasks_tests;
#[cfg(test)]
mod read_only_tests;
#[cfg(test)]
mod revalidate_prefix_tests;
#[cfg(test)]
mod revalidate_tests;
#[cfg(test)]
mod scrub_tests;
#[cfg(test)]
mod selfcheck_tests;
#[cfg(test)]
mod short_object_tests;
#[cfg(test)]
mod size_tests;
#[cfg(test)]
mod source_tests;
#[cfg(test)]
mod spans_tests;
#[cfg(test)]
mod stale_index_tests;
#[cfg(test)]
mod stall_tests;
#[cfg(test)]
mod start_tests;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod stream_verify_tests;
#[cfg(test)]
mod swap_tests;
#[cfg(test)]
pub(in crate::server) mod testing;
#[cfg(test)]
mod testing_gate;
#[cfg(test)]
mod tiered_tests;
#[cfg(test)]
mod upstream_counts_tests;
#[cfg(test)]
mod write_front_tests;
#[cfg(test)]
mod write_race_tests;
#[cfg(test)]
mod write_tests;

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::Semaphore;

use crate::journal::is_reserved;
use crate::server::lock;
use crate::{
    Backend, BodyDigests, ByteRange, Clock, ContentAddressed, Error, Listed, Meta, OpenUpload,
    Opened, PartBody, PutAnswer, PutClaim, PutKind, ReadBody, Sha256Put, StoreCopy, TreeDigest,
    UploadedPart, UploadsAfter,
};

pub use crate::server::ops::ack::AckLevel;
pub use disk::{Disk, Space, SystemDisk};
pub(in crate::server) use evict::Room;
pub use extents::{PartsWant, RangeError, RangePart, RangeWant, Span};
pub use hold::{Mode, Tick};
pub use metrics::Counters;
pub use pins::{PinAnswer, PinError};
pub use scrub::{Every, SCRUB_MIN_ROUND, SCRUB_RATE, SCRUB_TICK, ScrubPass, Scrubber, Ticker};
pub use selfcheck::{LocalTierFailure, check_local};
pub use spans::SpanError;
pub(in crate::server) use spans::{ScrubSpan, SpanCursor};

use fill::Pending;
pub(super) use hold::SocketRole;
use hold::{Hold, Standing};
use index::Index;
use keep::Sent;
use layout::{Name, name_in};
use metrics::bump;
pub(super) use preparations::{Preparations, Preparing, ProviderLimits};
pub(super) use queued_reads::QueuedReads;
use revalidate::Verdict;
pub(super) use source::{Blob, FillError};
pub(super) use source::{TreeFilled, blob_path, is_list, manifest_path};
pub(super) use starts::prepare_times::Step as PrepareStep;
pub(super) use starts::provider_unavailable::Unavailable;

/// The most an uncached object may be, for a ranged read of it to fill the whole of it.
pub const WHOLE_FILL_LIMIT: u64 = 64 << 20;

/// The bytes a fill reads from the upstream at a time.
pub const FILL_CHUNK: u64 = 8 << 20;

/// The fills that may run at once, unless the settings say otherwise.
pub const MAX_CONCURRENT_FILLS: usize = 4;

/// The keys a read-only cache remembers it deleted or replaced, unless the settings say
/// otherwise: 65536 names of 64 bytes, about 4 MiB.
pub const FORGET_LIMIT: usize = 65_536;

/// How long the eviction loop of the binary waits between two passes, unless the settings say
/// otherwise.
pub const PASS_INTERVAL: Duration = Duration::from_secs(10);

/// How long a cache waits between two tries of the lock of its directory, unless the settings say
/// otherwise.
pub const LOCK_INTERVAL: Duration = Duration::from_secs(1);

/// The fills of the core that may run at once, unless the settings say otherwise.
pub const FILL_SOCKET_CONCURRENCY: usize = 16;

/// How long a request of the core waits for a permit of its pool, unless the settings say
/// otherwise.
pub const FILL_SOCKET_WAIT: Duration = Duration::from_secs(60);

/// The keeps of a put that may run at once, unless the settings say otherwise.
pub const MAX_CONCURRENT_KEEPS: usize = 8;

/// How long a put waits for its keep after the upstream has the object, unless the settings say
/// otherwise: not at all, the put is answered when the upstream has answered.
pub const KEEP_WAIT: Duration = Duration::ZERO;

/// How long a keep may run in all, from the upstream's acknowledgement, before it is abandoned,
/// unless the settings say otherwise.
pub const KEEP_DEADLINE: Duration = Duration::from_secs(60);

/// The text of the refusal of a write at the Backend level (the front refuses it earlier).
const READ_ONLY: &str = "this tierstore is a read cache";

/// What a cache calls each time a put's copy has been put in the index (see
/// [`LocalCache::open_observed`]): it is called on the task of the keep, so it must not block.
pub type KeepObserver = Arc<dyn Fn() + Send + Sync>;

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
}

/// Refuses a read of a key that the proxy keeps for itself: the upstream may be a plain bucket
/// that holds it, and nothing else on the way refuses it.
fn refuse_reserved(key: &str) -> Result<(), Error> {
    if is_reserved(key) {
        return Err(Error::Reserved(key.to_owned()));
    }
    Ok(())
}

/// `percent` percent of `total`.
fn percent_of(total: u64, percent: u8) -> u64 {
    let share = u128::from(total) * u128::from(percent) / 100;
    u64::try_from(share).unwrap_or(u64::MAX)
}

/// The mutex's contents, whether or not a thread panicked holding it: the state it guards is
/// kept consistent by each step.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the cache is made of; a [`LocalCache`] is a handle to one, so a fill that runs on its
/// own task keeps it alive.
pub(super) struct Inner {
    upstream: Arc<dyn Backend>,
    disk: Arc<dyn Disk>,
    clock: Arc<dyn Clock>,
    config: CacheConfig,
    index: Mutex<Index>,
    counters: Counters,
    /// The fills that are running, by the name of the object: one table for every path that fills.
    flights: Mutex<HashMap<String, Pending>>,
    /// The fills that are running for an object that was deleted or replaced since they began:
    /// they must not keep what they read. A name is put here only while it has a fill in
    /// `flights`, and leaves with it; the lock is taken with `flights` held.
    invalidated: Mutex<HashSet<String>>,
    /// The puts that are running, by the name of the object (see `Writing`).
    writers: Mutex<HashMap<String, write::Writers>>,
    /// The number of the next file in `.stage/`.
    staged: AtomicU64,
    /// What every name in `.stage/` that this cache makes starts with: it is not the prefix of
    /// the name of any other cache, of this process or of another, that has the directory open,
    /// so that none of them removes the staging file of another.
    stage_prefix: String,
    /// The bytes of the fills that are running and have no object in the index yet.
    reserved: AtomicU64,
    /// The most room past the free-space floor that a reservation refused for the floor alone
    /// needed since the last pass of the eviction, which frees it (`evict_pass`).
    floor_wanted: AtomicU64,
    /// One permit for each fill that may run; a fill holds one until it ends, and the copy of a
    /// front GET until its body ends and its bytes are written (module `tee`).
    permits: Arc<Semaphore>,
    /// One permit for each fill of the core that may run; a request waits for one.
    source_permits: Arc<Semaphore>,
    /// One permit for each put that may be copied to the stage directory; held until it ends.
    keeps: Arc<Semaphore>,
    /// The fills of ranges of packs and their counters (see `extents`).
    extents: extents::ExtentState,
    /// Called after a keep has put its object in the index.
    observer: Option<KeepObserver>,
    /// Run by a test just before a kept object is put in the index (see `keep`).
    #[cfg(test)]
    before_insert: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// The runs between request and start, and what the mounts report for `/metricz`.
    starts: starts::Starts,
    /// The room of the reads the mount provider queues (`queued_reads`).
    queued_reads: Arc<queued_reads::QueuedReads>,
    /// The counts of the mount provider's sources and preparations (`preparations`).
    preparations: Arc<preparations::Preparations>,
    /// The size of the put ingest's queue (`ingest_gauges`).
    ingest_gauges: Arc<ingest_gauges::IngestGauges>,
    /// The bytes the tree store's trees of records hold (`trees::budget`).
    record_budget: trees::RecordBudget,
    /// The bounds of the index and what its batches have held (`index_bounds`).
    index_bounds: index_bounds::IndexBounds,
    /// The slots of the descents of trees the node runs, and what they hold (`source/tree_fill`).
    tree_fills: source::TreeFills,
    /// Whether a pass of the eviction is running.
    evicting: AtomicBool,
    /// Held for the whole of a pass of the eviction: a pass of the loop that finds it held does
    /// nothing, a pass for room ([`LocalCache::make_room`]) waits for it.
    passes: Mutex<()>,
    /// The room the read path beside this cache makes on the same file system, once attached.
    room: std::sync::OnceLock<Room>,
    /// The room the entries of the read path beside it that no process has open leave there.
    leftovers: std::sync::OnceLock<Room>,
    /// Whether this cache may write to its directory, and the lock that says so.
    hold: Hold,
    /// Where the S3 front's GETs of large objects that miss go, once attached (see `large`).
    large: std::sync::OnceLock<Arc<large::LargeObjects>>,
    /// The trees the mount provider serves from the read path, once attached (see `served`).
    served: std::sync::OnceLock<Arc<served::ServedTrees>>,
    /// The last write of the saved index (`saved_index`), and whether a check of the directory
    /// is due after a load of it (`reconcile`).
    saved: Mutex<saved_index::Written>,
    reconcile_due: AtomicBool,
}

/// A read-through cache of an upstream, on a directory of the local file system.
#[derive(Clone)]
pub struct LocalCache {
    inner: Arc<Inner>,
}

impl LocalCache {
    /// The settings the cache was opened with.
    #[must_use]
    pub fn config(&self) -> &CacheConfig {
        &self.inner.config
    }

    /// Opens the cache in `config.path`: makes the directory, removes what a fill that was running
    /// left in `.stage/`, and loads the saved index if it holds what the directory does (module
    /// `saved_index`), or reads the objects back (an object whose manifest does not say what the
    /// file holds is deleted), the least recently used first by the time of the file.
    ///
    /// This cache takes no lock: it is read-write whatever else has the directory open. The
    /// binary uses [`open_locked`](Self::open_locked); a second cache over a directory that has
    /// one must not use this.
    ///
    /// # Errors
    /// What the system said about the directory.
    pub fn open(
        config: CacheConfig,
        upstream: Arc<dyn Backend>,
        disk: Arc<dyn Disk>,
        clock: Arc<dyn Clock>,
    ) -> io::Result<Self> {
        Self::start(config, upstream, disk, clock, Standing::Lockless, None)
    }

    /// Opens the cache as [`open`](Self::open) does, and calls `observer` each time the copy of a
    /// put has been put in the index, which is the end of a keep that kept the object (a keep
    /// that was skipped, abandoned or marked deleted does not call it). A caller that waits for
    /// its own put's copy waits for this, not for the put, which may be answered first.
    ///
    /// # Errors
    /// What the system said about the directory.
    pub fn open_observed(
        config: CacheConfig,
        upstream: Arc<dyn Backend>,
        disk: Arc<dyn Disk>,
        clock: Arc<dyn Clock>,
        observer: Option<KeepObserver>,
    ) -> io::Result<Self> {
        Self::start(config, upstream, disk, clock, Standing::Lockless, observer)
    }

    /// Opens the cache as [`open`](Self::open) does, if the lock of the directory (`.lock`) is
    /// free: this cache holds it and is read-write. If another process holds it, this one is
    /// read-only: it reads the directory as it finds it and changes nothing in it (see
    /// [`Mode`]), and [`tick`](Self::tick), which [`hold`](Self::hold) calls, takes the lock
    /// when it is free and makes the cache read-write.
    ///
    /// # Errors
    /// What the system said about the directory or the lock file.
    pub fn open_locked(
        config: CacheConfig,
        upstream: Arc<dyn Backend>,
        disk: Arc<dyn Disk>,
        clock: Arc<dyn Clock>,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(&config.path)?;
        let standing = match lock::try_take(&config.path.join(hold::LOCK))? {
            Some(file) => Standing::Holding(file),
            None => Standing::Waiting,
        };
        Self::start(config, upstream, disk, clock, standing, None)
    }

    /// The cache over `config.path` as `standing` says it may treat it.
    fn start(
        config: CacheConfig,
        upstream: Arc<dyn Backend>,
        disk: Arc<dyn Disk>,
        clock: Arc<dyn Clock>,
        standing: Standing,
        observer: Option<KeepObserver>,
    ) -> io::Result<Self> {
        let counters = Counters::default();
        let writable = !matches!(standing, Standing::Waiting);
        let opened = rescan::open_index(&config, &counters, &*clock, writable)?;
        let permits = Arc::new(Semaphore::new(config.max_concurrent_fills.max(1)));
        let keeps = Arc::new(Semaphore::new(config.max_concurrent_keeps.max(1)));
        let source_permits = Arc::new(Semaphore::new(config.fill_socket_concurrency.max(1)));
        let inner = Inner {
            upstream,
            disk,
            clock,
            config,
            index: Mutex::new(opened.index),
            counters,
            flights: Mutex::new(HashMap::new()),
            invalidated: Mutex::new(HashSet::new()),
            writers: Mutex::new(HashMap::new()),
            staged: AtomicU64::new(0),
            stage_prefix: layout::stage_prefix(),
            reserved: AtomicU64::new(0),
            floor_wanted: AtomicU64::new(0),
            permits,
            source_permits,
            keeps,
            extents: extents::ExtentState::default(),
            observer,
            #[cfg(test)]
            before_insert: Mutex::new(None),
            starts: starts::Starts::default(),
            queued_reads: Arc::default(),
            preparations: Arc::default(),
            ingest_gauges: Arc::default(),
            record_budget: trees::RecordBudget::default(),
            index_bounds: index_bounds::IndexBounds::default(),
            tree_fills: source::TreeFills::default(),
            evicting: AtomicBool::new(false),
            passes: Mutex::new(()),
            room: std::sync::OnceLock::new(),
            leftovers: std::sync::OnceLock::new(),
            hold: Hold::new(standing, opened.snapshot),
            large: std::sync::OnceLock::new(),
            served: std::sync::OnceLock::new(),
            saved: Mutex::new(opened.written),
            reconcile_due: AtomicBool::new(opened.loaded && writable),
        };
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// The directory of the cache.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.config.path
    }

    /// The bytes and the number of the objects in the cache.
    #[must_use]
    pub fn held(&self) -> (u64, usize) {
        let index = locked(&self.inner.index);
        (index.bytes(), index.len())
    }

    /// The counters.
    #[must_use]
    pub fn counters(&self) -> &Counters {
        &self.inner.counters
    }
}

impl Inner {
    /// Whether `a` and `b` are one version of an object: the upstream says (see
    /// [`Backend::same_version`]), as only it knows what its tags stand for. The fill asks it, of
    /// two HEADs a read apart; the check of an old hit does not (see `revalidate`).
    pub(super) fn same_version(&self, a: &Meta, b: &Meta) -> bool {
        self.upstream.same_version(a, b)
    }

    /// The on-disk name of `key` if the cache keeps it. A reserved key never gets here: every
    /// read and write refuses it first.
    fn cacheable(&self, key: &str) -> Option<Name> {
        self.config
            .policy_of(key)
            .is_some_and(|(_, keep)| *keep)
            .then(|| name_in(&self.config.content_addressed, key))
    }

    /// What the cache says of the object, if it holds it.
    fn kept(&self, name: &Name) -> Option<Meta> {
        locked(&self.index).get(&name.hex).map(index::Entry::meta)
    }
}

#[async_trait]
impl Backend for LocalCache {
    /// Whether a streamed body must come with its length: the upstream's answer once the cache
    /// takes writes, and `false` for a read cache, which takes no body.
    fn needs_length(&self) -> bool {
        let inner = &self.inner;
        inner.config.write_through && inner.upstream.needs_length()
    }

    fn same_version(&self, a: &Meta, b: &Meta) -> bool {
        self.inner.same_version(a, b)
    }

    /// The cache's tags are its upstream's.
    fn tags_are_md5(&self) -> bool {
        self.inner.upstream.tags_are_md5()
    }

    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.inner.put_whole(key, body).await
    }

    async fn put_stream(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<(), Error> {
        self.inner
            .put_through(key, len, body, Sent::Creates)
            .await?;
        Ok(())
    }

    async fn put_stream_hot_only(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<(), Error> {
        let sent = Sent::CreatesHotOnly;
        self.inner.put_through(key, len, body, sent).await?;
        Ok(())
    }

    /// Sent to the upstream's own call, through the cache as a create-only put is (see
    /// `put_through`, in `keep`).
    async fn put_stream_sha256(
        &self,
        key: &str,
        len: u64,
        body: PartBody<'_>,
        sha256: TreeDigest,
    ) -> Result<Sha256Put, Error> {
        self.inner.put_through_checked(key, len, body, sha256).await
    }

    /// A plain `PUT`: sent to the upstream as its plain put, and the cache keeps the new copy
    /// and forgets the old one (see `put_through`, in `keep`). The answer is the upstream's.
    async fn put_stream_replacing(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        claim: &PutClaim,
    ) -> Result<Option<PutAnswer>, Error> {
        let sent = Sent::Replaces(claim);
        let put = self.inner.put_through(key, len, body, sent);
        put.await.map(|(_, answer)| answer)
    }

    /// Sent to the upstream's own copy; the key the copy writes is forgotten (`write`).
    async fn copy_in_store(&self, copy: &StoreCopy<'_>) -> Result<Option<PutAnswer>, Error> {
        self.inner.copy_through(copy).await
    }

    /// The put of `kind` through the cache, as `put_stream`, `put_stream_hot_only` and
    /// `put_stream_replacing` make it, with `digests` passed to the upstream's own call.
    async fn put_stream_digested(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        kind: PutKind<'_>,
        digests: BodyDigests,
    ) -> Result<Option<PutAnswer>, Error> {
        let sent = Sent::of(kind);
        let put = self
            .inner
            .put_through_digested(key, len, body, (sent, digests));
        put.await.map(|(_, answer)| answer)
    }

    async fn put_if_match(&self, _key: &str, _body: Bytes, _etag: &str) -> Result<String, Error> {
        Err(Error::Unsupported(READ_ONLY.to_owned()))
    }

    /// `If-Match`: sent to the upstream's own call, which compares and replaces; the cache
    /// forgets the key (see `swap_through`, in `write`).
    async fn put_stream_if_match(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        etag: &str,
    ) -> Result<String, Error> {
        self.inner.swap_through(key, len, body, etag).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.inner.delete_through(key).await
    }

    async fn create_upload(&self, key: &str) -> Result<String, Error> {
        self.inner.create_through(key).await
    }

    async fn upload_part(
        &self,
        key: &str,
        id: &str,
        number: u32,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        self.inner.part_through(key, id, number, None, body).await
    }

    async fn upload_part_with_len(
        &self,
        key: &str,
        id: &str,
        number: u32,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        self.inner.part_through(key, id, number, len, body).await
    }

    async fn complete_upload(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
    ) -> Result<String, Error> {
        self.inner.complete_through(key, id, parts).await
    }

    /// As `put_stream_if_match`, for a completion (see `complete_swap_through`, in `write`).
    async fn complete_upload_if_match(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
        etag: &str,
    ) -> Result<String, Error> {
        self.inner.complete_swap_through(key, id, parts, etag).await
    }

    async fn abort_upload(&self, key: &str, id: &str) -> Result<(), Error> {
        self.inner.abort_through(key, id).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        stream::whole(self.get_stream(key, range).await?).await
    }

    async fn get_stream(&self, key: &str, range: Option<ByteRange>) -> Result<ReadBody, Error> {
        self.read_kept(key, range, true).await
    }

    async fn open_read(&self, key: &str, span: Option<crate::Span>) -> Result<Opened, Error> {
        self.open_through(key, span).await
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        refuse_reserved(key)?;
        let inner = &self.inner;
        let name = inner.served_name(key);
        let kept = name.as_ref().and_then(|name| inner.kept(name));
        // A HEAD the index answers is a head hit, and one the upstream answers a head miss.
        let (Some(meta), Some(name)) = (kept, name) else {
            bump(&inner.counters.head_misses);
            return inner.upstream_head(key).await;
        };
        // The check of an old hit is the HEAD that answers when the object is not the one kept.
        match inner.revalidate(key, &name).await {
            Verdict::Changed(found) => {
                bump(&inner.counters.head_misses);
                return Ok(found);
            }
            Verdict::Gone => {
                bump(&inner.counters.head_misses);
                return Err(Error::NotFound(key.to_owned()));
            }
            Verdict::Serve => {}
        }
        if inner.unchanged(&name, &meta).await {
            bump(&inner.counters.head_hits);
            Ok(meta)
        } else {
            bump(&inner.counters.head_misses);
            inner.upstream_head(key).await
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.inner.list_data(prefix).await
    }

    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
    ) -> Result<Vec<Listed>, Error> {
        let page = self.inner.list_data_page(prefix, start_after, max_keys);
        page.await
    }

    async fn list_uploads(
        &self,
        prefix: &str,
        after: Option<UploadsAfter<'_>>,
        max_uploads: usize,
    ) -> Result<Vec<OpenUpload>, Error> {
        let found = self.inner.list_data_uploads(prefix, after, max_uploads);
        found.await
    }

    /// The parts of an upload are the upstream's, listed as its uploads are (also by a node
    /// that does not write: a listing changes nothing).
    async fn list_parts(
        &self,
        key: &str,
        id: &str,
        after: Option<u32>,
        max_parts: usize,
    ) -> Result<Vec<UploadedPart>, Error> {
        refuse_reserved(key)?;
        let upstream = &self.inner.upstream;
        upstream.list_parts(key, id, after, max_parts).await
    }
}
