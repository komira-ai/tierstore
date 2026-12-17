//! The overlap of a hand-over: while the process that hands a node over and the one that takes it
//! run at once, they share one machine, so the budget of each resource the machine has once (its
//! RAM, its table of open files: [`Overlap::Split`]) is split between them; the resources each
//! process has of its own ([`Overlap::PerProcess`]) and the volume's bytes ([`Overlap::Volume`],
//! which one budget bounds whichever process holds them) are left as they are.
//!
//! [`Manager::begin_overlap`] applies the shares and lets go of the unused items down to them;
//! [`Manager::end_overlap`] restores the whole budgets. A resource with a limit of the process's
//! own ([`Builder::process_limit`](crate::Builder::process_limit), the descriptors' soft
//! `RLIMIT_NOFILE`) keeps that limit whole: only its machine's part is split.
//!
//! What is not split: the bytes of a cache's volume. During the overlap each process's account of
//! them counts only what that process holds, so the two together may reach twice the budget; the
//! free floor of the volume, which each process checks on its own, is the one guard across both.

use std::sync::atomic::Ordering;

use crate::account::WHOLE;
use crate::{Manager, Overlap, Resource, SweepReport};

impl Manager {
    /// Splits the budget of every resource the machine has once ([`Overlap::Split`]) to this
    /// process's share, and sweeps ([`Manager::sweep`]), so that the unused items above the new
    /// marks are let go of; the items in use stay, and a request that does not fit beside them
    /// waits or is refused with the numbers. What the sweep did, or `None` if the overlap had
    /// begun already (a second call changes nothing). Runs where [`Manager::sweep`] may: with no
    /// lock of a caller or a kind held, and not on an async runtime's thread.
    pub fn begin_overlap(&self) -> Option<SweepReport> {
        if self.shared.overlapping.swap(true, Ordering::AcqRel) {
            return None;
        }
        self.share_split(true);
        Some(self.sweep())
    }

    /// Restores the whole budget of every resource [`Manager::begin_overlap`] split, and wakes the
    /// requests that wait for the room: whether the overlap was on (a second call, or a call
    /// with no overlap begun, changes nothing).
    pub fn end_overlap(&self) -> bool {
        if !self.shared.overlapping.swap(false, Ordering::AcqRel) {
            return false;
        }
        self.share_split(false);
        true
    }

    /// Whether the overlap of a hand-over is on: between [`Manager::begin_overlap`] and
    /// [`Manager::end_overlap`].
    pub fn overlapping(&self) -> bool {
        self.shared.overlapping.load(Ordering::Acquire)
    }

    /// The thousandths of the budget of `resource` this process has now: its split share during
    /// the overlap for a resource the machine has once, the whole budget otherwise.
    pub fn share_of(&self, resource: Resource) -> u32 {
        match resource.overlap() {
            Overlap::Split(share) if self.overlapping() => share,
            _ => WHOLE,
        }
    }

    /// Sets the share of every resource the machine has once: its split share, or the whole.
    fn share_split(&self, split: bool) {
        for resource in Resource::ALL {
            if let Overlap::Split(share) = resource.overlap() {
                self.set_share(resource, if split { share } else { WHOLE });
            }
        }
    }
}
