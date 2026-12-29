//! The test hooks of the let-go ([`super::InProcStore::let_go_unused_past`]): a test sees each
//! fold of a let-go start, and each call that waits for a let-go's close, and it can hold every
//! fold until it lets the folds go on. So a test checks what the store does while a fold runs
//! from explicit progress events, never by racing the fold.
//!
//! The hooks also see each entry a drop of a holder visits ([`Step::Forgets`]), so a test counts
//! the entries a drop touches and looks at the others while it runs, and the moment the drop has
//! told the manager its entries may be unused ([`Step::Noted`]), so a test makes room there as a
//! request woken by the note would.
//!
//! And a watcher of their own ([`FoldHooks::watch_opens`]) sees each open start its entry's file
//! work out of the map of entries ([`Step::Opens`]), each open that waits for an open in flight
//! ([`Step::AwaitsOpen`]) and a store's close that waits for them ([`Step::CloseAwaitsOpens`]), and
//! the hooks can hold the file work of the opens of chosen packs until a test opens a [`Gate`]: so
//! a test runs other calls of the store while an open is in its file work. They can also make the
//! file work of chosen packs panic once it passes the gate ([`FoldHooks::panic_opens`]), and the
//! watcher of the opens is told when the mark of a failed open has ended and the opens that wait
//! for it are woken ([`Step::FailedOpenEnds`]): a watcher that blocks on that step holds the failed
//! open's thread there, while every other call of the store still tells it its steps.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};

use tierstore_fetch_api::ids::PackId;

use super::lock;

/// What the hooks see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// A let-go starts the fold of `pack`'s journal, out of the map of entries.
    Folding(PackId),
    /// An open of `pack` waits for a let-go's close of the same pack.
    OpenWaits(PackId),
    /// An open of `pack` starts its entry's file work, out of the map of entries.
    Opens(PackId),
    /// An open of `pack` waits for another open of the same pack to end, or, its entry's charge
    /// over the budget once room was made, for any open in flight to end.
    AwaitsOpen(PackId),
    /// The store's close waits for the opens in flight to end.
    CloseAwaitsOpens,
    /// An open of `pack` that failed, by an error or a panic of its file work, has ended its mark
    /// and woken the opens that wait, and is about to return or go on unwinding.
    FailedOpenEnds(PackId),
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

/// The watcher of the steps, called out of the lock that keeps it, so that a watcher that blocks
/// never holds another thread's steps.
type Watch = Arc<dyn Fn(Step) + Send + Sync>;

/// A gate the opens a test holds wait at until the test opens it, all of them at once.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    /// Lets every open that waits at the gate, and every later one, go on.
    pub(crate) fn open(&self) {
        *lock(&self.open) = true;
        self.opened.notify_all();
    }

    /// Waits until the gate is open.
    fn pass(&self) {
        let mut open = lock(&self.open);
        while !*open {
            open = self
                .opened
                .wait(open)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// The packs whose opens are held, and the gate they wait at.
type HeldOpens = (BTreeSet<PackId>, Arc<Gate>);

/// The hooks of one store: none set in a store a test did not set them in.
#[derive(Default)]
pub(crate) struct FoldHooks {
    watch: Mutex<Option<Watch>>,
    hold: Mutex<Option<mpsc::Receiver<()>>>,
    folds: AtomicU64,
    opens_watch: Mutex<Option<Watch>>,
    opens: Mutex<Option<HeldOpens>>,
    panics: Mutex<BTreeSet<PackId>>,
}

impl std::fmt::Debug for FoldHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FoldHooks")
    }
}

impl FoldHooks {
    /// Calls `watch` with every step from now on.
    pub(crate) fn watch(&self, watch: impl Fn(Step) + Send + Sync + 'static) {
        *lock(&self.watch) = Some(Arc::new(watch));
    }

    /// Holds every fold from now on until a `()` comes on `go`, one per fold; once the sender of
    /// `go` is dropped, no fold is held.
    pub(crate) fn hold_folds(&self, go: mpsc::Receiver<()>) {
        *lock(&self.hold) = Some(go);
    }

    /// Tells the watcher of `step`, if one is set.
    pub(crate) fn saw(&self, step: Step) {
        let watch = lock(&self.watch).clone();
        if let Some(watch) = watch {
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

    /// Calls `watch` with every step of an open's own ([`Step::Opens`], [`Step::AwaitsOpen`],
    /// [`Step::FailedOpenEnds`]) and the store close's [`Step::CloseAwaitsOpens`] from now on.
    pub(crate) fn watch_opens(&self, watch: impl Fn(Step) + Send + Sync + 'static) {
        *lock(&self.opens_watch) = Some(Arc::new(watch));
    }

    /// Tells the watcher of the opens' steps of `step`, if one is set.
    pub(crate) fn saw_open(&self, step: Step) {
        let watch = lock(&self.opens_watch).clone();
        if let Some(watch) = watch {
            watch(step);
        }
    }

    /// Holds the file work of every open of one of `packs` from now on at `gate`, until the test
    /// opens it.
    pub(crate) fn hold_opens(&self, packs: impl IntoIterator<Item = PackId>, gate: Arc<Gate>) {
        *lock(&self.opens) = Some((packs.into_iter().collect(), gate));
    }

    /// Makes the file work of every open of one of `packs` panic from now on, once it has passed
    /// the gate if its opens are held.
    pub(crate) fn panic_opens(&self, packs: impl IntoIterator<Item = PackId>) {
        lock(&self.panics).extend(packs);
    }

    /// Before the file work of an open of `pack`, with the map of entries unlocked: tells the
    /// watcher of the opens' steps, then waits at the gate if the opens of `pack` are held, then
    /// panics if they are made to.
    pub(crate) fn before_open(&self, pack: &PackId) {
        self.saw_open(Step::Opens(pack.clone()));
        let gate = lock(&self.opens)
            .as_ref()
            .filter(|(packs, _)| packs.contains(pack))
            .map(|(_, gate)| Arc::clone(gate));
        if let Some(gate) = gate {
            gate.pass();
        }
        if lock(&self.panics).contains(pack) {
            panic!("the file work of the open of {pack:?} panics, as its test asked");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};

    use super::{FoldHooks, Step};

    /// Asserts that `saw` tells nothing while no watcher is set, and that once one is set it calls
    /// the watcher with the step it was given and with the lock that keeps the watcher free: the
    /// watcher itself takes that lock with `try_lock`, which fails at once, never waits, while the
    /// lock is held. Catches a `saw` that calls its watcher under the lock, so that a watcher that
    /// blocks holds every other thread's steps.
    #[test]
    fn saw_calls_its_watcher_with_the_watch_lock_free() {
        let hooks = Arc::new(FoldHooks::default());
        let (tell, told) = mpsc::channel();
        hooks.saw(Step::Noted);
        let weak = Arc::downgrade(&hooks);
        hooks.watch(move |step| {
            let free = weak
                .upgrade()
                .is_some_and(|hooks| hooks.watch.try_lock().is_ok());
            let _ = tell.send((step, free));
        });
        assert_eq!(
            told.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "no watcher: nothing told"
        );
        hooks.saw(Step::Noted);
        assert_eq!(told.try_recv(), Ok((Step::Noted, true)));
        hooks.saw(Step::CloseAwaitsOpens);
        assert_eq!(told.try_recv(), Ok((Step::CloseAwaitsOpens, true)));
        assert_eq!(told.try_recv(), Err(mpsc::TryRecvError::Empty));
    }
}
