//! The directories the kernel was told of, on a resource manager (`tierstore-limits`): each holds a
//! lease of one [`Resource::PutDirs`] on the manager's one list, whose stamp is the order of its
//! namings (a count of them, not a time, so that two namings in one millisecond are in order). The
//! manager's budget of put directories is [`MOST_PUT_DIRS`]; its sweep and its room-making ask the
//! put directory, as the kind of these items, which directories are in use (those that may not go,
//! `space_dirs.rs`) and let go of the others into the record of those let go of (`let_go.rs`).
//!
//! Every lease is charged with the lock `state` held, where a new directory reads whether the
//! budget is full from the manager's numbers, which runs no callback. At the bound it drops the
//! lock, since the kind's answers take it again, has the manager make room once
//! ([`Manager::make_room`]) and tries one reservation ([`Manager::try_reserve`], which counts a
//! refusal), then charges its lease with the lock taken again before the reservation ends. Room made for a new directory at the bound lets go of one
//! directory at most: the first that may go among the [`MOST_LOOKED_AT`] the manager hands over
//! first, those that may not go being named again so that the next room-making looks past them.
//! What the manager counts in use is the directories that hold a name, from the store's count of
//! the names of each directory, read by a sweep alone: no request asks each directory whether it
//! may go.

use std::any::Any;
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use tierstore_limits::{Charge, ItemRef, Kind, KindId, LetGo, Manager, Reservation, Resource};

use super::super::bounds::MOST_PUT_DIRS;
use super::dirs::MOST_LOOKED_AT;
use super::{Dir, PutSpace};
use crate::server::treefs::locked;

/// What the manager's list finds a directory by: its inode number. The table's entry holds it, so
/// the list's weak handle to it ends with the entry.
#[derive(Debug)]
pub(super) struct Told {
    ino: u64,
}

/// The strong hold of a directory's [`Told`], as the manager's list takes its weak handle.
pub(super) type Handle = Arc<dyn Any + Send + Sync>;

/// The manager of the put directory, and its kind of item.
pub(super) struct Limits {
    pub(super) manager: Manager,
    kind: KindId,
    /// The namings of directories since the start: the stamps of their leases.
    ticks: AtomicU64,
    /// The store's count of the directories that stopped holding a name, when a sweep last read
    /// it.
    emptied: AtomicU64,
    /// The kind's answers given, and how many of them found the lock `state` held, for the tests
    /// of the lock order.
    #[cfg(test)]
    pub(super) answers: (AtomicU64, AtomicU64),
    /// The directories asked whether they may go, for the tests of who asks.
    #[cfg(test)]
    pub(super) asked: AtomicU64,
}

/// Where the room-making for a new directory at the bound is, on the thread that makes it (the
/// manager asks the kind on that thread): how many directories it looked at, and whether one went.
#[derive(Clone, Copy, Debug, Default)]
struct Room {
    looked: usize,
    gone: bool,
}

thread_local! {
    static ROOM: Cell<Option<Room>> = const { Cell::new(None) };
}

/// The charge of one directory told of.
fn one() -> Charge {
    Charge::of(Resource::PutDirs, 1)
}

impl Limits {
    /// The manager of the put directory `space`, with a budget of [`MOST_PUT_DIRS`] put
    /// directories: a crossing of its high mark wakes the sweep's thread.
    pub(super) fn new(space: &Weak<PutSpace>) -> Self {
        let wake = Weak::clone(space);
        let manager = Manager::builder()
            .budget(Resource::PutDirs, MOST_PUT_DIRS as u64, "MOST_PUT_DIRS")
            .on_pressure(Arc::new(move |_: Resource| {
                let _ = wake.upgrade().map(|space| space.wake_sweep());
            }))
            .build();
        manager.adopt(Resource::PutDirs);
        let kind = manager.register_kind(Arc::new(Dirs {
            space: Weak::clone(space),
        }));
        tracing::info!(
            "tierstore fs: the put directory tells the kernel of {MOST_PUT_DIRS} directories at \
             most (MOST_PUT_DIRS)"
        );
        Self {
            manager,
            kind,
            ticks: AtomicU64::new(0),
            emptied: AtomicU64::new(0),
            #[cfg(test)]
            answers: (AtomicU64::new(0), AtomicU64::new(0)),
            #[cfg(test)]
            asked: AtomicU64::new(0),
        }
    }

    /// The stamp of the next naming.
    fn tick(&self) -> u64 {
        self.ticks.fetch_add(1, Ordering::AcqRel) + 1
    }
}

impl PutSpace {
    /// The directory `ino` at `path`, told of now at `ms`: on the manager's list, charged one put
    /// directory whatever the budget (a directory told of is never refused).
    pub(super) fn told(
        &self,
        ino: u64,
        path: String,
        (lookups, made): (Option<u64>, bool),
        ms: u64,
    ) -> Dir {
        let item: Handle = Arc::new(Told { ino });
        // The stamp of the next naming, not taken: a naming of it at once (every stamp is taken
        // with the lock `state` held) leaves its stamp at its key, so the list meets it only once.
        let stamp = self.limits.ticks.load(Ordering::Acquire) + 1;
        let lease =
            self.limits
                .manager
                .register(self.limits.kind, Arc::downgrade(&item), one(), stamp);
        Dir {
            path,
            lookups,
            made,
            ms,
            lease,
            _told: item,
        }
    }

    /// Notes that a request names `dir` at `ms`.
    pub(super) fn name(&self, dir: &mut Dir, ms: u64) {
        dir.lease.touch(self.limits.tick());
        dir.ms = ms;
    }

    /// Whether the directories told of hold the whole budget, read from the manager's numbers with
    /// the lock `state` held: a read under the manager's own lock, which runs no callback, charges
    /// nothing and counts no refusal.
    pub(super) fn full(&self) -> bool {
        let row = self.limits.manager.row(Resource::PutDirs);
        row.held >= row.budget
    }

    /// Runs `room` on the manager as the room-making for one new directory at the bound (see the
    /// module), with no lock of the put directory held.
    fn at_bound<T>(&self, room: impl FnOnce(&Manager) -> T) -> T {
        ROOM.with(|at| at.set(Some(Room::default())));
        let made = room(&self.limits.manager);
        ROOM.with(|at| at.set(None));
        made
    }

    /// Reserves one directory at the bound, room made once first: none when it still does not fit
    /// (the directories that may go were not among those looked at), which the manager counts as
    /// one refusal. The reservation holds the room until the directory's own lease is charged.
    pub(super) fn reserve_one(&self) -> Option<Reservation> {
        self.at_bound(|manager| {
            let _ = manager.make_room(&one());
            manager.try_reserve(&one()).ok()
        })
    }

    /// Makes room for one directory at the bound, refusing nothing: for one the record of those let
    /// go of gives back, which is told of over the bound when none may go.
    pub(super) fn make_room_for_one(&self) {
        let _ = self.at_bound(|manager| manager.make_room(&one()));
    }

    /// The most directories the kernel is told of: the manager's budget.
    pub(super) fn most_dirs(&self) -> u64 {
        self.limits.manager.row(Resource::PutDirs).budget
    }

    /// The manager's sweep, which lets go of the least recently named directories that may go from
    /// above the high mark down to the low mark: how many it let go of. A directory that stopped
    /// holding a name since the last sweep may go now, so the manager hears so first (it scans a
    /// resource whose last pass let go of nothing again only once something may have changed).
    pub(super) fn sweep_limits(&self) -> u64 {
        let (_, emptied) = self.store.dirs_named();
        if self.limits.emptied.swap(emptied, Ordering::AcqRel) != emptied {
            self.limits.manager.note_unused();
        }
        self.limits.manager.sweep().let_go
    }

    /// Whether the directory `ino` (none: one gone) is in use: whether it may not go. At the bound,
    /// once one went or past the [`MOST_LOOKED_AT`] first, every other is; one that may not go is
    /// named again then, so that the next room-making looks past it.
    pub(super) fn dir_in_use(&self, ino: Option<u64>) -> bool {
        #[cfg(test)]
        self.probe();
        let mut room = ROOM.with(Cell::get);
        if let Some(at) = room.as_mut() {
            if at.gone || at.looked >= MOST_LOOKED_AT {
                return true;
            }
            at.looked += 1;
            ROOM.with(|cell| cell.set(room));
        }
        let state = locked(&self.state);
        let Some(dir) = ino.and_then(|ino| state.dirs.get(&ino)) else {
            return true;
        };
        let kept = !self.may_let_go(dir);
        if kept && room.is_some() {
            dir.lease.touch(self.limits.tick());
        }
        kept
    }

    /// Lets go of the directories `inos` (none: one gone) that may go: what became of each.
    pub(super) fn let_go_dirs(&self, inos: impl Iterator<Item = Option<u64>>) -> Vec<LetGo> {
        #[cfg(test)]
        self.probe();
        let now = self.clock.now();
        let mut state = locked(&self.state);
        inos.map(|ino| {
            let gone = ino.is_some_and(|ino| self.try_let_go(&mut state, ino, now));
            let room = ROOM.with(Cell::get);
            if gone && room.is_some() {
                state.dirs_let_go_full += 1;
                ROOM.with(|cell| cell.set(room.map(|at| Room { gone: true, ..at })));
            }
            if gone { LetGo::Gone } else { LetGo::Busy }
        })
        .collect()
    }

    /// What the manager's census counts in use: the directories that hold a name, at most all of
    /// them. Fewer than are: those above them and those that lead to a prefix are in use too, and
    /// only the sweep asks each directory.
    fn census(&self) -> u64 {
        let (named, _) = self.store.dirs_named();
        let held = locked(&self.state).dirs.len();
        named.min(held) as u64
    }

    /// Sets the most directories the kernel is told of (the manager's budget), for the tests that
    /// reach it.
    #[cfg(test)]
    pub(super) fn bound_dirs(&self, most: usize) {
        self.limits
            .manager
            .set_budget(Resource::PutDirs, most as u64);
    }

    /// The manager's numbers of the put directories, for the tests.
    #[cfg(test)]
    pub(super) fn dirs_row(&self) -> tierstore_limits::Row {
        self.limits.manager.row(Resource::PutDirs)
    }

    /// Counts an answer of the kind, and whether the lock `state` was held when it was asked.
    #[cfg(test)]
    fn probe(&self) {
        let held = u64::from(self.state.try_lock().is_err());
        let _ = self.limits.answers.0.fetch_add(1, Ordering::AcqRel);
        let _ = self.limits.answers.1.fetch_add(held, Ordering::AcqRel);
    }
}

/// The put directory, as the manager's kind of its directories.
struct Dirs {
    space: Weak<PutSpace>,
}

/// The inode number of the directory of `item`, while it is told of.
fn ino(item: &ItemRef) -> Option<u64> {
    item.get::<Told>().map(|told| told.ino)
}

impl Kind for Dirs {
    fn in_use(&self, item: &ItemRef, _: Resource) -> bool {
        self.space
            .upgrade()
            .is_none_or(|space| space.dir_in_use(ino(item)))
    }

    fn let_go(&self, items: &[ItemRef], _: Resource) -> Vec<LetGo> {
        self.space
            .upgrade()
            .map_or_else(Vec::new, |space| space.let_go_dirs(items.iter().map(ino)))
    }

    fn census(&self, _: Resource) -> Charge {
        self.space.upgrade().map_or(Charge::EMPTY, |space| {
            Charge::of(Resource::PutDirs, space.census())
        })
    }

    fn max_per_pass(&self) -> usize {
        MOST_LOOKED_AT
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
