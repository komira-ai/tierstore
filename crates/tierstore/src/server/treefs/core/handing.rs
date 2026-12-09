//! What the requests of the mount do while a hand-over moves it to a successor
//! (`Running::quiesce`, `NodeFs::settle`).
//!
//! Before the readers stop, the process settles the requests it parked: it waits, while its readers
//! still serve, for those to be answered, at most `fs.fetch_timeout` from the settle's start. That is
//! the longest a request parked before the settle waits for its answer, and every wait of a
//! request that parks from then on is cut to the same end ([`Core::anchored`]): an open whose fill
//! does not come is answered `EIO` by the end of the settle, as it would have been by its own end,
//! so the settle ends by then whatever keeps arriving. A request that arrives after that end keeps
//! its own end; few do, since the readers stop at once.
//!
//! Once the readers have stopped, on a connection that can send requests again
//! (`FUSE_HAS_RESEND`), the process does not wait for what is still parked: the successor asks the
//! kernel to send it again before it reads (`Serving::restart`), and answers it. From the hold of
//! the core on ([`Core::leave_errors`]) an error such a request would be answered with is not
//! written ([`Core::leaves`]): the request is left to the successor, since the error may only say
//! that the successor holds the table of tree numbers now (`core/implicit.rs`). An answer this
//! process writes before the successor's ask is the request's; one after it, the kernel refuses.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::Core;

/// No settle runs.
const NONE: u64 = u64::MAX;

/// The settle of a hand-over and the errors left to the successor (module docs).
#[derive(Debug)]
pub(in crate::server::treefs) struct Handing {
    /// When the settle began, on the core's clock; [`NONE`] when none runs.
    from: AtomicU64,
    /// Whether an error a parked request would be answered with is left to the successor.
    leaving: AtomicBool,
    /// The requests left so since the errors were last left to a successor.
    left: AtomicU64,
}

impl Default for Handing {
    fn default() -> Self {
        Self {
            from: AtomicU64::new(NONE),
            leaving: AtomicBool::new(false),
            left: AtomicU64::new(0),
        }
    }
}

impl Core {
    /// Begins the settle of a hand-over now, if none runs, and returns its end on the core's clock:
    /// `fs.fetch_timeout` from its start.
    pub(in crate::server::treefs) fn settle_begins(&self) -> u64 {
        let now = self.now();
        let _ = self
            .handing
            .from
            .compare_exchange(NONE, now, Ordering::SeqCst, Ordering::SeqCst);
        self.settle_end().unwrap_or(now)
    }

    /// The end of the settle that runs, if one does.
    fn settle_end(&self) -> Option<u64> {
        let from = self.handing.from.load(Ordering::SeqCst);
        let wait = u64::try_from(self.fills.answer_timeout().as_millis()).unwrap_or(u64::MAX);
        (from != NONE).then(|| from.saturating_add(wait))
    }

    /// `end`, the end of a wait of a request that arrived at `begun`, cut to the end of the settle
    /// that runs where the request arrived before that end (module docs).
    pub(super) fn anchored(&self, begun: u64, end: u64) -> u64 {
        match self.settle_end() {
            Some(settled) if begun <= settled => end.min(settled),
            _ => end,
        }
    }

    /// Leaves to the successor (`on`) the errors parked requests would be answered with, or writes
    /// them again: on at the hold of a hand-over whose successor asks the kernel to send the
    /// requests again; off, with the settle ended, when the process serves on (`Running::resume`).
    pub(in crate::server::treefs) fn leave_errors(&self, on: bool) {
        if on {
            self.handing.left.store(0, Ordering::SeqCst);
        } else {
            self.handing.from.store(NONE, Ordering::SeqCst);
        }
        self.handing.leaving.store(on, Ordering::SeqCst);
    }

    /// Whether an error a request would be answered with now is left to the successor; one that is
    /// is counted.
    pub(in crate::server::treefs) fn leaves(&self) -> bool {
        let leaving = self.handing.leaving.load(Ordering::SeqCst);
        if leaving {
            let _ = self.handing.left.fetch_add(1, Ordering::SeqCst);
        }
        leaving
    }

    /// The requests left to a successor in the last hand-over: a process that serves on after a
    /// hand-over that did not complete asks the kernel to send them again.
    pub(in crate::server::treefs) fn left(&self) -> u64 {
        self.handing.left.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
#[path = "handing_tests.rs"]
mod tests;
