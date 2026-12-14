//! The claim objects a node has read for the reads that missed (`docs/design/write-behind-ownership.md`
//! 9): each kept per claimable prefix for `claim_cache`, by the outbox's clock, so that a run of
//! misses under one prefix reads its claim object once. An object that is not there is kept as
//! absent for the same time. The cache holds at most [`MOST_PREFIXES`] prefixes, as the claims of
//! a node do: a prefix past that drops the entries that have expired, and then the oldest.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::lock;
use crate::server::outbox::claims::{ClaimObject, MAX_CLAIMS};

/// The most prefixes the cache keeps.
pub(super) const MOST_PREFIXES: usize = MAX_CLAIMS;

/// A claim object, or its absence, as it was read at `at`.
struct Entry {
    /// The time of the outbox's clock the read was made at, in milliseconds.
    at: u64,
    /// The object; none if it was not there.
    object: Option<Arc<ClaimObject>>,
}

/// The claim objects read lately: see the module.
pub(super) struct ClaimCache {
    /// How long an entry stays fresh, in milliseconds.
    keep_ms: u64,
    /// The most entries.
    most: usize,
    entries: Mutex<BTreeMap<String, Entry>>,
}

impl ClaimCache {
    /// A cache that keeps an object for `keep`, [`MOST_PREFIXES`] of them at most.
    pub(super) fn new(keep: Duration) -> Self {
        Self::bounded(keep, MOST_PREFIXES)
    }

    /// A cache that keeps an object for `keep`, `most` of them at most.
    pub(super) fn bounded(keep: Duration, most: usize) -> Self {
        Self {
            keep_ms: u64::try_from(keep.as_millis()).unwrap_or(u64::MAX),
            most,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// Whether an entry read at `at` is still fresh at `now`: a clock that went back makes it
    /// stale.
    fn is_fresh(&self, at: u64, now: u64) -> bool {
        now >= at && now - at < self.keep_ms
    }

    /// What is kept of `prefix` if it is fresh at `now`: the object, or none for a prefix kept as
    /// absent. Nothing is returned for a prefix that is not kept or has expired.
    pub(super) fn fresh(&self, prefix: &str, now: u64) -> Option<Option<Arc<ClaimObject>>> {
        let entries = lock(&self.entries);
        let entry = entries.get(prefix)?;
        self.is_fresh(entry.at, now).then(|| entry.object.clone())
    }

    /// Keeps `object` (none: the object is not there) for `prefix`, read at `now`.
    pub(super) fn keep(&self, prefix: &str, object: Option<Arc<ClaimObject>>, now: u64) {
        let mut entries = lock(&self.entries);
        if entries.len() >= self.most && !entries.contains_key(prefix) {
            entries.retain(|_, entry| self.is_fresh(entry.at, now));
        }
        if entries.len() >= self.most && !entries.contains_key(prefix) {
            let oldest = entries.iter().min_by_key(|(_, entry)| entry.at);
            let oldest = oldest.map(|(prefix, _)| prefix.clone());
            if let Some(prefix) = oldest {
                entries.remove(&prefix);
            }
        }
        entries.insert(prefix.to_owned(), Entry { at: now, object });
    }

    /// The prefixes kept now, for the tests.
    #[cfg(test)]
    pub(super) fn prefixes(&self) -> Vec<String> {
        lock(&self.entries).keys().cloned().collect()
    }
}

#[cfg(test)]
#[path = "claim_cache_tests.rs"]
mod tests;
