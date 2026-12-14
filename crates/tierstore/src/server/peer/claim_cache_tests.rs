//! The claim objects kept for the reads that missed: how long an entry is fresh, an absent object
//! kept as absent, and the bound on the number of prefixes.

use std::sync::Arc;
use std::time::Duration;

use super::ClaimCache;
use crate::server::outbox::claims::ClaimObject;

const KEEP: Duration = Duration::from_millis(1000);

fn object(prefix: &str) -> Option<Arc<ClaimObject>> {
    Some(Arc::new(ClaimObject::next(None, prefix, 1, "node-a", "")))
}

/// Asserts that an entry is fresh for `keep` after it was kept, not at the end of it, and not
/// before it was kept (a clock that went back); and that an absent object is kept like a present
/// one.
#[test]
fn an_entry_is_fresh_for_the_time_it_is_kept() {
    let cache = ClaimCache::new(KEEP);
    assert!(cache.fresh("wb/t1/", 5_000).is_none(), "nothing kept yet");
    cache.keep("wb/t1/", object("wb/t1/"), 5_000);
    cache.keep("wb/t2/", None, 5_000);
    let kept = cache.fresh("wb/t1/", 5_999).expect("fresh");
    assert_eq!(kept.expect("an object").prefix, "wb/t1/");
    assert!(
        matches!(cache.fresh("wb/t2/", 5_000), Some(None)),
        "absent is kept"
    );
    assert!(cache.fresh("wb/t1/", 6_000).is_none(), "expired at the end");
    assert!(
        cache.fresh("wb/t1/", 4_999).is_none(),
        "the clock went back"
    );
}

/// Asserts that a prefix kept again replaces its entry and renews it.
#[test]
fn keeping_a_prefix_again_renews_it() {
    let cache = ClaimCache::new(KEEP);
    cache.keep("wb/t1/", None, 0);
    cache.keep("wb/t1/", object("wb/t1/"), 900);
    assert!(cache.fresh("wb/t1/", 1_500).expect("renewed").is_some());
    assert_eq!(cache.prefixes(), ["wb/t1/"]);
}

/// Asserts that at the bound a new prefix first drops the entries that have expired, and, if all
/// are fresh, the oldest one; and that a prefix already kept never evicts another.
#[test]
fn the_cache_holds_at_most_its_bound_dropping_expired_then_oldest() {
    let cache = ClaimCache::bounded(KEEP, 2);
    cache.keep("a/", None, 0);
    cache.keep("b/", None, 500);
    cache.keep("b/", None, 600);
    assert_eq!(cache.prefixes(), ["a/", "b/"], "a kept prefix evicts none");
    // `a/` has expired at 1_200, `b/` has not: only `a/` goes.
    cache.keep("c/", None, 1_200);
    assert_eq!(cache.prefixes(), ["b/", "c/"]);
    // Both fresh: the oldest, `b/`, goes.
    cache.keep("d/", None, 1_300);
    assert_eq!(cache.prefixes(), ["c/", "d/"]);
}

/// Asserts that a cache bounded at none still keeps the prefix it was given last, alone: there is
/// no oldest entry to drop when it holds none.
#[test]
fn a_cache_bounded_at_none_keeps_the_last_prefix_alone() {
    let cache = ClaimCache::bounded(KEEP, 0);
    cache.keep("a/", None, 0);
    assert_eq!(cache.prefixes(), ["a/"]);
    cache.keep("b/", None, 100);
    assert_eq!(cache.prefixes(), ["b/"]);
}
