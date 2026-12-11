//! The counts of the mount provider's sources and preparations, which the cache shows on
//! `/metricz` (`metrics.rs`) beside the reads they queue (`queued_reads.rs`).
//!
//! The provider holds a source in a table from its `Prepare` until its `Release` or a `Sweep`,
//! and holds at most `trees.max_sources` of them: a `Prepare` of a new source past that is
//! refused `UNAVAILABLE` and counted. A preparation reads its tree's list whole (at most 256 MiB)
//! and walks it, so it does so only once admitted by its list's bytes in the account of the tree
//! lists of the resource manager (`provider/lists.rs`), whose budget, held bytes, waits and
//! refusals are the resource families (`tree_lists`); the others wait in that account's queue,
//! holding nothing of their list, and a `Mount` of their source waits as for any preparation.
//!
//! Families: `tierstore_provider_sources` (a gauge, the sources the table holds),
//! `tierstore_provider_preparing` (a gauge, the preparations admitted that read their list or make
//! their tree), `tierstore_provider_prepare_refused_total` (a counter, the `Prepare` calls refused
//! at the bound of the table), and, once a provider has said its bound,
//! `tierstore_provider_sources_limit` (`trees.max_sources`), a gauge.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::LocalCache;

/// The gauge of the sources held.
const SOURCES: &str = "tierstore_provider_sources";

/// The gauge of the preparations admitted that read their list or make their tree.
const PREPARING: &str = "tierstore_provider_preparing";

/// The counter of the `Prepare` calls refused at the bound of the table.
const REFUSED: &str = "tierstore_provider_prepare_refused_total";

/// The gauge of the most sources the table holds.
const SOURCES_LIMIT: &str = "tierstore_provider_sources_limit";

/// The bound of a provider: the most sources it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::server) struct ProviderLimits {
    pub sources: u64,
}

/// The counts of the provider of the node.
#[derive(Debug, Default)]
pub(in crate::server) struct Preparations {
    sources: AtomicU64,
    preparing: AtomicU64,
    refused: AtomicU64,
    /// The bound the provider holds the table to: none until it has said it.
    limits: Mutex<Option<ProviderLimits>>,
}

/// A preparation admitted, counted until it is dropped.
pub(in crate::server) struct Preparing(Arc<Preparations>);

impl Drop for Preparing {
    fn drop(&mut self) {
        self.0.preparing.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Preparations {
    /// Says that the table holds `sources` sources now.
    pub(in crate::server) fn set_sources(&self, sources: usize) {
        self.sources.store(sources as u64, Ordering::Release);
    }

    /// Says the bound the provider holds the table to.
    pub(in crate::server) fn set_limits(&self, limits: ProviderLimits) {
        *self.limits.lock().unwrap_or_else(PoisonError::into_inner) = Some(limits);
    }

    /// The bound a provider said, if one has.
    pub(in crate::server) fn limits(&self) -> Option<ProviderLimits> {
        *self.limits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a `Prepare` refused at the bound of the table.
    pub(in crate::server) fn refuse(&self) {
        self.refused.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a preparation admitted, until the guard is dropped.
    pub(in crate::server) fn enter(self: &Arc<Self>) -> Preparing {
        self.preparing.fetch_add(1, Ordering::AcqRel);
        Preparing(Arc::clone(self))
    }

    /// The sources held, the preparations admitted, and the refusals so far.
    pub(in crate::server) fn counts(&self) -> (u64, u64, u64) {
        (
            self.sources.load(Ordering::Acquire),
            self.preparing.load(Ordering::Acquire),
            self.refused.load(Ordering::Relaxed),
        )
    }

    /// The families on `/metricz` (module docs).
    pub(in crate::server) fn render(&self) -> String {
        let (sources, preparing, refused) = self.counts();
        families(sources, preparing, refused, self.limits())
    }
}

/// The text of the families: two gauges and a counter, each with its type line, and the gauge of
/// the `limits` when there are any.
fn families(sources: u64, preparing: u64, refused: u64, limits: Option<ProviderLimits>) -> String {
    let mut text = format!(
        "# TYPE {SOURCES} gauge\n{SOURCES} {sources}\n\
         # TYPE {PREPARING} gauge\n{PREPARING} {preparing}\n\
         # TYPE {REFUSED} counter\n{REFUSED} {refused}\n"
    );
    if let Some(ProviderLimits { sources }) = limits {
        text.push_str(&format!(
            "# TYPE {SOURCES_LIMIT} gauge\n{SOURCES_LIMIT} {sources}\n"
        ));
    }
    text
}

impl LocalCache {
    /// The counts of the mount provider's sources and preparations (module docs).
    pub(in crate::server) fn preparations(&self) -> Arc<Preparations> {
        Arc::clone(&self.inner.preparations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that the gauges follow what they are told and the guards they gave, and that the
    /// families are their full text, by exact equality.
    #[test]
    fn the_counts_follow_the_table_and_the_admitted_and_render_in_full() {
        let counts = Arc::new(Preparations::default());
        counts.set_sources(3);
        let first = counts.enter();
        let second = counts.enter();
        counts.refuse();
        assert_eq!(counts.counts(), (3, 2, 1));
        drop(first);
        assert_eq!(counts.counts(), (3, 1, 1));
        assert_eq!(
            counts.render(),
            "# TYPE tierstore_provider_sources gauge\n\
             tierstore_provider_sources 3\n\
             # TYPE tierstore_provider_preparing gauge\n\
             tierstore_provider_preparing 1\n\
             # TYPE tierstore_provider_prepare_refused_total counter\n\
             tierstore_provider_prepare_refused_total 1\n"
        );
        drop(second);
        counts.set_sources(0);
        assert_eq!(counts.counts(), (0, 0, 1));
    }

    /// Asserts that the gauge of the bound is absent until a provider says it, and then follows
    /// the families with the value said, by exact equality; no gauge of a count of preparations
    /// at once is shown (the account of the tree lists bounds them).
    #[test]
    fn the_limits_render_once_a_provider_says_them() {
        let counts = Preparations::default();
        assert_eq!(counts.limits(), None);
        assert!(!counts.render().contains("_limit"), "{}", counts.render());
        counts.set_sources(2);
        counts.set_limits(ProviderLimits { sources: 16_384 });
        assert_eq!(
            counts.render(),
            "# TYPE tierstore_provider_sources gauge\n\
             tierstore_provider_sources 2\n\
             # TYPE tierstore_provider_preparing gauge\n\
             tierstore_provider_preparing 0\n\
             # TYPE tierstore_provider_prepare_refused_total counter\n\
             tierstore_provider_prepare_refused_total 0\n\
             # TYPE tierstore_provider_sources_limit gauge\n\
             tierstore_provider_sources_limit 16384\n"
        );
    }
}
