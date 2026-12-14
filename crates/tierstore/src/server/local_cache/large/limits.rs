//! The read path's part of the process's resource limits (`tierstore-limits`): its entry store
//! made to charge its entries on the process's manager, which adopts the resources they are
//! charged so that `/metricz` shows their accounts whole (`server/limits.rs`); the budget of the
//! cache's bytes on that manager ([`DiskBudget`]), which the evictor's passes move, said on
//! stderr when it moves by more than one percent; the evictor made the shedder of those bytes on
//! that manager ([`shed_disk`]); the line the start says of the budget, the free floor and the
//! volume ([`said_at_start`]); and the budget of `packs-v2/` beside the layout of the release
//! before; and what each pass of the evictor does of the open entries before the hand-over
//! ([`relieve`]).
//!
//! The cache's bytes are one more criterion of the manager's: when what its account holds (the
//! cells of the open entries and the files of the closed ones) passes 90 percent of the budget,
//! the manager's sweep has the evictor let go of them down to 80 percent, the closed entries
//! first, then the least recently used open ones, then the coldest cells of held ones; under that
//! a pass commits, removes and evicts nothing. The free floor moves the budget: a file system
//! short of it lowers the budget by what it lacks, so the marks move with it. A writer beside the
//! cache that needs room asks the manager too, which makes it through the same evictor.
//!
//! The store has no bound of the count of its open entries: an entry nothing uses stays open
//! (its data file's descriptors, its lock and the memory of its cells) until the budget of
//! descriptors or memory passes the manager's high mark, where the manager's sweep lets go of the
//! least recently used down to its low mark, with no fold; an open that does not fit makes room
//! the same way, or is refused with the budget's numbers when every entry is in use. A count kept
//! open when unused (1024 entries before) closed and opened again every second the packs a node
//! used now and then, and a ceiling of the count (1,536) refused the opens of two large mounts.
//! macOS's figure of 10,240 descriptors is not a limit of open files: it is a range check of
//! `posix_spawn`, which the server does not call once its cache opens entries (the mount commands
//! run from the command helper, `treefs/nfs/helper.rs`, which the server forks and executes; the
//! boot id is read through `sysctl`, `boot_source.rs`; the names of users and groups are looked up
//! only while the configuration is read, `treefs/groups.rs`; and a hand-over replaces the process,
//! `handoff/exec.rs`). What the count kept open also did, keep journals short and the hand-over's
//! drop with no fold cheap to replay, the background fold does: an entry nothing uses that has
//! been idle for the idle age, or whose journal is long, is folded in place
//! ([`InProcStore::fold_idle`]).

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tierstore_entry::inproc::InProcStore;
use tierstore_journal::BootId;
use tierstore_limits::{Manager, Resource};
use tierstore_metrics::Cache;

use super::pass::Evicting;
use super::stack::LEGACY_DIRS;
use crate::server::local_cache::disk::Space;
use crate::server::local_cache::percent_of;

/// The resources the entries of the read path are charged: the descriptors and the memory each
/// open entry holds, and the cache's bytes of its cells and of the closed entries' files.
pub(super) const RESOURCES: [Resource; 3] =
    [Resource::Descriptors, Resource::Memory, Resource::CacheDisk];

/// The process's manager, the one the read path's entries are charged on.
pub(crate) fn process() -> Manager {
    crate::server::runtime::limits::manager().clone()
}

/// The most entries one pass folds in the background ([`relieve`]): each fold is a snapshot
/// written and synced, run out of the map of entries, so no open of the read path waits for it but
/// an open of that same pack; the cap bounds the time a pass spends on folds before its commit and
/// its eviction, so a backlog (thousands of entries idle at once) is folded over passes.
pub(crate) const FOLD_PER_PASS: usize = 64;

/// The entry store of the read path at `root`, in the boot `boot`, with no bound of its own on the
/// count of open entries, charging its entries on `limits`, which adopts each of [`RESOURCES`]: an
/// open is bounded by the budgets of descriptors and memory of `limits` (module docs), and the
/// holds of the mounts by that of `cache_disk`, an account of holds (`Manager::count_holds`: its in
/// use is the groups held, its limit the low mark of its budget less what cannot go).
///
/// # Errors
/// The store's own, named: `packs-v2/` could not be made.
pub(super) fn store(
    root: &Path,
    boot: Option<BootId>,
    limits: &Manager,
) -> Result<InProcStore, String> {
    let store = InProcStore::new(root, boot).map_err(|error| format!("the new cache: {error}"))?;
    limits.count_holds(Resource::CacheDisk);
    for resource in RESOURCES {
        limits.adopt(resource);
    }
    Ok(store.with_limits(limits.clone()))
}

/// What a pass of the evictor before the hand-over does of the open entries of `store` (module
/// docs): the sweep of its manager, which lets go of the least recently used unused items of any
/// budget past its high mark down to its low mark (with no fold), then the background fold, at
/// `now_ms` on the evictor's clock, of at most [`FOLD_PER_PASS`] entries due. An entry whose fold
/// fails is let go of, with no fold, and its next open replays its files; the failure is said on
/// stderr.
pub(super) fn relieve(store: &InProcStore, now_ms: u64) {
    let _ = store.limits().sweep();
    if let Err(why) = store.fold_idle(now_ms, FOLD_PER_PASS) {
        tracing::warn!(
            "tierstore: new cache: an entry nothing used was not folded, and was let go of (its \
             next open replays its files): {why}"
        );
    }
}

/// `budget`, or half of it while the layout of the release before under `legacy` holds a file.
#[must_use]
pub(crate) fn overlap_budget(budget: u64, legacy: &Path) -> u64 {
    let overlap = LEGACY_DIRS
        .iter()
        .any(|dir| holds_a_file(&legacy.join(dir)));
    if overlap { budget / 2 } else { budget }
}

/// Whether `dir`, or a directory under it, holds anything that is not a directory. Links are
/// not followed.
fn holds_a_file(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            holds_a_file(&entry.path())
        } else {
            true
        }
    })
}

/// The budget of the cache's bytes ([`Resource::CacheDisk`]) on the manager the read path's entries
/// are charged on: the budget of `packs-v2/` at the start (halved during the overlap, the whole of
/// `local_cache.budget` when the two share it), then, at each pass of the evictor, its target:
/// that budget, less what the local cache beside holds when the two share it, less what the file
/// system lacks of its free floor; the manager's marks are thousandths of it. A move of more than
/// one percent of the budget last said is said on stderr. What the mounts hold of it is admitted
/// against its low mark less what the evictor last found cannot be let go of and no hold covers
/// ([`DiskBudget::cannot_go`]).
pub(super) struct DiskBudget {
    limits: Manager,
    /// The budget of `packs-v2/` at the start.
    full: u64,
    /// The budget last said on stderr (the start's line said the first).
    said: AtomicU64,
    /// Whether the evictor said what cannot go since the last pass ([`DiskBudget::end_pass`]).
    measured: AtomicBool,
    /// What it last said cannot go.
    stuck: AtomicU64,
}

impl DiskBudget {
    /// The budget `full` of the cache's bytes, set on `limits` now.
    pub(super) fn new(limits: Manager, full: u64) -> Self {
        limits.set_budget(Resource::CacheDisk, full);
        Self {
            limits,
            full,
            said: AtomicU64::new(full),
            measured: AtomicBool::new(false),
            stuck: AtomicU64::new(0),
        }
    }

    /// The budget of `packs-v2/` at the start.
    pub(super) fn full(&self) -> u64 {
        self.full
    }

    /// What the account of the cache's bytes holds now: the cells of the open entries and the
    /// files of the closed ones.
    pub(super) fn held(&self) -> u64 {
        self.limits.held(Resource::CacheDisk)
    }

    /// The manager the budget is on.
    pub(super) fn manager(&self) -> &Manager {
        &self.limits
    }

    /// Sets the budget to `target`, the target of a pass or of a room asked, and says it on
    /// stderr when it is more than one percent away from the budget last said: `target`.
    pub(super) fn follow(&self, target: u64) -> u64 {
        self.limits.set_budget(Resource::CacheDisk, target);
        let said = self.said.load(Ordering::Acquire);
        if moved(said, target) {
            self.said.store(target, Ordering::Release);
            tracing::info!(
                "tierstore: new cache: the budget of its bytes is now {target} bytes, was {said} \
                 bytes (of {} at the start)",
                self.full
            );
        }
        target
    }
}

/// Makes `evicting`, the evictor of the read path, the shedder of the cache's bytes on the manager
/// its budget is on (module docs): asked by the manager's sweep once they pass the high mark, and
/// for the room a request of them lacks. The manager keeps it weak, so it never keeps the read
/// path alive.
pub(super) fn shed_disk(evicting: &Arc<Evicting>) {
    let shedder = Arc::downgrade(evicting);
    evicting
        .budget
        .manager()
        .shed_with(Resource::CacheDisk, shedder);
}

impl DiskBudget {
    /// Says what the evictor found of the cache's bytes that cannot be let go of and no hold
    /// covers, `bytes`: the closed entries it wanted to remove and could not (another process has
    /// them open, or a hold keeps them), and the cells being fetched or rechecked. What a hold
    /// covers is counted here too, so the held limit errs low. The held limit is lowered by it
    /// (`Manager::set_cannot_go`).
    pub(super) fn cannot_go(&self, bytes: u64) {
        self.stuck.store(bytes, Ordering::Release);
        self.measured.store(true, Ordering::Release);
        self.limits.set_cannot_go(Resource::CacheDisk, bytes);
    }

    /// Ends a pass of the evictor: when the evictor let go of nothing since the last (the bytes
    /// were at or under the high mark, so nothing had to go), what it last said cannot go is
    /// said to be nothing, so that an entry stuck then and freed since (its holder ended) lowers
    /// the held limit no longer. Not while the sweep of the cache's bytes backs off: then the
    /// evictor was not asked because nothing changed since it measured, and its measure stands
    /// (said to be nothing, it would raise the held limit and end the back-off, every other pass).
    /// What it measured changes only with what ends the back-off already: a holder's end (a
    /// release), the other process of a hand-over gone (the share), cells landing (a charge).
    pub(super) fn end_pass(&self) {
        if !self.measured.swap(false, Ordering::AcqRel)
            && self.stuck.load(Ordering::Acquire) > 0
            && !self.limits.row(Resource::CacheDisk).sweep_stuck
        {
            self.cannot_go(0);
            self.measured.store(false, Ordering::Release);
        }
    }
}

/// Whether `to` is more than one percent of `from` away from it.
fn moved(from: u64, to: u64) -> bool {
    u128::from(from.abs_diff(to)) * 100 > u128::from(from)
}

/// Sets the gauges of the budget of `packs-v2/` and of the free floor its evictor keeps
/// (`cache_budget_bytes`, `cache_free_floor_ratio`): the start's, before the evictor's first take.
pub(super) fn gauges_at_start(cache: &Cache, (budget, floor): (u64, u8)) {
    cache.cache_budget_bytes.set((), budget as f64);
    cache
        .cache_free_floor_ratio
        .set((), f64::from(floor) / 100.0);
}

/// Sets the gauges of the budget of `packs-v2/` at `dir` and of the free floor its evictor keeps
/// ([`gauges_at_start`]), and says both at the start on stderr, with
/// the floor in bytes of the volume `space` (what the file system of the root says: its size and
/// its free bytes, or why it could not be read) and whether this process is the evictor.
pub(super) fn said_at_start(
    cache: &Cache,
    dir: &Path,
    (budget, floor): (u64, u8),
    space: io::Result<Space>,
    is_evictor: bool,
) {
    gauges_at_start(cache, (budget, floor));
    tracing::info!(
        "tierstore: new cache at {}: budget {budget} bytes, free floor {floor} percent of the \
         file system ({}), evictor: {is_evictor}",
        dir.display(),
        volume(space, floor)
    );
}

/// The volume of the start's line: the floor of `floor` percent in bytes, the size and the free
/// bytes of the file system, or why they could not be read.
fn volume(space: io::Result<Space>, floor: u8) -> String {
    match space {
        Ok(space) => format!(
            "{} bytes of a volume of {} bytes, {} free",
            percent_of(space.total, floor),
            space.total,
            space.free
        ),
        Err(why) => format!("the size of the volume could not be read: {why}"),
    }
}
