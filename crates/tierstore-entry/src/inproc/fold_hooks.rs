//! The test hooks of the let-go ([`super::InProcStore::let_go_unused_past`]): a test sees each
//! fold of a let-go start, and each call that waits for a let-go's close, and it can hold every
//! fold until it lets the folds go on. So a test checks what the store does while a fold runs
//! from explicit progress events, never by racing the fold.
//!
//! The hooks also see each entry a drop of a holder visits ([`Step::Forgets`]), so a test counts
//! the entries a drop touches and looks at the others while it runs, and the moment the drop has
//! told the manager its entries may be unused ([`Step::Noted`]), so a test makes room there as a
//! request woken by the note would.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};

use tierstore_fetch_api::ids::PackId;

use super::lock;

/// What the hooks see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// A let-go starts the fold of `pack`'s journal, out of the map of entries.
    Folding(PackId),
    /// An open of `pack` waits for a let-go's close of the same pack.
    OpenWaits(PackId),
    /// An open of `pack`, its entry's charge over the store's budget, starts a round of making
    /// room ([`Manager::reserve_uncounted`](tierstore_limits::Manager::reserve_uncounted)), with
    /// the map of entries unlocked.
    MakesRoom(PackId),
    /// The store's close, a let-go of every unused entry or a drop of them waits for the closes
    /// of a let-go in flight; or an open whose entry's charge does not fit the store's budget,
    /// once room was made, waits for one of them to end.
    AwaitsCloses,
    /// A removal of closed entries reads the pack of the entry `stem` from its snapshot, out of
    /// the map of entries.
    ReadsPack(std::path::PathBuf),
    /// A drop of a holder ([`super::InProcStore`]'s `drop_holder` or `drop_holder_on`) forgets
    /// the holder on the entry of `pack`.
    Forgets(PackId),
    /// A drop of a holder has told the manager that the entries it released may be unused, and
    /// holds no lock of the store: what a room-making that the note woke on another thread may
    /// find from now on, until the drop returns.
    Noted,
}

/// The watcher of the steps.
type Watch = Box<dyn Fn(Step) + Send + Sync>;

/// The hooks of one store: none set in a store a test did not set them in.
#[derive(Default)]
pub(crate) struct FoldHooks {
    watch: Mutex<Option<Watch>>,
    hold: Mutex<Option<mpsc::Receiver<()>>>,
    folds: AtomicU64,
}

impl std::fmt::Debug for FoldHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FoldHooks")
    }
}

impl FoldHooks {
    /// Calls `watch` with every step from now on.
    pub(crate) fn watch(&self, watch: impl Fn(Step) + Send + Sync + 'static) {
        *lock(&self.watch) = Some(Box::new(watch));
    }

    /// Holds every fold from now on until a `()` comes on `go`, one per fold; once the sender of
    /// `go` is dropped, no fold is held.
    pub(crate) fn hold_folds(&self, go: mpsc::Receiver<()>) {
        *lock(&self.hold) = Some(go);
    }

    /// Tells the watcher of `step`, if one is set.
    pub(crate) fn saw(&self, step: Step) {
        if let Some(watch) = lock(&self.watch).as_ref() {
            watch(step);
        }
    }

    /// The folds of a let-go so far.
    pub(crate) fn folds(&self) -> u64 {
        self.folds.load(Ordering::Relaxed)
    }

    /// Before the fold of `pack`: counts it, tells the watcher, then waits for a go if folds are
    /// held.
    pub(crate) fn before_fold(&self, pack: &PackId) {
        self.folds.fetch_add(1, Ordering::Relaxed);
        self.saw(Step::Folding(pack.clone()));
        if let Some(go) = lock(&self.hold).as_ref() {
            // An error is a dropped sender: the folds are no longer held.
            let _ = go.recv();
        }
    }
}
