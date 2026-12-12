//! The read path a cache node over an S3 cold store builds at its start (`[cache]`'s, or the
//! local cache's without it: `config_read_path`; `docs/design/fetch-cache-serve.md`, sections 4,
//! 7, 8, 9, 12 and 13), attached to the S3 front's large objects
//! ([`LocalCache::route_large`](crate::server::local_cache::LocalCache::route_large)).
//!
//! What [`start`] builds, over the upstream it is given (the daemon's is the S3 cold store of
//! its file, [`S3Upstream`](super::upstream::S3Upstream), with the update check's objects in front
//! of it on a node with a mount provider,
//! [`CheckObjects`](crate::server::provider::check::CheckObjects)):
//! - the in-process entry store of `tierstore-entry` at `<cache.root>/packs-v2/`, each pack a
//!   sparse `<aa>/<bb>/<hash>.pack` with its journal and snapshot beside it. An entry opened again
//!   after a restart comes back from its journal: the cells committed before are `present` in
//!   the same boot (and `recheck` in another, or with no boot id), so they are served without
//!   being fetched again;
//! - the node's one committer (section 8), whose loop commits every dirty entry once a second, at
//!   once when 32 MiB are pending ([`Committed`]), and once more at the stop, before the store's
//!   journals are folded;
//! - the evictor (section 7) behind the directory lock `packs-v2/.lock`: one process is the
//!   evictor; a process that finds the lock held (the other side of a hand-over) runs without
//!   evicting and tries the lock again at each pass ([`EVICT_EVERY`]). A pass commits the cells
//!   published so far, then removes closed entries oldest first (below), then whole unheld open
//!   entries by age, then punches cells of held ones, down to its target: the budget (less what
//!   the local cache holds, when the two share `local_cache.budget`: see the overlap below), or
//!   less when the file system of `cache.root` has less free space than `local_cache.free_floor`
//!   percent of its size, by as much as is missing (`Evicting::target_of`); while it has less, the
//!   closed entries removed free at least what is missing. The budget and the floor are the
//!   gauges `cache_budget_bytes` and `cache_free_floor_ratio`, and the start says them on stderr.
//!   A writer beside
//!   the cache on the same file system (the put directory) asks for room through the local cache
//!   ([`LocalCache::make_room`](crate::server::local_cache::LocalCache::make_room)), which calls
//!   [`Stack::room`]: the same pass, with the free space the writer needs in place of the floor
//!   when that is more. It has no grace window:
//!   the only holder of this store is the S3 front of the same process, whose holds last as long
//!   as a read and are not rebound after a restart, so a pass from the first one keeps a restarted
//!   process under its budget. When the lock is taken, the entries left on disk by an earlier
//!   process that no process has open (their data file is not locked) are counted against the
//!   target ([`InProcStore::count_left`]), and the oldest of them are removed until the target
//!   holds them. The successor of a live update counts them before that, when it takes the
//!   cache's write role (`served/hand.rs`), so that its admission counts them as room while the
//!   process it took over from still runs and holds the lock. The entries no process has open also
//!   give way, whether or not this process is the evictor, to a fill beside the cache refused for
//!   its floor and, in a process that has not the lock, for the free space kept (`leftovers.rs`);
//! - **closed entries.** An entry the pass lets go of (past [`KEEP_OPEN`], or every unused one
//!   after the hand-over) keeps its files on the volume. The store counts it closed, by the blocks
//!   of its files ([`InProcStore::closed_bytes`]), until its pack is opened again; the evictor
//!   counts those bytes with the cells of the open entries, and a pass over its target removes
//!   closed entries first, oldest first ([`InProcStore::remove_closed`]), so `packs-v2/` stays
//!   within its budget however many packs the node serves, and a pass short of the free floor
//!   takes the room from entries nothing uses before it touches a cell a read may want.
//!   `tierstore_closed_bytes` shows what they take after each pass. A removal keeps the entries of
//!   the packs a hold names: those the live placements of the node's tree store hold
//!   (`trees/named.rs`), and on a cache node every closed entry until that store, opened after the
//!   read path, has read them and taken their holds ([`StackParts::keep_until_named`]);
//! - the engine's budget ([`FetchBudget`](super::fetch_budget::FetchBudget)): as many parts at
//!   once as the process's `s3_connections` budget, with no pacing and no ladder, the hash pool
//!   (one thread: an S3 object has no cell digests), and the fetch engine with the design's
//!   constants;
//! - the registry of the section 12 families of the engine, its budget and the node cache, which
//!   `/metricz` shows after the local cache's own counters.
//!
//! **The overlap budget** (section 13). With a `[cache]` table, while the layout of the release
//! before (`digest-v1`: files under `obj/` or `extents-v1/` of `local_cache.path`) holds a file,
//! the budget of `packs-v2/` is half of `cache.budget`, so the two layouts fit the file system
//! they share; with neither holding a file at the start, it is the whole of `cache.budget`. It is
//! judged once, at the start: `tierstore gc legacy` removes the old layout while no process serves
//! it. Without the table there is one budget, `local_cache.budget`, and no halving: the evictor's
//! target is that budget less the bytes the local cache holds at each pass, so the local cache
//! (which keeps itself under its own water marks of the same budget) and `packs-v2/` together stay
//! within it. The S3 front's large objects go to `packs-v2/` and its small ones to `obj/`, so
//! neither side takes the other's objects; what the local cache holds is the first claim on the
//! budget, and `packs-v2/` has the rest. The admission of the trees the mount provider serves is
//! judged against the whole budget: it is an estimate made at a tree's Prepare, and the passes
//! keep the share.
//!
//! **Before the start** ([`check`], also run by `--check-config`, so that the update hook's
//! `prepare` refuses the file before any cutover): `packs-v2/` under `cache.root` exists or can be
//! made by this user (the nearest of it and the directories above it that exists is a directory
//! it may write and search), and the budgets fit the file system: `cache.budget`, and
//! `local_cache.budget` too when `local_cache.path` is on the same file system, at most its size
//! less `local_cache.free_floor` percent. A file system whose size cannot be read, or that reports
//! 0 bytes, is not judged, as for `local_cache.budget`: it is said on stderr. Without the table,
//! `packs-v2/` under `local_cache.path` is checked the same way (naming `local_cache.path`), and
//! the one budget, `local_cache.budget`, is not judged again: the local cache's start judges it
//! against the same file system.
//!
//! **Stop.** Dropping the [`Stack`] stops both loops, commits what is pending and folds every
//! open entry's journal into its snapshot.

use std::num::NonZeroUsize;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use tierstore_entry::PACKS_DIR;
use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{Admission, EvictConfig, EvictReport, Evictor, EvictorLock, SleepPause};
use tierstore_fetch::timer::TokioTimer;
use tierstore_fetch::{EngineConfig, EngineParts, FetchEngine, GetKind, Stats};
use tierstore_fetch_api::clock::{Clock, MonotonicClock};
use tierstore_fetch_api::entry::{EntryInfo, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::upstream::Upstream;
use tierstore_hashpool::HashPool;
use tierstore_journal::{BootId, CommitPolicy, Committer};
use tierstore_limits::Manager;
use tierstore_metrics::labels::GetKind as GetLabel;
use tierstore_metrics::{Cache, CopyGeneration, Fetch, FetchEngineConfig, Metrics};

use super::budget_shown::Timed;
use super::committed::{Committed, Wake};
use super::fetch_budget::FetchBudget;
use super::leftovers::Leftovers;
pub(crate) use super::limits::overlap_budget;
use super::upstream::S3Upstream;
use super::{LargeObjects, LargeParts, TagOf};
use crate::ContentAddressed;
use crate::server::build_info::VERSION;
use crate::server::cache_cli::upstream_flags;
use crate::server::cli::{Error, s3_backend};
use crate::server::config_cache::CacheSettings;
use crate::server::config_cache::read_path::ReadPath;
use crate::server::front::InvalidFlags;
use crate::server::local_cache::disk::SpaceOf;
use crate::server::local_cache::served::{ServedParts, ServedTrees};
use crate::server::local_cache::{CacheConfig, Disk, LocalCache, Room, percent_of};
use crate::server::provider::check::CheckObjects;

/// The configuration the read path's fetch engine is built with: the engine's defaults. Its
/// `unavailable_wait` is how long a fill keeps asking a store that does not answer before its
/// cells fail, which a READ of a served tree waits past (`InProcess::parker`).
pub(crate) fn engine_config() -> EngineConfig {
    EngineConfig::default()
}

/// The holder whose hold keeps an entry while the S3 front reads it.
pub(crate) const FRONT: HolderId = HolderId(1);

/// The open entries of the entry store a pass keeps when nothing uses them
/// ([`InProcStore::let_go_unused_past`]): each holds its data file open and locked, so a node that
/// kept every entry it opened held a descriptor per pack it ever served (0.3.230: past 10240 on a
/// Mac of the farm, where that release then started no command). A pass lets go of the least
/// recently used past it, at most [`LET_GO_PER_PASS`] of them; an entry in use is kept, and let go
/// by the first pass past the bound after its use ends.
pub(crate) const KEEP_OPEN: usize = 1024;

/// The most entries one pass lets go of past [`KEEP_OPEN`]: each is a fold of its journal (a
/// snapshot written and synced), run out of the map of entries, so no open of the read path waits
/// for it but an open of that same pack; the cap bounds the time a pass spends on folds before its
/// commit and its eviction, so a backlog (thousands of entries let go of at once by their users)
/// is let go over passes.
pub(crate) const LET_GO_PER_PASS: usize = 64;

/// The most entries open at once, those a let-go is still closing included: an open never
/// passes it (`InProcStore::with_open_most`); at it, an open lets go of the least recently used
/// entry nothing uses, and is refused when every entry is in use. [`KEEP_OPEN`] is what the
/// evictor's pass keeps; this is the ceiling between passes.
///
/// There is none (`usize::MAX`), on every system: a mount opens every pack of its tree at once
/// and holds each entry for its life, so two mounts of trees of 1,000 packs or more passed a
/// bound of 1,536 (on Linux until komira-ai/tierstore#821, on macOS after it), and every open
/// after was refused. The ceiling is the process's budgets of descriptors and memory, on which
/// each entry is charged (`limits.rs`). The 10,240 descriptors that
/// macOS's bound stayed under were not a limit of files but of the programs a process starts
/// through `posix_spawn`, and the server starts none once its cache opens entries: the mount
/// commands run in the command helper (`treefs/nfs/helper.rs`), which the server forks and
/// executes rather than `posix_spawn`s; the boot id is read through `sysctl`
/// (`boot_source.rs`); the one lookup it runs itself, of the names of users and groups
/// (`treefs/groups.rs`), runs while the configuration is read, before its cache opens an entry;
/// and a hand-over replaces the process (`handoff/exec.rs`) rather than starting one.
pub(crate) const OPEN_MOST: usize = usize::MAX;

/// How often the evictor's loop runs a pass.
pub(crate) const EVICT_EVERY: Duration = Duration::from_secs(1);

/// The directories of the layout of the release before under `local_cache.path`.
pub(crate) const LEGACY_DIRS: [&str; 2] = ["obj", "extents-v1"];

/// The bytes the local cache holds now ([`LocalCache::held`]), read at each pass of the evictor of
/// a read path that shares its budget.
pub(crate) type Held = Arc<dyn Fn() -> u64 + Send + Sync>;

/// What [`start`] builds the read path of.
pub(crate) struct StackParts {
    /// The directory `packs-v2/` is made in (`cache.root`, or `local_cache.path`).
    pub root: PathBuf,
    /// `cache.budget`, before the overlap halves it; or, with `beside`, `local_cache.budget`.
    pub budget: u64,
    /// What the local cache holds when `budget` is its own, shared with it (a file without
    /// `[cache]`): the evictor keeps `packs-v2/` to the budget less it, and the overlap does not
    /// halve the budget. None for a budget of the read path's alone.
    pub beside: Option<Held>,
    /// The directory of the layout of the release before (`local_cache.path`).
    pub legacy: PathBuf,
    /// Where the engine's parts come from.
    pub upstream: Arc<dyn Upstream>,
    /// The boot this process runs in: `None` makes every restored cell `recheck`.
    pub boot: Option<BootId>,
    /// The clock of the committer and of the evictor.
    pub clock: Arc<dyn Clock>,
    /// The time between two passes of the evictor's loop ([`EVICT_EVERY`] in the daemon).
    pub evict_every: Duration,
    /// The entity tags of the upstream's generations, which the S3 front shows (the daemon's:
    /// [`S3Upstream::tag`]); none shows a generation's hex digits.
    pub tags: Option<TagOf>,
    /// The file system of `root`, whose free space the evictor keeps.
    pub disk: Arc<dyn Disk>,
    /// The percent of the file system of `root` the evictor keeps free (`local_cache.free_floor`).
    pub free_floor: u8,
    /// The buffers of the pool the S3 front reads present cells into (`local_cache.read_buffers`).
    pub read_buffers: usize,
    /// The resource manager the store's entries are charged on: the process's in the daemon.
    pub limits: Manager,
    /// Whether the store keeps every closed entry until the tree store has taken the holds of its
    /// placements on their packs (a cache node's, whose tree store is opened after the read path:
    /// `trees/named.rs`).
    pub keep_until_named: bool,
}

/// The read path, running (see the module).
pub(crate) struct Stack {
    large: Arc<LargeObjects>,
    store: Arc<InProcStore>,
    #[cfg(test)]
    evicting: Arc<Evicting>,
    /// The committer's loop: a round due, or the stop.
    commits: Arc<Wake>,
    /// The evictor's loop: the stop.
    passes: Arc<Wake>,
    loops: Vec<JoinHandle<()>>,
    /// The trees the mount provider serves over this read path (`local_cache::served`).
    served: Arc<ServedTrees>,
    /// The room the evictor makes for a writer beside the cache ([`Stack::room`]).
    room: Room,
    /// The entries no process has open, removed for a fill refused for space ([`Stack::leftovers`]).
    leftovers: Arc<Leftovers>,
}

/// The lock of a mutex whose data stays usable after a panic of its holder.
pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The read path of the cache node of `settings` (its `[cache]` table's, or the local cache's),
/// over its S3 cold store, attached to `cache`, on the file system `disk`; none for a node with
/// none (a cold store not of kind `s3`). The boot is read from the source the settings name (the
/// file of Linux, the kernel's `kern.bootsessionuuid` on macOS; with neither, every restored cell
/// is `recheck`).
///
/// # Errors
/// What [`check`] refuses ([`InvalidFlags`], exit status 2), what [`start`] could not do, and a
/// cold store whose client cannot be made.
pub(in crate::server) fn for_cache_node(
    settings: &CacheSettings,
    cache: &LocalCache,
    disk: &Arc<dyn Disk>,
) -> Result<Option<Stack>, Error> {
    let Some(read) = &settings.read_path else {
        return Ok(None);
    };
    check(settings, &**disk)?;
    let tier = &settings.upstream;
    let bucket = tier.spec.strip_prefix("s3:").unwrap_or_default();
    let limits = (settings.s3_request_timeout, &settings.s3_client);
    // The connections of the cache's own client of the cold store, when it is one: the two
    // clients of the same endpoints take their connections from one pool of each endpoint.
    let shared = cache.upstream_connections();
    let flags = upstream_flags(tier);
    let backend = s3_backend(
        "--cold",
        &tier.spec,
        bucket,
        &flags,
        limits,
        shared.as_ref(),
    )?;
    let s3 = Arc::new(S3Upstream::new(Arc::new(backend)));
    let tags: TagOf = {
        let s3 = s3.clone();
        Arc::new(move |key, generation| s3.tag(key, generation))
    };
    let content = &settings.cache.content_addressed;
    let upstream = read_upstream(s3, settings.provider.is_some().then_some(content));
    let beside = read.shared.then(|| -> Held {
        let cache = cache.clone();
        Arc::new(move || cache.held().0)
    });
    let stack = start(StackParts {
        root: read.root.clone(),
        budget: read.budget,
        beside,
        legacy: settings.cache.path.clone(),
        upstream,
        boot: read.boot.boot_id(),
        clock: Arc::new(MonotonicClock::new()),
        evict_every: EVICT_EVERY,
        tags: Some(tags),
        disk: disk.clone(),
        free_floor: settings.cache.free_floor,
        read_buffers: settings.cache.read_buffers,
        limits: super::limits::process(),
        keep_until_named: true,
    })?;
    let shared = device(nearest(&read.root)) == device(nearest(&settings.cache.path));
    attach(cache, &stack, shared);
    Ok(Some(stack))
}

/// Attaches the read path `stack` to `cache`: the S3 front's large objects, the trees it serves,
/// and, when `packs-v2/` is on the file system of the cache (`shared`), the room each makes there
/// for the other: its evictor's and its entries no process has open for the cache
/// ([`LocalCache::share_room`], [`LocalCache::share_leftovers`]), and the cache's own eviction for
/// its admission, asked before a tree is refused for `enospc` ([`LocalCache::own_room`]). On
/// another file system neither room frees the other's bytes.
pub(super) fn attach(cache: &LocalCache, stack: &Stack, shared: bool) {
    cache.route_large(stack.large());
    cache.serve_trees(stack.served());
    if shared {
        cache.share_room(stack.room());
        cache.share_leftovers(stack.leftovers());
        stack.served().share_room(cache.own_room());
    }
}

/// The upstream of the read path over the cold store's client `s3`: with the update check's
/// objects in front of it on a node with a mount provider (`provider`), as the node has them in
/// front of its own upstream (`provider/check.rs`). The cache locates here a key it holds none of
/// whose GET found it large (a small one is the node's upstream's answer, where the check's
/// objects are in front too), and the tree of the check placed from its manifest is served from the
/// read path, so both find the check's objects in memory and in no store; every other key is the
/// cold store's.
pub(super) fn read_upstream(
    s3: Arc<S3Upstream>,
    provider: Option<&ContentAddressed>,
) -> Arc<dyn Upstream> {
    match provider {
        Some(content) => Arc::new(CheckObjects::new(s3, content)),
        None => s3,
    }
}

/// What the read path of `settings` needs of the file system `disk`, checked before it is started
/// (see the module); nothing for a node with no read path. A read path that shares the local
/// cache's budget (no `[cache]`) has no budget of its own to judge: the one budget,
/// `local_cache.budget`, is judged against the same file system by the local cache's start.
///
/// # Errors
/// [`InvalidFlags`] naming the key: `cache.root` (`local_cache.path` without `[cache]`) when
/// `packs-v2/` cannot be made or written there, `cache.budget` when the budgets do not fit the
/// file system.
pub(in crate::server) fn check(
    settings: &CacheSettings,
    disk: &dyn Disk,
) -> Result<(), InvalidFlags> {
    let Some(read) = &settings.read_path else {
        return Ok(());
    };
    let root_key = if read.shared {
        "local_cache.path"
    } else {
        "cache.root"
    };
    let packs = read.root.join(PACKS_DIR);
    let at = nearest(&packs);
    if !at.is_dir() {
        return Err(InvalidFlags(format!(
            "{root_key}: {} cannot be made: {} is not a directory",
            packs.display(),
            at.display()
        )));
    }
    let wanted = rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK;
    if let Err(why) = rustix::fs::access(at, wanted) {
        return Err(InvalidFlags(format!(
            "{root_key}: {} cannot be made or written: this user may not write in {} ({})",
            packs.display(),
            at.display(),
            std::io::Error::from(why)
        )));
    }
    if read.shared {
        return Ok(());
    }
    let total = match disk.space(at) {
        Ok(space) if space.total > 0 => space.total,
        Ok(_) => {
            unjudged("the file system reports a size of 0 bytes", at);
            return Ok(());
        }
        Err(why) => {
            unjudged(&format!("its size could not be read: {why}"), at);
            return Ok(());
        }
    };
    let shared = device(at) == device(nearest(&settings.cache.path));
    budgets(read, &settings.cache, shared, total, at)
}

/// Says on stderr that the budgets are not checked against the file system at `at`, and `why`.
fn unjudged(why: &str, at: &Path) {
    tracing::warn!(
        "tierstore: warning: the file system of cache.root at {}: {why}; cache.budget is not \
         checked against it",
        at.display()
    );
}

/// The nearest of `path` and the directories above it that exists: `/` at the last for an
/// absolute path, and the working directory for a relative one none of whose directories exists.
fn nearest(path: &Path) -> &Path {
    path.ancestors()
        .find(|at| at.exists())
        .unwrap_or(Path::new("."))
}

/// The device of the file system that holds `path`, if it can be read.
fn device(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.dev())
}

/// Whether the budgets fit a file system of `total` bytes at `at`, less `local.free_floor`
/// percent of it: `read.budget`, plus `local.budget` when `local.path` is on the same file
/// system (`shared`): two budgets on one file system are judged together. (A read path that
/// shares the local cache's budget is not judged here: [`check`].)
///
/// # Errors
/// [`InvalidFlags`] naming `cache.budget` when they do not.
pub(super) fn budgets(
    read: &ReadPath,
    local: &CacheConfig,
    shared: bool,
    total: u64,
    at: &Path,
) -> Result<(), InvalidFlags> {
    let (needed, what) = if shared {
        let what = format!(
            "{} bytes and local_cache.budget's {} bytes, whose path is on the same file system,",
            read.budget, local.budget
        );
        (read.budget.saturating_add(local.budget), what)
    } else {
        (read.budget, format!("{} bytes", read.budget))
    };
    if needed <= local.room(total) {
        return Ok(());
    }
    Err(InvalidFlags(format!(
        "cache.budget: {what} are more than the {total} bytes of the file system at {} less \
         local_cache.free_floor of {} percent",
        at.display(),
        local.free_floor
    )))
}

/// Builds the read path of `parts` and starts its loops, on the runtime of the caller.
///
/// # Errors
/// What the start could not do, named: making `packs-v2/`, starting the hash pool, a loop's
/// thread.
pub(crate) fn start(parts: StackParts) -> Result<Stack, String> {
    let budget = if parts.beside.is_some() {
        parts.budget
    } else {
        overlap_budget(parts.budget, &parts.legacy)
    };
    let client = Arc::new(super::fetch_budget::of(&parts.limits));
    let store = super::limits::store(&parts.root, parts.boot, &parts.limits)?;
    let store = Arc::new(store);
    if parts.keep_until_named {
        store.await_holds();
    }
    let leftovers = Arc::new(Leftovers::new(
        store.clone(),
        parts.disk.clone(),
        parts.root.clone(),
        parts.clock.clone(),
    ));
    let committer = Arc::new(Committer::new(CommitPolicy::default()));
    let commits = Arc::new(Wake::default());
    let committed = Arc::new(Committed::new(
        store.clone() as Arc<dyn EntryStore>,
        committer.clone(),
        commits.clone(),
    ));
    let entries: Arc<dyn EntryStore> = committed.clone();
    let timer = Arc::new(TokioTimer::new());
    let pool = HashPool::start(NonZeroUsize::MIN, timer.clone());
    let pool = pool.map_err(|error| format!("the hash pool of the new cache: {error}"))?;
    let registry = Metrics::new(VERSION);
    let cache = registry.node_cache().cache;
    let fetch = registry.fetch_engine(&FetchEngineConfig { drives: Vec::new() });
    let timed = Timed::new(client.clone(), timer.clone(), fetch.fetch.clone());
    let engine = Arc::new(FetchEngine::new(
        EngineParts {
            store: entries.clone(),
            upstream: parts.upstream.clone(),
            budget: Arc::new(timed),
            verifier: Arc::new(pool),
            timer,
            // The engine's dirty bytes and writeback stalls count into the node cache's families.
            cache_metrics: Some(cache.clone()),
        },
        engine_config(),
        &tokio::runtime::Handle::current(),
    ));
    super::fetch_limits::report_engine(crate::server::runtime::limits::manager(), &engine);
    let served_parts = ServedParts {
        entries: entries.clone(),
        store: store.clone(),
        committer: committer.clone(),
        engine: engine.clone(),
        upstream: parts.upstream.clone(),
        admission: Admission::new(
            entries.clone(),
            Arc::new(SpaceOf::new(parts.disk.clone(), &parts.root)),
            EvictConfig::new(budget),
            cache.clone(),
            parts.limits.clone(),
        ),
        fetch: fetch.fetch.clone(),
        #[cfg(target_os = "linux")]
        touches: registry.first_touch(),
        runtime: tokio::runtime::Handle::current(),
        clock: parts.clock.clone(),
    };
    // Linux serves the trees through the mount protocol to its FUSE front; macOS reads them in
    // this process, for its NFS front (5.6).
    #[cfg(target_os = "linux")]
    let served = Arc::new(
        ServedTrees::new(served_parts)
            .map_err(|error| format!("the trees of the new cache: {error}"))?,
    );
    #[cfg(not(target_os = "linux"))]
    let served = Arc::new(ServedTrees::in_process(served_parts));
    let exported = Exported {
        registry,
        fetch: fetch.fetch,
        copy: fetch.copy_generation,
        engine: engine.clone(),
        budget: client,
        store: store.clone(),
        seen: Mutex::new(Stats::default()),
    };
    let large = LargeObjects::new(LargeParts {
        engine,
        upstream: parts.upstream,
        store: entries.clone(),
        holder: FRONT,
    });
    let large = large
        .with_tags(parts.tags)
        .with_read_buffers(parts.read_buffers);
    let large = Arc::new(large);
    large.export(Arc::new(exported));
    let evicting = Arc::new(Evicting {
        root: parts.root,
        store: committed,
        packs: store.clone(),
        clock: parts.clock.clone(),
        budget: super::limits::DiskBudget::new(parts.limits, budget),
        beside: parts.beside,
        disk: parts.disk,
        free_floor: parts.free_floor,
        committer: committer.clone(),
        cache: cache.clone(),
        evictor: Mutex::new(None),
        served: served.clone(),
        leftovers: leftovers.clone(),
    });
    let room: Room = {
        // Weak: the cache that holds the room must not keep the store open past the stack.
        let evicting = Arc::downgrade(&evicting);
        Arc::new(move |free| {
            if let Some(evicting) = evicting.upgrade() {
                let _ = evicting.evict_for(free);
            }
        })
    };
    let is_evictor = evicting.take_lock(&mut None);
    let space = evicting.disk.space(&evicting.root);
    let at_start = (budget, parts.free_floor);
    super::limits::said_at_start(&cache, store.dir(), at_start, space, is_evictor);
    let passes = Arc::new(Wake::default());
    let committing = {
        let (committer, wake, clock) = (committer.clone(), commits.clone(), parts.clock);
        move || commit_loop(&committer, &wake, &*clock)
    };
    let passing = {
        let (evicting, wake, every) = (evicting.clone(), passes.clone(), parts.evict_every);
        move || evict_loop(&evicting, &wake, every)
    };
    let mut stack = Stack {
        large,
        store,
        #[cfg(test)]
        evicting,
        commits,
        passes,
        loops: Vec::new(),
        served,
        room,
        leftovers,
    };
    for (name, body) in [
        (
            "ts-commit",
            Box::new(committing) as Box<dyn FnOnce() + Send>,
        ),
        ("ts-evict", Box::new(passing)),
    ] {
        let spawned = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(body);
        stack
            .loops
            .push(spawned.map_err(|error| format!("the {name} thread: {error}"))?);
    }
    Ok(stack)
}

/// The committer's loop: a round when one is due, until the stop; then the last round.
fn commit_loop(committer: &Committer, wake: &Wake, clock: &dyn Clock) {
    let mut stop = false;
    while !stop {
        stop = wake
            .wait(Duration::from_millis(CommitPolicy::default().interval_ms))
            .stop;
        say_round(committer.commit_due(clock.now_ms()));
    }
    say_round(Some(committer.commit_now()));
}

/// Says on stderr which entries a round could not commit (the next round tries them again).
pub(in crate::server) fn say_round(round: Option<tierstore_journal::CommitRound>) {
    for (pack, error) in round.map(|round| round.failed).unwrap_or_default() {
        tracing::warn!("tierstore: new cache: committing {pack:?}: {error}");
    }
}

/// The evictor's loop: a pass every `every`, until the stop.
fn evict_loop(evicting: &Evicting, wake: &Wake, every: Duration) {
    let mut stop = false;
    while !stop {
        stop = wake.wait(every).stop;
        let _ = evicting.pass();
    }
}

impl Stack {
    /// The S3 front's path for large objects over this read path.
    #[must_use]
    pub(crate) fn large(&self) -> Arc<LargeObjects> {
        self.large.clone()
    }

    /// The trees the mount provider serves over this read path.
    #[must_use]
    pub(in crate::server) fn served(&self) -> Arc<ServedTrees> {
        self.served.clone()
    }

    /// The room the evictor makes on the file system of `packs-v2/` for a writer beside it: a
    /// pass, with the free bytes the writer needs in place of the floor when that is more
    /// (`Evicting::evict_for`). It does nothing once the stack is gone, or while this process is
    /// not the evictor.
    #[must_use]
    pub(in crate::server) fn room(&self) -> Room {
        self.room.clone()
    }

    /// The room the entries of `packs-v2/` that no process has open leave on its file system for a
    /// fill beside it refused for space: called with the free bytes the fill needs, it removes them
    /// until those are free, or none is left ([`Leftovers::room`]), whether or not this process is
    /// the evictor. It does nothing once the stack is gone.
    #[must_use]
    pub(in crate::server) fn leftovers(&self) -> Room {
        // Weak: the cache that holds the room must not keep the store open past the stack.
        let leftovers = Arc::downgrade(&self.leftovers);
        Arc::new(move |free| {
            if let Some(leftovers) = leftovers.upgrade() {
                let _ = leftovers.room(free);
            }
        })
    }

    /// The target of a pass of the evictor now ([`Evicting::target`]).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn target(&self) -> u64 {
        self.evicting.target()
    }

    /// The budget of `packs-v2/`: `cache.budget`, or half of it during the overlap.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn budget(&self) -> u64 {
        self.evicting.budget.full()
    }

    /// Whether this process holds the evictor lock.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_evictor(&self) -> bool {
        locked(&self.evicting.evictor).is_some()
    }

    /// One pass of the evictor now, as its loop runs them: `None` when this process could not
    /// take the lock.
    #[cfg(test)]
    pub(crate) fn pass(&self) -> Option<EvictReport> {
        self.evicting.pass()
    }

    /// The entry store, unwrapped.
    #[cfg(test)]
    pub(crate) fn store(&self) -> &Arc<InProcStore> {
        &self.store
    }

    /// The listings of the store's entries the evictor has taken.
    #[cfg(test)]
    pub(crate) fn scans(&self) -> u64 {
        self.evicting.store.scans()
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        self.commits.stop();
        self.passes.stop();
        for handle in self.loops.drain(..) {
            let _ = handle.join();
        }
        // A fold that fails leaves the entry's journal as it was, and the next start replays it.
        let _ = self.store.close();
    }
}

/// The evictor, once this process holds the lock.
struct Evicting {
    root: PathBuf,
    store: Arc<Committed<dyn EntryStore>>,
    /// The same store unwrapped: its closed entries, which `store` does not list.
    packs: Arc<InProcStore>,
    clock: Arc<dyn Clock>,
    /// The budget of `packs-v2/`, and of the cache's bytes on the manager, which each pass moves.
    budget: super::limits::DiskBudget,
    /// What the local cache holds, when `budget` is its own too.
    beside: Option<Held>,
    disk: Arc<dyn Disk>,
    free_floor: u8,
    /// The node's committer, whose pending cells a pass commits first.
    committer: Arc<Committer>,
    cache: Arc<Cache>,
    evictor: Mutex<Option<Evictor>>,
    /// The trees served over the store: once they are handed over, each pass lets go of the
    /// entries nothing uses any more (`served/hand.rs`).
    served: Arc<ServedTrees>,
    /// The entries no process has open, which a pass that cannot take the lock still removes.
    leftovers: Arc<Leftovers>,
}

impl Evicting {
    /// The bytes the entries of this process's store take: the cells of the open ones `infos`
    /// lists, each a whole cell, and the files of the closed ones.
    fn used_of(&self, infos: &[EntryInfo]) -> u64 {
        let cells: u64 = infos.iter().map(|info| info.counts.used()).sum();
        cells
            .saturating_mul(tierstore_evict::CELL_BYTES)
            .saturating_add(self.packs.closed_bytes())
    }

    /// What a pass brings the store down to, for the floor alone: [`target_of`](Self::target_of)
    /// what the store takes now.
    #[cfg(test)]
    fn target(&self) -> u64 {
        self.target_of(self.used_of(&self.store.entries()), self.lacking(0))
    }

    /// What a pass brings a store that takes `used` bytes down to, on a file system that lacks
    /// `lacking` bytes of the free space kept ([`lacking`](Self::lacking)): the budget (less what
    /// the local cache holds, when the two share it), less what is lacking, and never more than
    /// the store takes less that. A file system whose space cannot be read lacks nothing, and is
    /// judged by the budget alone.
    fn target_of(&self, used: u64, lacking: u64) -> u64 {
        let full = self.budget.full();
        let budget = self
            .beside
            .as_ref()
            .map_or(full, |held| full.saturating_sub(held()));
        if lacking == 0 {
            return budget;
        }
        budget.min(used.saturating_sub(lacking))
    }

    /// What the file system of the root lacks of `free_floor` percent of its size free, or of
    /// `free` bytes when that is more: 0 when it cannot be read.
    fn lacking(&self, free: u64) -> u64 {
        self.disk.space(&self.root).map_or(0, |space| {
            let floor = percent_of(space.total, self.free_floor).max(free);
            floor.saturating_sub(space.free)
        })
    }

    /// Takes the evictor lock if this process does not hold it yet, removing what the entries
    /// left by an earlier process take past the target when it does: whether it holds it now.
    /// The listing of the store's entries it takes to count the use is left in `infos`.
    fn take_lock(&self, infos: &mut Option<Vec<EntryInfo>>) -> bool {
        let mut evictor = locked(&self.evictor);
        if evictor.is_some() {
            return true;
        }
        let Ok(lock) = EvictorLock::acquire(&self.root) else {
            return false;
        };
        let left = self.packs.count_left();
        let used = self.used_of(infos.get_or_insert_with(|| self.store.entries()));
        let target = self.target_of(used, self.lacking(0));
        let removed = self.packs.remove_closed(used.saturating_sub(target));
        tracing::info!(
            "tierstore: new cache: the evictor, after removing {} entries no process had open \
             ({} bytes), of {} more an earlier process left that it counted ({} bytes)",
            removed.entries,
            removed.bytes,
            left.entries,
            left.bytes
        );
        *evictor = Some(Evictor::new(
            self.store.clone(),
            lock,
            self.clock.clone(),
            Arc::new(SleepPause),
            // No grace window (see the module).
            EvictConfig {
                grace_ms: 0,
                ..EvictConfig::new(self.budget.full())
            },
            self.cache.clone(),
        ));
        true
    }

    /// One pass: the let-go of the entries nothing uses any more, every one once the served trees
    /// are handed over, dropped with no fold (an entry a fill or a read still used at the
    /// hand-over is let go by the first pass after; `served/hand.rs`), and before, the least
    /// recently used past [`KEEP_OPEN`], at most [`LET_GO_PER_PASS`] of them; then the eviction of [`evict_for`](Self::evict_for), for the
    /// floor alone, after which `tierstore_closed_bytes` is set. Its commit comes first so that no
    /// round of the committer writes the journal of an entry the pass removed, which would be left
    /// without its data. An entry let go of keeps its files, and is counted closed until it is
    /// opened again or removed.
    ///
    /// Before the hand-over the pass keeps [`KEEP_OPEN`] entries rather than none: each let-go is
    /// a fold of the entry's journal (a snapshot written and synced), and the next use of the pack
    /// opens it again and replays its journal; a pack in use now and then would be closed and
    /// opened again every second.
    fn pass(&self) -> Option<EvictReport> {
        if self.served.is_handed() {
            self.served.let_go();
        } else {
            self.served.let_go_past(KEEP_OPEN, LET_GO_PER_PASS);
        }
        let report = self.evict_for(0);
        let closed = self.packs.closed_bytes();
        self.cache.closed_bytes.set((), closed as f64);
        report
    }

    /// The eviction of a pass, with `free` the bytes the file system is to have free (0: the floor
    /// alone): the lock if it is not held yet (without it, only the entries no process has open are
    /// removed, for what the file system lacks: [`Leftovers::bytes`]), then the cells published so
    /// far committed, then the closed entries removed, oldest first, those of the packs a hold
    /// names kept ([`InProcStore::remove_closed`]), for what the store takes past the
    /// target (and at least what the file system lacks of the free space kept), then the open
    /// entries evicted down to what the closed ones left leave of the target. One at a time: the
    /// pass of the loop and the room a writer asks for each hold the evictor for the whole of it.
    /// The store's entries are listed once, for the count of the use and the eviction both.
    fn evict_for(&self, free: u64) -> Option<EvictReport> {
        let mut infos = None;
        if !self.take_lock(&mut infos) {
            // Not the evictor (the other side of a hand-over holds the lock): the entries no
            // process has open still give way for the free space kept.
            let _ = self.leftovers.bytes(self.lacking(free));
            return None;
        }
        say_round(Some(self.committer.commit_now()));
        let evictor = locked(&self.evictor);
        let infos = infos.unwrap_or_else(|| self.store.entries());
        let (used, lacking) = (self.used_of(&infos), self.lacking(free));
        let target = self.budget.follow(self.target_of(used, lacking));
        let wanted = used.saturating_sub(target).max(lacking);
        let removed = self.packs.remove_closed(wanted);
        if lacking > 0 && removed.entries > 0 {
            tracing::info!(
                "tierstore: new cache: removed {} entries no process had open ({} bytes), \
                 {lacking} bytes short of the free space kept",
                removed.entries,
                removed.bytes
            );
        }
        // The closed entries left take the volume still: the open entries get what they leave of
        // the target. What the pass wanted and could not remove of them cannot go (another process
        // has them open; or a hold keeps them, which its hold counts too), nor can the cells in
        // flight.
        let left = self.packs.closed_bytes();
        let stuck = wanted.saturating_sub(removed.bytes).min(left);
        self.budget
            .cannot_go(stuck.saturating_add(in_flight(&infos)));
        let open = target.saturating_sub(left);
        evictor.as_ref()?.evict_from(open, infos).ok()
    }
}

/// The bytes of the cells of `infos` being fetched or rechecked: the evictor lets none of them go.
fn in_flight(infos: &[EntryInfo]) -> u64 {
    let cells: u64 = infos
        .iter()
        .map(|info| u64::from(info.counts.claimed) + u64::from(info.counts.recheck))
        .sum();
    cells.saturating_mul(tierstore_evict::CELL_BYTES)
}

/// The families of the read path's registry, with the engine's and the budget's counts copied
/// into them each time they are shown.
pub(crate) struct Exported {
    registry: Metrics,
    fetch: Arc<Fetch>,
    copy: Arc<CopyGeneration>,
    engine: Arc<FetchEngine>,
    budget: Arc<FetchBudget>,
    /// The entry store, for its open entries against their bound.
    store: Arc<InProcStore>,
    /// The engine's counts at the last time they were copied.
    seen: Mutex<Stats>,
}

/// The kinds of GET of the engine, with the label of each.
const KINDS: [(GetKind, GetLabel); 4] = [
    (GetKind::GridPart, GetLabel::GridPart),
    (GetKind::DemandSub, GetLabel::DemandSubRange),
    (GetKind::Retry, GetLabel::Retry),
    (GetKind::Hedge, GetLabel::Hedge),
];

impl Exported {
    /// The text of the families, without `tierstore_build_info`, which the page has already.
    pub(crate) fn render(&self) -> String {
        self.copy_counts();
        let text = self.registry.render();
        let mut out = String::with_capacity(text.len());
        let build_info = "tierstore_build_info";
        for line in text.lines() {
            let name = line
                .strip_prefix("# HELP ")
                .or_else(|| line.strip_prefix("# TYPE "))
                .unwrap_or(line);
            let family = name.split(['{', ' ']).next().unwrap_or_default();
            if family != build_info {
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push_str(&super::wants_text::render(&self.engine.stats()));
        out.push_str(&super::entries_open::render(self.store.open_counts()));
        out
    }

    /// Adds to the counters what the engine counted since the last time, and sets the gauges of
    /// the budget.
    fn copy_counts(&self) {
        let mut seen = locked(&self.seen);
        let now = self.engine.stats();
        for (kind, label) in KINDS {
            let more = now.gets(kind).saturating_sub(seen.gets(kind));
            self.fetch.gets_total.add(label, more);
        }
        let fetched = now.bytes_fetched.saturating_sub(seen.bytes_fetched);
        self.fetch.bytes_fetched_total.add((), fetched);
        let mismatched = now
            .copy_generation_mismatch
            .saturating_sub(seen.copy_generation_mismatch);
        self.copy
            .store_copy_generation_mismatch_total
            .add((), mismatched);
        *seen = now;
        super::budget_shown::show(&self.fetch, &self.budget);
    }
}
