//! Making room for one request: letting go of the least recently used unused items that hold what
//! it lacks, just enough and a small batch more; and the synchronous whole-request reservation
//! built on it.

use std::collections::BTreeMap;

use crate::charge::Charge;
use crate::lru::Scan;
use crate::manager::{Manager, Reservation};
use crate::queue::Short;
use crate::refusal::Refusal;
use crate::resource::Resource;
use crate::sweep::{SCAN_CAP, SweepReport, send};

/// The items [`Manager::make_room`] lets go of beyond what the request lacks, when that many are
/// unused, so that the requests right after it find room too without each making its own.
pub const INLINE_BATCH: usize = 16;

/// What one call of [`Manager::make_room`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoomResult {
    /// What `held` of each resource the request lacked fell by while items were let go.
    pub freed: Charge,
    /// A resource it could not free enough of before it had examined [`SCAN_CAP`] items: items
    /// it has not looked at may still be unused, so this is no reason to refuse.
    pub capped: bool,
    /// A resource it went round every item of without freeing enough: only items in use hold the
    /// rest, so a request that still does not fit is refused ([`Why::Full`](crate::Why)) or waits.
    pub nothing_left: bool,
}

/// The pass over each resource a request lacks, kept from one round of [`Manager::reserve`] to
/// the next so that the rounds go on where the last stopped and end once they have gone round.
type Scans = BTreeMap<Resource, Scan>;

impl Manager {
    /// Lets go of the least recently used items that are not in use and hold a resource `charge`
    /// lacks now (more than its admission limit has room for), until the request would fit and
    /// then [`INLINE_BATCH`] items more; at most [`SCAN_CAP`] items examined per resource. It
    /// frees only what the request lacks, not down to the sweep's low mark. A resource it goes
    /// round without freeing enough has its kinds' census run, so that the numbers of a refusal
    /// show what is in use. A resource with a shedder ([`Manager::shed_with`]) is asked of it
    /// instead, once: to bring the account to its admission limit less what the request needs; what
    /// it did not free counts as nothing left. On an account of holds ([`Manager::count_holds`])
    /// the request's bytes are asked of its shedder, if any, when they and what the account holds
    /// pass the budget (down to the budget less them); what it did not free counts as nothing
    /// left.
    ///
    /// Call it with no lock of a caller or a kind held, and not on a thread of an async runtime:
    /// the kinds' callbacks take their own locks and may block.
    pub fn make_room(&self, charge: &Charge) -> RoomResult {
        self.room(charge, &mut Scans::new(), false)
    }

    /// Reserves the whole of `charge` for a caller that may block: charges it if it fits beside
    /// what waiting requests claim ([`Manager::admit`]); else makes room ([`Manager::make_room`])
    /// and tries again, going on while room was made or the room-making stopped at its cap (each
    /// round goes on from where the last stopped, so the rounds end once every item has been
    /// examined); refused `Full` only once a round has gone round every item. First, on an
    /// account of holds ([`Manager::count_holds`]) whose holds fit, the room its bytes lack is
    /// asked of its shedder (as [`Manager::make_room`] asks it): the holds are bounded on their
    /// own, and what the account holds, under the budget less the request.
    ///
    /// Call it with no lock of a caller or a kind held, and not on a thread of an async runtime.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] with the numbers of the first resource that did not fit, counted once:
    /// [`Why::Full`](crate::Why) when only items in use hold what it lacks;
    /// [`Why::Claimed`](crate::Why) when there would be room but waiting requests claim it.
    pub fn reserve(&self, charge: &Charge) -> Result<Reservation, Refusal> {
        self.reserve_uncounted(charge)
            .inspect_err(|refusal| self.shared.account(refusal.resource).refuse())
    }

    /// [`Manager::reserve`], counting no refusal: for a caller that, refused, may still wait for
    /// its own items' room to come back (a close in flight) and try again, and counts the one
    /// refusal it gives in the end ([`Manager::note_refusal`]), so that a request let in after
    /// it waited is never counted refused. Called as [`Manager::reserve`] is: with no lock of a
    /// caller or a kind held.
    ///
    /// # Errors
    ///
    /// The [`Refusal`] [`Manager::reserve`] gives, uncounted.
    pub fn reserve_uncounted(&self, charge: &Charge) -> Result<Reservation, Refusal> {
        self.reserve_quiet(charge)
            .map(|()| self.reservation(*charge))
            .map_err(crate::queue::Short::refusal)
    }

    /// [`Manager::reserve`], charging `charge` and counting no refusal.
    pub(crate) fn reserve_quiet(&self, charge: &Charge) -> Result<(), Short> {
        for (resource, n) in charge.parts() {
            let account = self.shared.account(resource);
            if account.is_holds() && account.short(n) == 0 {
                let _ = self.shed_bytes(resource, n);
            }
        }
        let mut scans = Scans::new();
        loop {
            if self.shared.take(charge).is_ok() {
                return Ok(());
            }
            let room = self.room(charge, &mut scans, true);
            // Again while room was made (another request may have taken it first) or the scan
            // stopped at its cap; each round lets go of items or examines new ones, so the rounds
            // end.
            if room.nothing_left || (!room.capped && room.freed.is_empty()) {
                return self.shared.take(charge);
            }
        }
    }

    /// One round of making room for `charge`, each resource's pass in `scans`; `reserving` when
    /// it is for a reservation that did not fit (not an ask of [`Manager::make_room`]).
    fn room(&self, charge: &Charge, scans: &mut Scans, reserving: bool) -> RoomResult {
        let mut out = RoomResult::default();
        for (resource, n) in charge.parts() {
            let account = self.shared.account(resource);
            let short = account.short(n);
            if account.is_holds() {
                if reserving {
                    // No item on the list holds a hold: only a holder's end frees one.
                    out.nothing_left |= short > 0;
                    continue;
                }
                // Room asked: an account of holds is bounded by its holds, not by what it holds,
                // so what it holds is brought under the budget less `n` by its shedder.
                let freed = self.shed_bytes(resource, n);
                out.freed = out.freed.and(resource, freed);
                out.nothing_left |= account.bytes_short(n) > 0;
                continue;
            }
            if short == 0 {
                continue;
            }
            if let Some(shedder) = self.shared.shedder(resource) {
                let freed = self.shed_room(resource, n, &shedder);
                out.freed = out.freed.and(resource, freed);
                if freed < short {
                    out.nothing_left = true;
                    self.census(resource);
                }
                continue;
            }
            let scan = scans
                .entry(resource)
                .or_insert_with(|| self.shared.scan(resource, 0));
            scan.extend(SCAN_CAP);
            let freed = self.free(resource, short, scan);
            out.freed = out.freed.and(resource, freed);
            // Short only when the scan ran out: it went round every item, or stopped at its cap.
            if freed < short {
                if scan.gone_round() {
                    out.nothing_left = true;
                    self.census(resource);
                } else {
                    out.capped = true;
                }
            }
        }
        out
    }

    /// Lets go of items of `resource` from `scan` on until `short` is freed and [`INLINE_BATCH`]
    /// items more are let go, or the scan ends; says what `held` fell by.
    fn free(&self, resource: Resource, short: u64, scan: &mut Scan) -> u64 {
        let mut report = SweepReport::default();
        let mut freed = 0u64;
        // The items let go once `short` was freed.
        let mut extra = 0usize;
        loop {
            let left = short.saturating_sub(freed);
            let (need, most) = if left > 0 {
                (left, usize::MAX)
            } else {
                (u64::MAX, INLINE_BATCH.saturating_sub(extra))
            };
            if most == 0 {
                return freed;
            }
            let (batch, kinds) = self.shared.take_batch(scan, (need, most));
            if batch.is_empty() {
                return freed;
            }
            let gone = report.let_go;
            freed = freed.saturating_add(send(&self.shared, batch, &kinds, resource, &mut report));
            if left == 0 {
                let more = usize::try_from(report.let_go - gone).unwrap_or(usize::MAX);
                extra = extra.saturating_add(more);
            }
        }
    }
}
