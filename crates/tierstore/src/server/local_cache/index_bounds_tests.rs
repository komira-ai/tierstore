//! The bounds of the index in memory: the count of objects the eviction holds the cache to, the
//! names a pass of the eviction and a round of the scrub hold at once, and their gauges.

use super::{EVICT_BATCH, IndexBounds, MOST_CACHE_OBJECTS, SCRUB_BATCH};
use crate::server::local_cache::evict::Pass;
use crate::server::local_cache::index::Index;
use crate::server::local_cache::layout::name_of;
use crate::server::local_cache::locked;
use crate::server::local_cache::metrics::{Evicted, read};
use crate::server::local_cache::scrub::Scrubber;
use crate::server::local_cache::scrub_tests::{fill, rot};
use crate::server::local_cache::testing::{Rig, pattern};

/// A cache of a mebibyte whose file system reports itself empty, with no object in it.
fn rig(name: &str) -> Rig {
    let rig = Rig::with(name, |config| config.free_floor = 0);
    rig.disk.set_space(1000, 1000);
    rig
}

/// Puts `from` to `to` (not including it) objects of no bytes, `cas/b/z0` and so on, in the
/// cache, in that order, reading each.
async fn zeros(rig: &Rig, from: usize, to: usize) {
    for n in from..to {
        let key = format!("cas/b/z{n}");
        rig.put(&key, b"").await;
        assert!(rig.get(&key).await.unwrap().is_empty(), "{key}");
    }
}

/// The key of the `n`th object of no bytes.
fn zero(n: usize) -> String {
    format!("cas/b/z{n}")
}

/// The names of the objects the index holds, the least recently used first.
fn order(rig: &Rig) -> Vec<String> {
    let index = locked(&rig.cache.inner.index);
    index
        .oldest_first()
        .into_iter()
        .map(|(hex, _)| hex)
        .collect()
}

/// Asserts the constants and the arithmetic of the count: the production bounds, no need at or
/// under the high water mark of the bound, and above it the count down to the low water mark
/// (18 and 15 of a bound of 20 with the marks at 90 and 75 percent), and a batch of no names
/// taken as one.
#[test]
fn the_count_is_due_above_the_high_mark_down_to_the_low_mark() {
    let bounds = IndexBounds::default();
    assert_eq!(bounds.most_objects(), MOST_CACHE_OBJECTS);
    assert_eq!(MOST_CACHE_OBJECTS, 16_777_216);
    assert_eq!(bounds.evict_batch(), EVICT_BATCH);
    assert_eq!(bounds.scrub_batch(), SCRUB_BATCH);
    assert_eq!(bounds.objects_need(1_000_000, 90, 75), 0);

    bounds.lower(20, 0, 0);
    assert_eq!((bounds.evict_batch(), bounds.scrub_batch()), (1, 1));
    assert_eq!(bounds.objects_need(0, 90, 75), 0);
    assert_eq!(bounds.objects_need(18, 90, 75), 0);
    assert_eq!(bounds.objects_need(19, 90, 75), 4);
    assert_eq!(bounds.objects_need(20, 90, 75), 5);
    assert_eq!(bounds.objects_need(25, 90, 75), 10);
    // Marks the wrong way round still ask for no more than the count.
    assert_eq!(bounds.objects_need(19, 10, 90), 1);
}

/// Asserts the families of the bounds in full, by exact equality: the limit, and the most names a
/// batch of the eviction and of the scrub held (the most, not the last), and that they are in the
/// cache's block of `/metricz`.
#[test]
fn the_gauges_render_the_limit_and_the_most_names_held() {
    let bounds = IndexBounds::default();
    bounds.lower(20, 4, 8);
    bounds.note_evict_names(3);
    bounds.note_evict_names(2);
    bounds.note_scrub_names(8);
    assert_eq!(bounds.names_most(), (3, 8));
    assert_eq!(
        bounds.render(),
        "# TYPE tierstore_cache_objects_limit gauge\n\
         tierstore_cache_objects_limit 20\n\
         # TYPE tierstore_cache_evict_names_most gauge\n\
         tierstore_cache_evict_names_most 3\n\
         # TYPE tierstore_cache_scrub_names_most gauge\n\
         tierstore_cache_scrub_names_most 8\n"
    );

    let rig = Rig::new("tscache-bounds-metricz");
    let text = rig.cache.metrics();
    assert!(
        text.contains("tierstore_cache_objects_limit 16777216\n"),
        "{text}"
    );
    assert!(
        text.contains("tierstore_cache_evict_names_most 0\n"),
        "{text}"
    );
    assert!(
        text.contains("tierstore_cache_scrub_names_most 0\n"),
        "{text}"
    );
    assert!(
        text.contains("tierstore_cache_evictions_total{reason=\"count\"} 0\n"),
        "{text}"
    );
}

/// Asserts that the names after a cursor come in the order of the names, at most `most` of them,
/// and that the batches one after another give every name once: all of them for no cursor, none
/// after the last, and the same for a bound larger than the count.
#[test]
fn the_names_come_after_a_cursor_in_order_and_no_more_than_asked() {
    let mut index = Index::default();
    for hex in ["d", "a", "e", "c", "b"] {
        index.insert(hex, (0, "t".to_owned(), 1), None);
    }
    assert_eq!(index.names_after(None, 3), ["a", "b", "c"]);
    assert_eq!(index.names_after(Some("c"), 3), ["d", "e"]);
    assert_eq!(index.names_after(Some("a"), 2), ["b", "c"]);
    assert!(index.names_after(Some("e"), 3).is_empty());
    assert_eq!(index.names_after(None, 100), ["a", "b", "c", "d", "e"]);
    assert!(index.names_after(None, 0).is_empty());
}

/// Asserts that a pass with nothing due takes no name, however many objects the cache holds: 18
/// objects of no bytes under a bound of 20 (the high mark of it is 18, and the count is not over
/// it) and a pass of the eviction that holds no name at all; one object more and the pass is due,
/// and takes the 4 oldest, down to the low mark of 15 (a batch of 5, the most it holds).
#[tokio::test]
async fn a_pass_with_nothing_due_holds_no_names() {
    let rig = rig("tscache-bounds-nothing");
    let sized = Rig::new("tscache-bounds-nothing-bytes");
    for n in 0..20 {
        let key = format!("cas/b/k{n}");
        sized.put(&key, &pattern(10)).await;
        assert_eq!(sized.get(&key).await.unwrap().len(), 10);
    }
    sized.disk.set_space(1000, 1000);
    assert_eq!(sized.cache.evict(), Pass::default());
    assert_eq!(sized.cache.inner.index_bounds.names_most(), (0, 0));

    zeros(&rig, 0, 18).await;
    rig.cache.inner.index_bounds.lower(20, 5, SCRUB_BATCH);
    assert_eq!(rig.cache.evict(), Pass::default());
    assert_eq!(rig.cache.inner.index_bounds.names_most(), (0, 0));
    assert_eq!(rig.cache.held(), (0, 18));

    // One more is 19, over the high mark: the fill's pass takes the 4 oldest, down to 15.
    zeros(&rig, 18, 19).await;
    assert_eq!(rig.cache.held(), (0, 15));
    assert_eq!(rig.cache.counters().evictions(Evicted::Count), 4);
    assert!(!rig.has_file(&zero(3)));
    assert!(rig.has_file(&zero(4)));
    assert_eq!(rig.cache.inner.index_bounds.names_most().0, 5);
}

/// Asserts that a cache with a bound of 20 objects, filled with 30 objects of no bytes (which cost
/// the byte budget nothing), ends at or under the bound with the oldest objects gone and the
/// newest kept, in order; that every read was answered; that the objects went for the count
/// (`reason="count"`), none for the budget or the floor; and that no pass held more than a batch.
#[tokio::test]
async fn objects_of_no_bytes_past_the_bound_evict_the_oldest() {
    let rig = rig("tscache-bounds-zeros");
    rig.cache.inner.index_bounds.lower(20, 4, SCRUB_BATCH);
    zeros(&rig, 0, 30).await;

    let (bytes, kept) = rig.cache.held();
    assert_eq!(bytes, 0);
    assert!((1..=20).contains(&kept), "{kept}");
    for n in 0..30 {
        assert_eq!(rig.has_file(&zero(n)), n >= 30 - kept, "z{n}");
    }
    let wanted: Vec<String> = (30 - kept..30).map(|n| name_of(&zero(n)).hex).collect();
    assert_eq!(order(&rig), wanted);
    let counters = rig.cache.counters();
    assert_eq!(counters.evictions(Evicted::Count), (30 - kept) as u64);
    assert_eq!(counters.evictions(Evicted::Budget), 0);
    assert_eq!(counters.evictions(Evicted::Floor), 0);
    let (names, _) = rig.cache.inner.index_bounds.names_most();
    assert!((1..=4).contains(&names), "{names}");
}

/// Asserts a pass over the mark of the count: 25 objects of no bytes under a bound of 20 (marks 18
/// and 15) are 10 due, the oldest 10 go in the order of their use, the pass held no more than a
/// batch of 3 names at a time, and the objects left are the 15 newest in order.
#[tokio::test]
async fn a_pass_over_the_mark_holds_one_batch_and_evicts_the_oldest_first() {
    let rig = rig("tscache-bounds-batches");
    zeros(&rig, 0, 25).await;
    rig.cache.inner.index_bounds.lower(20, 3, SCRUB_BATCH);

    let pass = rig.cache.evict();
    let want = Pass {
        evicted: 10,
        freed: 0,
        pinned: 0,
        pin_skips: 0,
    };
    assert_eq!(pass, want);
    assert_eq!(rig.cache.inner.index_bounds.names_most(), (3, 0));
    assert_eq!(rig.cache.held(), (0, 15));
    let wanted: Vec<String> = (10..25).map(|n| name_of(&zero(n)).hex).collect();
    assert_eq!(order(&rig), wanted);
    for n in 0..10 {
        assert!(!rig.has_file(&zero(n)), "z{n}");
    }
    assert_eq!(rig.cache.counters().evictions(Evicted::Count), 10);
    // Another pass finds the count at the low mark, under the high one: nothing is due.
    assert_eq!(rig.cache.evict(), Pass::default());
    assert_eq!(rig.cache.inner.index_bounds.names_most(), (3, 0));
}

/// Asserts that the bytes still decide the order when the cache is over its budget, with batches
/// of 2: the oldest five of ten objects go, as with one batch of all, and the bytes are charged to
/// the budget.
#[tokio::test]
async fn the_order_of_eviction_by_bytes_is_the_same_in_batches() {
    let rig = Rig::with("tscache-bounds-bytes", |config| {
        config.budget = 1000;
        config.high_water = 90;
        config.low_water = 50;
        config.free_floor = 0;
        config.critical = 100;
    });
    rig.disk.set_space(1000, 1000);
    rig.cache
        .inner
        .index_bounds
        .lower(MOST_CACHE_OBJECTS, 2, SCRUB_BATCH);
    for n in 0..9 {
        let key = format!("cas/b/k{n}");
        rig.put(&key, &pattern(100)).await;
        assert_eq!(rig.get(&key).await.unwrap().len(), 100);
    }
    let _ = rig.get("cas/b/k0").await.unwrap();
    rig.put("cas/b/k9", &pattern(100)).await;
    let _ = rig.get("cas/b/k9").await.unwrap();

    assert_eq!(rig.cache.held(), (500, 5));
    for gone in 1..=5 {
        assert!(!rig.has_file(&format!("cas/b/k{gone}")), "k{gone}");
    }
    for kept in [0, 6, 7, 8, 9] {
        assert!(rig.has_file(&format!("cas/b/k{kept}")), "k{kept}");
    }
    assert_eq!(rig.cache.counters().evictions(Evicted::Budget), 5);
    assert_eq!(rig.cache.inner.index_bounds.names_most(), (2, 0));
}

/// Asserts that objects skipped for another link do not end the walk: 25 objects of no bytes under
/// a bound of 20, the oldest two linked from elsewhere, with batches of 2 (a whole batch is
/// skipped): the two stay, counted as skipped, and the next ten in the order go.
#[tokio::test]
async fn a_batch_of_skipped_objects_does_not_end_the_walk() {
    let rig = rig("tscache-bounds-linked");
    zeros(&rig, 0, 25).await;
    for n in 0..2 {
        let elsewhere = rig.dir.path().join(format!("a-job-tree-file-{n}"));
        std::fs::hard_link(rig.file(&zero(n)), elsewhere).unwrap();
    }
    rig.cache.inner.index_bounds.lower(20, 2, SCRUB_BATCH);

    let pass = rig.cache.evict();
    assert_eq!((pass.evicted, pass.pinned), (10, 2));
    assert_eq!(rig.cache.held(), (0, 15));
    for n in [0, 1, 12, 24] {
        assert!(rig.has_file(&zero(n)), "z{n}");
    }
    for n in 2..12 {
        assert!(!rig.has_file(&zero(n)), "z{n}");
    }
}

/// Asserts that a pass that can remove nothing ends: 6 objects of no bytes under a bound of 4, all
/// linked from elsewhere, are skipped batch after batch to the end of the order, and none is
/// removed.
#[tokio::test]
async fn a_pass_that_can_remove_nothing_ends() {
    let rig = rig("tscache-bounds-all-linked");
    zeros(&rig, 0, 6).await;
    for n in 0..6 {
        let elsewhere = rig.dir.path().join(format!("a-job-tree-file-{n}"));
        std::fs::hard_link(rig.file(&zero(n)), elsewhere).unwrap();
    }
    rig.cache.inner.index_bounds.lower(4, 2, SCRUB_BATCH);

    let pass = rig.cache.evict();
    assert_eq!((pass.evicted, pass.pinned), (0, 6));
    assert_eq!(rig.cache.held(), (0, 6));
    assert_eq!(rig.cache.inner.index_bounds.names_most(), (2, 0));
}

/// Asserts that the scrub walks by a cursor in batches of 2 and misses no object: 5 objects, of
/// which the first, third and last in the order of the names are rotten, are all read in one
/// round and the three dropped, and no batch held more than 2 names.
#[tokio::test]
async fn the_scrub_walks_in_batches_and_visits_every_object() {
    let rig = Rig::new("tscache-bounds-scrub");
    rig.cache
        .inner
        .index_bounds
        .lower(MOST_CACHE_OBJECTS, EVICT_BATCH, 2);
    let mut keys = fill(&rig, 5, 100).await;
    keys.sort_by_key(|key| name_of(key).hex);
    for at in [0, 2, 4] {
        rot(&rig, &keys[at]);
    }

    let mut state = Scrubber::new(10_000);
    let pass = rig.cache.scrub_once(&mut state);
    assert_eq!((pass.scrubbed, pass.dropped), (5, 3));
    assert_eq!(rig.cache.held().1, 2);
    assert_eq!(rig.cache.inner.index_bounds.names_most(), (0, 2));
    assert_eq!(read(&rig.cache.counters().scrub_mismatches), 3);
}

/// Asserts that the rounds go as with one batch of all names: with batches of 2 and a credit for
/// 250 bytes a tick, 5 objects of 100 bytes are scrubbed 3, 2 and 3 at the ticks (the third starts
/// a new round), and a cache of no objects ends a tick with nothing scrubbed.
#[tokio::test]
async fn a_round_in_batches_scrubs_the_same_objects_a_tick_as_before() {
    let rig = Rig::new("tscache-bounds-scrub-rate");
    rig.cache
        .inner
        .index_bounds
        .lower(MOST_CACHE_OBJECTS, EVICT_BATCH, 2);
    fill(&rig, 5, 100).await;
    let mut state = Scrubber::new(250);
    let counts: Vec<usize> = (0..3)
        .map(|_| rig.cache.scrub_once(&mut state).scrubbed)
        .collect();
    assert_eq!(counts, [3, 2, 3]);

    let empty = Rig::new("tscache-bounds-scrub-empty");
    empty
        .cache
        .inner
        .index_bounds
        .lower(MOST_CACHE_OBJECTS, EVICT_BATCH, 2);
    let mut state = Scrubber::new(250);
    assert_eq!(empty.cache.scrub_once(&mut state).scrubbed, 0);
    assert_eq!(empty.cache.scrub_once(&mut state).scrubbed, 0);
}
