//! What the requests of the mount do while a hand-over moves it to a successor
//! (`Running::quiesce`, `NodeFs::settle`).
//!
//! Before the readers stop, the process settles the requests it parked: it waits, while its readers
//! still serve, until none is parked, at most `fs.fetch_timeout` from the settle's start, and then
//! goes on whatever is still parked. The settle cuts the waits so that each parked request is
//! answered by then: an open whose try begins before the settle's end waits no longer than that
//! end ([`Core::anchored`]), on either kind of kernel. A READ of a served tree is cut only where
//! the kernel cannot send requests again (no `FUSE_HAS_RESEND`, Linux before 6.9): it waits at most
//! `fs.fetch_timeout` from when it parked (`TreeReads::settle`), a limit of those kernels, since
//! the alternative would hold every request of the mount for the whole parked-read bound
//! (`served_read_bound`). Where the kernel can send requests again the settle neither cuts nor
//! waits for the READs of served trees, so that no hand-over answers one `EIO` while its bytes may
//! still come.
//!
//! On a connection that cannot send requests again the stop that follows waits for each request
//! still parked, by its own time. On a connection that can, what is still parked once the readers
//! stop is left to the successor, which asks the kernel to send it again before it reads
//! (`Serving::restart`): a READ of a served tree still parked is ended then, unanswered
//! (`TreeReads::leave`), and the successor parks it again with its own whole parked-read bound,
//! counted from when it parked there; waiting on by its own bound here it would hold the session
//! of its tree, and with it the hand-off of the trees and of the cache's write role, which the
//! successor's lookups of placements wait for; it counts as left. From the hold of the core on
//! ([`Core::leave_errors`]) an error the node's requests (`node_fs.rs`) would be answered with is
//! not written ([`Core::leaves`]): it may only say that the successor holds the table of tree
//! numbers now (`core/implicit.rs`). An answer this process writes before the successor's ask is
//! the request's; one after it, the kernel refuses.
//!
//! From the settle's start no sweep of idle trees ends an attachment, and one that is unpinning
//! the trees it ended stops ([`Core::free_trees`]): the hand-over waits for the unpins under way
//! (`Core::wait_freeing`), and the unpins of thousands of trees would hold it for minutes. The
//! pins and holds left are ended by the next announcement (`core/live.rs`): the successor's, or
//! this process's own if it serves on, which is owed from then ([`Core::leave_errors`]). Owed
//! during the settle, it would be sent by the next request that changes what the node holds, and
//! the lookups of placements, which wait for it, would wait for the pins of every tree in memory
//! to be told again.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::tree_manifest::TreeDigest;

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
    /// Whether the settle cut unpins short, which the announcement ends if the process serves on.
    cut: AtomicBool,
}

impl Default for Handing {
    fn default() -> Self {
        Self {
            from: AtomicU64::new(NONE),
            leaving: AtomicBool::new(false),
            left: AtomicU64::new(0),
            cut: AtomicBool::new(false),
        }
    }
}

impl Core {
    /// Begins the settle of a hand-over now, if none runs, and returns its end on the core's
    /// clock: `fs.fetch_timeout` from its start.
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

    /// Whether a hand-over's settle has begun and this process has not served on since.
    pub(in crate::server::treefs) fn handing_over(&self) -> bool {
        self.handing.from.load(Ordering::SeqCst) != NONE
    }

    /// Unpins the trees of `freed`, which a detach found that nothing attaches
    /// ([`Core::free_tree`]), one after the other, until a hand-over begins: those left are then
    /// the next announcement's, owed again if the process serves on (module docs), and each that
    /// is still not attached forgets the blobs it pinned, so that an attach after it pins them
    /// again.
    pub(super) fn free_trees(&self, freed: &[(u64, TreeDigest)]) {
        let mut left = freed.iter();
        for (number, digest) in left.by_ref() {
            if self.handing_over() {
                self.handing.cut.store(true, Ordering::SeqCst);
                self.forget_pins(*number);
                break;
            }
            self.free_tree(*number, digest);
        }
        left.for_each(|(number, _)| self.forget_pins(*number));
    }

    /// Forgets the blobs the tree `number` pinned, if it is in memory and not attached.
    fn forget_pins(&self, number: u64) {
        if let Some(loaded) = self.trees.get(number).filter(|_| !self.attached(number)) {
            loaded.pinned.clear();
        }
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
    /// requests again; off, with the settle ended, when the process serves on (`Running::resume`),
    /// which owes the announcement again if the settle cut unpins short (module docs).
    pub(in crate::server::treefs) fn leave_errors(&self, on: bool) {
        if on {
            self.handing.left.store(0, Ordering::SeqCst);
        } else {
            self.handing.from.store(NONE, Ordering::SeqCst);
            if self.handing.cut.swap(false, Ordering::SeqCst) {
                self.owe_announcement();
            }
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

    /// Counts `left` requests more as left to the successor: the READs parked that the stop of a
    /// hand-over ended unanswered (`TreeReads::leave`).
    pub(in crate::server::treefs) fn count_left(&self, left: u64) {
        let _ = self.handing.left.fetch_add(left, Ordering::SeqCst);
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
