//! The open entries of an [`InProcStore`](super::InProcStore) as one kind of item on the manager's
//! list (`tierstore-limits`): what the manager's sweep asks of them.
//!
//! - **In use.** Of descriptors and memory, an entry is in use unless nothing but the store holds
//!   it (no holder, no reference but the map's): the store's one test of an entry in use. Of the
//!   cache's bytes, and of any other resource, every entry is in use: the evictor alone removes
//!   entries for space, and letting go of an entry frees none of its bytes.
//! - **Let go.** An entry is let go as a drop of the store lets go of the entries nothing uses
//!   ([`InProcStore::drop_unused`](super::InProcStore::drop_unused)): taken out of the map,
//!   checked unused again under its lock, and dropped with no fold of its journal (a fold only
//!   speeds up the entry's next open, which replays the journal otherwise), so the sweep's thread
//!   does no file work but the closing of its descriptors and a look at the sizes of its files. Its
//!   files stay, and it is counted closed. An entry taken into use between the sweep's look and the
//!   let-go is kept, and answered busy.
//! - **Census.** What the entries in use and held by no holder hold: of descriptors and memory, the
//!   entries in use only through a reference; of any other resource, every such entry, as `in use`
//!   says. An entry a holder holds is counted in use exactly, as it is held, and not here.

use std::sync::{Arc, Weak};

use tierstore_fetch_api::entry::Entry as _;
use tierstore_journal::FOLD_EVERY;
use tierstore_journal::format::{HEADER_LEN, RECORD_LEN};
use tierstore_limits::{Charge, ItemRef, Kind, LetGo, Resource};

use super::InProcEntry;
use super::store::{Map, close_taken, take_if, unused};

/// The most entries one batch of the sweep takes, and one batch of a drop of the unused entries
/// ([`InProcStore::drop_unused`](super::InProcStore::drop_unused)).
pub(crate) const LET_GO_BATCH: usize = 64;

/// How long an open entry nothing uses stays with a use its snapshot does not record before the
/// store's background fold folds it in place ([`InProcStore::fold_idle`]): ten minutes, on the
/// clock of the entry's uses. So an entry kept open for hours, until the budget of descriptors
/// passes its high mark, has its last use on disk, and a restart after a crash replays little.
///
/// [`InProcStore::fold_idle`]: super::InProcStore::fold_idle
pub const IDLE_FOLD_MS: u64 = 10 * 60 * 1000;

/// The length of an entry's journal at which the store's background fold folds it however
/// recently it was used ([`InProcStore::fold_idle`]): its header and half the records a commit
/// lets a journal hold before it folds it itself ([`FOLD_EVERY`]).
///
/// [`InProcStore::fold_idle`]: super::InProcStore::fold_idle
pub const JOURNAL_FOLD_BYTES: u64 = HEADER_LEN as u64 + RECORD_LEN as u64 * (FOLD_EVERY as u64 / 2);

/// A callback a test runs at the start of each let-go.
#[cfg(test)]
type BeforeLetGo = Box<dyn Fn() + Send + Sync>;

/// The open entries of one store, as the manager's sweep sees them.
pub(crate) struct OpenEntries {
    map: Weak<Map>,
    #[cfg(test)]
    before_let_go: std::sync::Mutex<Option<BeforeLetGo>>,
}

impl OpenEntries {
    /// The entries of the store whose map is `map`.
    pub(super) fn new(map: &Arc<Map>) -> Self {
        Self {
            map: Arc::downgrade(map),
            #[cfg(test)]
            before_let_go: std::sync::Mutex::new(None),
        }
    }

    /// Runs `f` at the start of each let-go, before the map is locked.
    #[cfg(test)]
    pub(crate) fn before_let_go(&self, f: impl Fn() + Send + Sync + 'static) {
        *super::lock(&self.before_let_go) = Some(Box::new(f));
    }
}

impl std::fmt::Debug for OpenEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenEntries")
    }
}

/// Whether a let-go of an entry frees `resource`.
fn frees(resource: Resource) -> bool {
    matches!(resource, Resource::Descriptors | Resource::Memory)
}

impl Kind for OpenEntries {
    /// The `item` that is alive is asked with one more reference, the one this look holds.
    fn in_use(&self, item: &ItemRef, resource: Resource) -> bool {
        !frees(resource)
            || item
                .get::<InProcEntry>()
                .is_some_and(|e| Arc::strong_count(&e) > 2 || e.holders() > 0)
    }

    /// Takes every entry of `items` that is still open and unused out of the map under one hold
    /// of its lock, then counts each closed and drops it, with no fold.
    fn let_go(&self, items: &[ItemRef], _resource: Resource) -> Vec<LetGo> {
        #[cfg(test)]
        super::lock(&self.before_let_go).iter().for_each(|f| f());
        self.map
            .upgrade()
            .map_or_else(Vec::new, |map| let_go_of(&map, items))
    }

    fn census(&self, resource: Resource) -> Charge {
        let in_use = self.map.upgrade().map_or(0, |map| {
            map.lock()
                .open
                .values()
                .filter(|e| (!frees(resource) || !unused(e)) && e.holders() == 0)
                .fold(0u64, |sum, e| sum.saturating_add(e.charge().get(resource)))
        });
        Charge::of(resource, in_use)
    }

    fn max_per_pass(&self) -> usize {
        LET_GO_BATCH
    }
}

/// Takes every entry of `items` that is still open and unused out of `map` under one hold of its
/// lock, then counts each closed and drops it, with no fold; what became of each.
fn let_go_of(map: &Arc<Map>, items: &[ItemRef]) -> Vec<LetGo> {
    let taken: Vec<_> = {
        let mut entries = map.lock();
        items
            .iter()
            .map(|item| {
                // The look's reference is dropped before the entry is checked unused.
                let pack = item.get::<InProcEntry>().map(|e| e.pack().clone());
                pack.and_then(|pack| {
                    take_if(map, &mut entries, &pack, &|open| {
                        item.get::<InProcEntry>()
                            .is_some_and(|mine| Arc::ptr_eq(&mine, open))
                    })
                })
            })
            .collect()
    };
    taken
        .into_iter()
        .map(|taken| match taken {
            Some(taken) => {
                close_taken(map, taken);
                LetGo::Gone
            }
            None => LetGo::Busy,
        })
        .collect()
}
