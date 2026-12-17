//! The count of the mount provider's preparations, which the cache shows on `/metricz`
//! (`metrics.rs`).
//!
//! The provider holds a source in a table from its `Prepare` until its `Release` or a `Sweep`,
//! and holds at most `trees.max_sources` of them: the sources are charged on the resource manager
//! (`provider/slots.rs`), whose rows of the resource `sources` show what is held, the budget and
//! the `Prepare` calls of a new source refused. A preparation reads its tree's list whole (at most
//! 256 MiB) and walks it, so it does so only once admitted by its list's bytes in the account of
//! the tree lists of the resource manager (`provider/lists.rs`), whose budget, held bytes, waits
//! and refusals are the resource families (`tree_lists`); the others wait in that account's
//! queue, holding nothing of their list, and a `Mount` of their source waits as for any
//! preparation.
//!
//! Family: `tierstore_provider_preparing`, a gauge, the preparations admitted that read their
//! list or make their tree.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::LocalCache;

/// The gauge of the preparations admitted that read their list or make their tree.
const PREPARING: &str = "tierstore_provider_preparing";

/// The count of the preparations of the provider of the node.
#[derive(Debug, Default)]
pub(in crate::server) struct Preparations {
    preparing: AtomicU64,
}

/// A preparation admitted, counted until it is dropped.
pub(in crate::server) struct Preparing(Arc<Preparations>);

impl Drop for Preparing {
    fn drop(&mut self) {
        self.0.preparing.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Preparations {
    /// Counts a preparation admitted, until the guard is dropped.
    pub(in crate::server) fn enter(self: &Arc<Self>) -> Preparing {
        self.preparing.fetch_add(1, Ordering::AcqRel);
        Preparing(Arc::clone(self))
    }

    /// The preparations admitted now.
    pub(in crate::server) fn preparing(&self) -> u64 {
        self.preparing.load(Ordering::Acquire)
    }

    /// The family on `/metricz` (module docs).
    pub(in crate::server) fn render(&self) -> String {
        format!(
            "# TYPE {PREPARING} gauge\n{PREPARING} {}\n",
            self.preparing()
        )
    }
}

impl LocalCache {
    /// The count of the mount provider's preparations (module docs).
    pub(in crate::server) fn preparations(&self) -> Arc<Preparations> {
        Arc::clone(&self.inner.preparations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that the gauge follows the guards it gave, and that the family is its full text,
    /// by exact equality.
    #[test]
    fn the_count_follows_the_admitted_and_renders_in_full() {
        let counts = Arc::new(Preparations::default());
        let first = counts.enter();
        let second = counts.enter();
        assert_eq!(counts.preparing(), 2);
        drop(first);
        assert_eq!(counts.preparing(), 1);
        assert_eq!(
            counts.render(),
            "# TYPE tierstore_provider_preparing gauge\n\
             tierstore_provider_preparing 1\n"
        );
        drop(second);
        assert_eq!(counts.preparing(), 0);
    }
}
