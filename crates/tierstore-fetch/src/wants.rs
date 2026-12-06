//! The count of the cells the engine's fills want, and its bound.
//!
//! A want is one map entry of a fill (a cell, with its class, client and rank, about 40 bytes with
//! the map's own cost). It is kept from the `ensure` that made it until its cell is published or
//! the fill fails or is lost, so the wants of the engine grow with what mount `Prepare` asks for
//! (every cell of a plan) and nothing else removes them.
//!
//! The bound is [`MOST_WANTS`] cells: 4,194,304 (2^22) wants of about 40 bytes, about 170 MB.
//! That is 4 TiB of 1 MiB cells, far above what one node prepares at once (a build node's cache
//! is a few TiB), so the load the node is made for does not reach it. A want of a cell no fill
//! wants yet, at a class other than `demand`, is declined while the count is at the bound: the
//! cell is not fetched ahead, and is read when a job first opens its file, as for a `Prepare`
//! that is not done, and that read asks `demand`, which is never declined. A cell that is wanted
//! already, at any class, is raised to a better class without being counted again.
//!
//! The count is changed under the engine's lock by the fills that make and drop the wants, so it
//! is exact; it is atomic only so that [`crate::FetchEngine::stats`] reads it with the other
//! counters.

use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_fetch_api::ids::Class;

/// The most cells the fills of one engine want at once, `demand` wants aside (module docs).
pub const MOST_WANTS: u64 = 4_194_304;

/// The wants of an engine's fills, held and declined.
#[derive(Debug)]
pub(crate) struct WantBook {
    limit: u64,
    held: AtomicU64,
    declined: AtomicU64,
}

impl WantBook {
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            limit,
            held: AtomicU64::new(0),
            declined: AtomicU64::new(0),
        }
    }

    /// Takes one new want of `class` into the count; false (and counted as declined) for a want
    /// that is not `demand` while the count is at the bound.
    pub(crate) fn admit(&self, class: Class) -> bool {
        if class != Class::Demand && self.held() >= self.limit {
            self.declined.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.held.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Takes `n` wants out of the count.
    pub(crate) fn release(&self, n: usize) {
        let n = n as u64;
        let _ = self
            .held
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |h| {
                Some(h.saturating_sub(n))
            });
    }

    /// The wants held now.
    pub(crate) fn held(&self) -> u64 {
        self.held.load(Ordering::Relaxed)
    }

    /// The bound.
    pub(crate) fn limit(&self) -> u64 {
        self.limit
    }

    /// The wants declined so far.
    pub(crate) fn declined(&self) -> u64 {
        self.declined.load(Ordering::Relaxed)
    }
}
