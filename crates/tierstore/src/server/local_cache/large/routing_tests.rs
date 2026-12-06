//! Which reads the large-object path takes and which it leaves to the path of `obj/`: the size
//! the read's own GET answers decides whether `LOCATE` is asked at all (a small object makes no
//! `LOCATE`), what `LOCATE` then says of the key decides whether the read is the engine's, and
//! what the front remembers of the answer (the generation and size of a large object, a
//! definitive miss for [`MISS_TTL`]) decides whether it asks again. Every count is compared with
//! the calls the fake upstreams saw: the GETs of the cache's own upstream (`rig.rig`) and the
//! `LOCATE`s of the engine's. Time is the cache's clock, moved by hand.

use std::sync::Arc;

use tierstore_fetch::EngineConfig;
use tierstore_fetch_api::ids::PackKey;
use tierstore_fetch_api::upstream::{DeviceRef, Located, Location, NotDefinitive, UpstreamError};
use tierstore_format::ids::{Generation, NodeId};

use super::testing::{HOLDER, LIMIT, LargeRig, MIB, collect, generation, hot, object, span};
use super::{LargeCounts, LargeObjects, LargeParts, MISS_TTL, S3_CLIENT, TagOf};
use crate::server::local_cache::RangeWant;
use crate::server::local_cache::metrics::read as counter;
use crate::server::local_cache::testing::{Rig, digest, pattern, settled};
use crate::{Backend as _, Error, Op};

/// The key of a large object.
const BIG: &str = "cas/big";

/// The milliseconds of [`MISS_TTL`].
fn ttl() -> u64 {
    u64::try_from(MISS_TTL.as_millis()).unwrap()
}

/// The counts the path has made now.
fn counts(rig: &LargeRig) -> LargeCounts {
    rig.large.counters().counts()
}

/// The `LOCATE`s the front asked (the engine asks its own when it fills, and the fake upstream
/// records both).
fn asked(rig: &LargeRig) -> u64 {
    counts(rig).locates
}

/// An upstream error of the kind a `LOCATE` can fail with.
fn failure() -> UpstreamError {
    UpstreamError::NotFound {
        key: PackKey(BIG.to_owned()),
        device: DeviceRef::Hot(NodeId(1)),
    }
}

/// Asserts that a small object is read by the path of `obj/` from the cache's own upstream, with
/// no `LOCATE` at all (the GET's answer said it is small), and that the engine is not asked for a
/// byte or a fill. Before the read's GET was sent first, this read asked `LOCATE` once.
#[tokio::test]
async fn a_small_object_is_read_by_the_path_of_obj_from_the_cache_upstream() {
    let rig = LargeRig::new("routing-small");
    let bytes = object(LIMIT, 1);
    rig.stored("cas/small", &bytes, generation(1));
    let before = rig.rig.calls(Op::Get);
    let (meta, _, got) = rig.read("cas/small", None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(meta.size, LIMIT);
    assert_eq!(rig.rig.calls(Op::Get), before + 1);
    assert_eq!(rig.locates(), 0);
    assert_eq!(
        counts(&rig),
        LargeCounts {
            small: 1,
            ..LargeCounts::default()
        }
    );
    assert!(rig.gets().is_empty());
    let stats = rig.engine.stats();
    assert_eq!((stats.gets, stats.fills), ([0; 4], 0));
    assert!(rig.entry("cas/small", generation(1)).is_none());
}

/// Asserts that a key under no `cache=true` policy is never located: the cache's own path serves
/// it, and no count of the large-object path moves.
#[tokio::test]
async fn a_key_under_no_cache_policy_is_not_located_and_is_served_as_before() {
    let rig = LargeRig::new("routing-no-policy");
    let bytes = object(3 * MIB, 2);
    rig.stored("other/x", &bytes, generation(2));
    let before = rig.rig.calls(Op::Get);
    let (_, _, got) = rig.read("other/x", None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(rig.rig.calls(Op::Get), before + 1);
    assert_eq!(asked(&rig), 0);
    assert_eq!(counts(&rig), LargeCounts::default());
    assert!(rig.gets().is_empty());
}

/// Asserts that a key already held whole in `obj/` is not asked about again: the first read of a
/// small object fills `obj/` with its GET alone (no `LOCATE`), and the second asks nobody and is
/// not counted as small again.
#[tokio::test]
async fn a_key_held_whole_in_obj_makes_no_locate() {
    let rig = LargeRig::new("routing-held");
    let bytes = object(MIB / 2, 3);
    rig.stored("cas/held", &bytes, generation(3));
    rig.read("cas/held", None).await.unwrap();
    // The copy of the read is kept after its last byte.
    settled(&rig.rig.cache).await;
    assert!(rig.rig.has_file("cas/held"));
    assert_eq!(asked(&rig), 0);
    let before = rig.rig.calls(Op::Get);
    let (_, _, got) = rig.read("cas/held", None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(asked(&rig), 0);
    assert_eq!(rig.rig.calls(Op::Get), before);
    assert_eq!(counts(&rig).locates, 0);
    assert_eq!(counts(&rig).small, 1);
}

/// Asserts that a location without a size is not routable: a large object (its GET answered over
/// the limit) whose `LOCATE` gives no size is counted `unroutable`, the engine is not asked, and
/// the read is served from the GET's answer. (The object is large now: a small one never asks
/// `LOCATE`.)
#[tokio::test]
async fn a_location_without_a_size_is_unroutable_and_served_as_before() {
    let rig = LargeRig::new("routing-no-size");
    let bytes = object(3 * MIB, 4);
    let location = Location {
        generation: generation(4),
        size: None,
        sources: vec![hot(3 * MIB)],
        conflicts: Vec::new(),
    };
    rig.insert("cas/nosize", &bytes, generation(4), location);
    let (_, _, got) = rig.read("cas/nosize", None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(
        counts(&rig),
        LargeCounts {
            locates: 1,
            unroutable: 1,
            ..LargeCounts::default()
        }
    );
    assert!(rig.gets().is_empty());
}

/// Asserts that a location that names a generation and a size over the limit but no source is
/// routed to the engine (after the read's GET answered a large object and `LOCATE` found it),
/// whose fill finds no copy: the read is `Unavailable` (a `503`), counted as a failed fill, and
/// no GET is sent to the engine's upstream: a fill of the engine that fails after routing is the
/// read's error, not a read from the GET's answer.
#[tokio::test]
async fn a_location_with_no_source_is_routed_and_its_fill_fails() {
    let rig = LargeRig::new("routing-no-source");
    let bytes = object(3 * MIB, 5);
    let location = Location {
        generation: generation(5),
        size: Some(3 * MIB),
        sources: Vec::new(),
        conflicts: Vec::new(),
    };
    rig.insert("cas/nosource", &bytes, generation(5), location);
    let error = rig.read("cas/nosource", None).await.unwrap_err();
    assert!(matches!(error, Error::Unavailable(_)), "{error:?}");
    assert_eq!(
        counts(&rig),
        LargeCounts {
            locates: 1,
            routed: 1,
            fill_failures: 1,
            ..LargeCounts::default()
        }
    );
    assert!(rig.gets().is_empty());
}

/// Asserts that a definitive miss of `LOCATE`, asked once the read's GET found a large object, is
/// remembered for [`MISS_TTL`] of the cache's clock without failing the read: the read is served
/// from its GET's answer; a read within the TTL asks no `LOCATE` (counted a miss again) and is
/// served from its GET too; one after it asks `LOCATE` again, finds the object, and is routed to
/// the engine. (A key that is not in the upstream is the `404` of the GET: see
/// `a_key_not_in_the_upstream_is_the_404_of_its_get_with_no_locate`.)
#[tokio::test]
async fn a_definitive_miss_is_remembered_for_the_ttl_and_asked_again_after_it() {
    let rig = LargeRig::new("routing-miss");
    let bytes = object(3 * MIB, 6);
    rig.stored(BIG, &bytes, generation(6));
    rig.upstream.script_locate(Ok(Located::DefinitiveMiss));
    let (meta, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(meta.size, 3 * MIB);
    assert_eq!((asked(&rig), counts(&rig).misses), (1, 1));
    assert_eq!(counts(&rig).routed, 0);
    rig.rig.clock.advance(ttl() - 1);
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!((asked(&rig), counts(&rig).misses), (1, 2));
    assert_eq!(counts(&rig).routed, 0);
    assert!(rig.gets().is_empty());
    rig.rig.clock.advance(2);
    let (meta, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(meta.size, 3 * MIB);
    assert_eq!(meta.tag, generation(6).to_string());
    assert_eq!(asked(&rig), 2);
    assert_eq!((counts(&rig).misses, counts(&rig).routed), (2, 1));
}

/// Asserts that a miss which is not definitive (an index still being built), answered by `LOCATE`
/// after the read's GET found a large object, leaves the read with the GET's answer (the right
/// bytes, counted `unavailable`, nothing routed, no `503`) and is not remembered: the next read
/// asks `LOCATE` again and is routed to the engine once it is there.
#[tokio::test]
async fn a_miss_that_is_not_definitive_is_unavailable_and_not_remembered() {
    let rig = LargeRig::new("routing-indexing");
    let bytes = object(3 * MIB, 7);
    rig.stored(BIG, &bytes, generation(7));
    rig.upstream
        .script_locate(Ok(Located::NotDefinitive(NotDefinitive::Indexing)));
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!((asked(&rig), counts(&rig).unavailable), (1, 1));
    assert_eq!(counts(&rig).routed, 0);
    assert!(rig.gets().is_empty());
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(asked(&rig), 2);
    assert_eq!(counts(&rig).unavailable, 1);
    assert_eq!(counts(&rig).misses, 0);
    assert_eq!(counts(&rig).routed, 1);
}

/// Asserts the same of an answer from too few nodes: the read is served from its GET, counted
/// `unavailable`, and the next read asks again.
#[tokio::test]
async fn too_few_answers_is_unavailable_and_not_remembered() {
    let rig = LargeRig::new("routing-too-few");
    let bytes = object(3 * MIB, 8);
    rig.stored(BIG, &bytes, generation(8));
    rig.upstream
        .script_locate(Ok(Located::NotDefinitive(NotDefinitive::TooFewAnswers)));
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!((asked(&rig), counts(&rig).unavailable), (1, 1));
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!((asked(&rig), counts(&rig).unavailable), (2, 1));
    assert_eq!(counts(&rig).routed, 1);
}

/// Asserts that a large object whose `LOCATE` fails after its GET answered is served from the
/// GET's answer: the read succeeds with the object's bytes, the failure is counted `unavailable`,
/// nothing is routed and the engine is not asked; the failure is not remembered, so the next read
/// asks `LOCATE` again and is routed. (Before the read's GET was sent first, this was a `503`
/// naming `LOCATE failed`.)
#[tokio::test]
async fn a_large_object_whose_locate_fails_after_its_get_is_served_from_the_get() {
    let rig = LargeRig::new("routing-locate-error");
    let bytes = object(3 * MIB, 9);
    rig.stored(BIG, &bytes, generation(9));
    rig.upstream.script_locate(Err(failure()));
    let (meta, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(meta.size, 3 * MIB);
    assert_eq!((asked(&rig), counts(&rig).unavailable), (1, 1));
    assert_eq!(counts(&rig).routed, 0);
    assert!(rig.gets().is_empty());
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(asked(&rig), 2);
    assert_eq!((counts(&rig).unavailable, counts(&rig).routed), (1, 1));
}

/// Asserts that a delete through the cache forgets a known large object: the next read asks
/// `LOCATE` again, where without the delete it would not. (The delete removes the object from the
/// cache's upstream too, the one store of production, so the test puts it back.)
#[tokio::test]
async fn a_delete_through_the_cache_forgets_a_known_large_object() {
    let rig = LargeRig::build(
        "routing-delete",
        usize::MAX,
        EngineConfig::default(),
        |config| config.write_through = true,
        |store| store,
    );
    let bytes = object(3 * MIB, 10);
    rig.stored(BIG, &bytes, generation(10));
    rig.read(BIG, None).await.unwrap();
    rig.read(BIG, None).await.unwrap();
    assert_eq!((asked(&rig), counts(&rig).known), (1, 1));
    rig.rig.cache.delete(BIG).await.unwrap();
    rig.stored(BIG, &bytes, generation(10));
    rig.read(BIG, None).await.unwrap();
    assert_eq!((asked(&rig), counts(&rig).known), (2, 1));
}

/// Asserts that a put through the cache forgets a remembered definitive miss: a read of the key
/// within the TTL after the `LOCATE` miss that was remembered makes no `LOCATE` and is served from
/// its GET, and after a put through the cache the next read asks `LOCATE` again and is routed. The
/// object leaves the cache's upstream behind the cache's back first, so that the put can create it.
#[tokio::test]
async fn a_put_through_the_cache_forgets_a_remembered_miss() {
    let rig = LargeRig::build(
        "routing-put",
        usize::MAX,
        EngineConfig::default(),
        |config| config.write_through = true,
        |store| store,
    );
    let bytes = object(3 * MIB, 11);
    rig.stored(BIG, &bytes, generation(11));
    rig.upstream.script_locate(Ok(Located::DefinitiveMiss));
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!((asked(&rig), counts(&rig).misses), (1, 1));
    rig.rig.tamper.memory.delete(BIG).await.unwrap();
    assert!(matches!(rig.open(BIG, None).await, Err(Error::NotFound(_))));
    assert_eq!(asked(&rig), 1);
    rig.rig.cache.put(BIG, bytes.clone()).await.unwrap();
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(asked(&rig), 2);
    assert_eq!(counts(&rig).routed, 1);
}

/// Asserts that a second path is refused while one is attached, and that the attached one is the
/// first.
#[tokio::test]
async fn a_second_large_path_is_not_attached() {
    let rig = LargeRig::new("routing-attach");
    let other = Arc::new(LargeObjects::new(LargeParts {
        engine: rig.engine.clone(),
        upstream: rig.upstream.clone(),
        store: rig.store.clone(),
        holder: HOLDER,
    }));
    assert!(!rig.rig.cache.route_large(other.clone()));
    let attached = rig.rig.cache.large().unwrap();
    assert!(Arc::ptr_eq(attached, &rig.large));
    assert!(!Arc::ptr_eq(attached, &other));
}

/// Asserts that a path with a lookup of the upstream's tags shows its clients the tag the lookup
/// gives the generation (a multipart upload's `<hex>-<parts>`, which no generation spells), and
/// does not route a large object whose generation's tag the lookup does not know: that read is
/// left to the path of `obj/` and counted as not routable.
#[tokio::test]
async fn a_path_with_tags_shows_the_upstreams_tag_and_leaves_an_unknown_one_to_obj() {
    const TAG: &str = "0123456789abcdef0123456789abcdef-2";
    let rig = LargeRig::new("routing-tags");
    let bytes = object(2 * MIB, 14);
    rig.stored("cas/tagged", &bytes, generation(14));
    rig.stored("cas/forgotten", &bytes, generation(15));
    let tags: TagOf = Arc::new(|key: &str, g: Generation| {
        (key == "cas/tagged" && g == generation(14)).then(|| TAG.to_owned())
    });
    let parts = LargeParts {
        engine: rig.engine.clone(),
        upstream: rig.upstream.clone(),
        store: rig.store.clone(),
        holder: HOLDER,
    };
    let large = Arc::new(LargeObjects::new(parts).with_tags(Some(tags)));
    let opened = large.open("cas/tagged", None, LIMIT, 0).await.unwrap();
    let opened = opened.unwrap();
    assert_eq!(opened.meta.tag, TAG);
    assert_eq!(collect(opened.body).await.unwrap(), bytes.to_vec());
    let left = large.open("cas/forgotten", None, LIMIT, 0).await.unwrap();
    assert!(left.is_none());
    let counts = large.counters().counts();
    assert_eq!((counts.routed, counts.unroutable), (1, 1));
}

/// Asserts that a book of one object asks `LOCATE` at every read of two objects read in turn,
/// and that the default book asks once for each.
#[tokio::test]
async fn a_book_of_one_forgets_the_other_object_and_a_larger_book_does_not() {
    let (a, b) = (object(3 * MIB, 12), object(2 * MIB, 13));
    let small = LargeRig::with("routing-book-one", 1, EngineConfig::default());
    let wide = LargeRig::new("routing-book-wide");
    for rig in [&small, &wide] {
        rig.stored("cas/a", &a, generation(12));
        rig.stored("cas/b", &b, generation(13));
        for key in ["cas/a", "cas/b", "cas/a", "cas/b"] {
            let (_, _, got) = rig.read(key, None).await.unwrap();
            let want = if key == "cas/a" { &a } else { &b };
            assert_eq!(got, want.to_vec());
        }
    }
    assert_eq!(asked(&small), 4);
    assert_eq!(counts(&small).known, 0);
    assert_eq!(asked(&wide), 2);
    assert_eq!(counts(&wide).known, 2);
}

/// Asserts that with no large-object path attached a ranged read is served as before, from the
/// cache's upstream, and the cache has none.
#[tokio::test]
async fn a_cache_with_no_large_path_serves_a_ranged_read_as_before() {
    let rig = Rig::new("routing-plain");
    assert!(rig.cache.large().is_none());
    let bytes = pattern(5000);
    rig.put("cas/plain", &bytes).await;
    let opened = rig
        .cache
        .open_read("cas/plain", span(100, 199))
        .await
        .unwrap();
    assert_eq!(opened.meta.size, 5000);
    let got = super::testing::collect(opened.body).await.unwrap();
    assert_eq!(got, bytes[100..200].to_vec());
}

/// Asserts that each read is a client of its own with the S3 bit set: the GETs of two large stored
/// objects carry different clients, each with bit 63, and all the GETs of one read carry one client.
#[tokio::test]
async fn every_read_is_its_own_client_with_the_s3_bit() {
    let rig = LargeRig::new("routing-clients");
    for (key, seed) in [("cas/j1", 14), ("cas/j2", 15), ("cas/j3", 16)] {
        let bytes = object(2 * MIB, seed);
        rig.stored(key, &bytes, generation(seed));
        rig.read(key, None).await.unwrap();
    }
    let gets = rig.gets();
    assert!(gets.len() >= 3);
    assert!(gets.iter().all(|get| get.client.0 & S3_CLIENT == S3_CLIENT));
    let client_of = |key: &str| {
        let clients: Vec<u64> = gets
            .iter()
            .filter(|get| get.key.0 == key)
            .map(|get| get.client.0)
            .collect();
        assert!(!clients.is_empty(), "no GET of {key}");
        assert!(clients.windows(2).all(|pair| pair[0] == pair[1]));
        clients[0]
    };
    let clients = [
        client_of("cas/j1"),
        client_of("cas/j2"),
        client_of("cas/j3"),
    ];
    assert!(clients[0] != clients[1] && clients[1] != clients[2] && clients[0] != clients[2]);
}

/// Asserts that a delete through the cache while a read's `LOCATE` is out (asked after the read's
/// GET found a large object) keeps that read's answer out of the book: the read is served, and
/// the next read asks `LOCATE` again, where it would otherwise take the generation learned before
/// the delete. (The delete removes the object from the cache's upstream too, so the test puts it
/// back.)
#[tokio::test]
async fn a_delete_during_a_locate_keeps_its_answer_out_of_the_book() {
    let rig = LargeRig::build(
        "routing-delete-race",
        usize::MAX,
        EngineConfig::default(),
        |config| config.write_through = true,
        |store| store,
    );
    let bytes = object(3 * MIB, 14);
    rig.stored(BIG, &bytes, generation(14));
    let gate = rig.upstream.hold_locates();
    let (read, ()) = tokio::join!(rig.read(BIG, None), async {
        rig.upstream.located(1).await;
        rig.rig.cache.delete(BIG).await.unwrap();
        gate.add_permits(64);
    });
    assert_eq!(read.unwrap().2, bytes.to_vec());
    assert_eq!((asked(&rig), counts(&rig).known), (1, 0));
    rig.stored(BIG, &bytes, generation(14));
    rig.read(BIG, None).await.unwrap();
    assert_eq!((asked(&rig), counts(&rig).known), (2, 0));
}

/// Asserts that a put through the cache while a read's `LOCATE` is out keeps that read's
/// definitive miss out of the book: the read, which holds its GET's answer, is served (the
/// engine's upstream does not hold the object, so `LOCATE` misses), and the next read, inside the
/// TTL, asks `LOCATE` again and is routed once the engine's upstream has the object. Only the
/// cache's upstream holds the object at first, and it is replaced by the put.
#[tokio::test]
async fn a_put_during_a_locate_keeps_its_miss_out_of_the_book() {
    let rig = LargeRig::build(
        "routing-put-race",
        usize::MAX,
        EngineConfig::default(),
        |config| config.write_through = true,
        |store| store,
    );
    let bytes = object(3 * MIB, 15);
    rig.rig.put(BIG, &bytes).await;
    let gate = rig.upstream.hold_locates();
    // The waiter is polled first, so it waits for the `LOCATE` to arrive.
    let ((), read) = tokio::join!(
        async {
            rig.upstream.located(1).await;
            rig.rig.tamper.memory.delete(BIG).await.unwrap();
            rig.rig.cache.put(BIG, bytes.clone()).await.unwrap();
            gate.add_permits(64);
        },
        rig.read(BIG, None)
    );
    assert_eq!(read.unwrap().2, bytes.to_vec());
    assert_eq!(counts(&rig).misses, 1);
    rig.stored(BIG, &bytes, generation(15));
    let (_, _, served) = rig.read(BIG, None).await.unwrap();
    assert_eq!(served, bytes.to_vec());
    assert_eq!(asked(&rig), 2);
    assert_eq!(counts(&rig).routed, 1);
}

/// Asserts that a key held by an entry by extents (a range of a pack that a fill of ranges
/// kept) is not routed to the engine: a read inside that range asks no `LOCATE`, counts nothing
/// in the path, and is served from the extent with no GET of the cache's upstream.
#[tokio::test]
async fn a_key_held_by_an_entry_by_extents_is_not_located() {
    let rig = LargeRig::new("routing-extents");
    let bytes = object(3 * MIB, 16);
    rig.stored(BIG, &bytes, generation(16));
    let sha256 = digest(&bytes[..1000]);
    let want = RangeWant {
        pack: BIG,
        known: None,
        offset: 0,
        len: 1000,
        sha256: &sha256,
    };
    rig.rig.cache.fill_range(&want).await.unwrap();
    let gets = rig.rig.calls(Op::Get);
    let (_, _, served) = rig.read(BIG, span(100, 199)).await.unwrap();
    assert_eq!(served, bytes[100..200]);
    assert_eq!(rig.rig.calls(Op::Get), gets);
    assert_eq!(counts(&rig), LargeCounts::default());
    assert_eq!(rig.locates(), 0);
}

/// Asserts that `whole_fill_limit` is the last size of the path of `obj/`: an object of exactly
/// that many bytes is served from the cache's own upstream with no GET of the engine, and one of
/// a byte more is routed, served from the engine's upstream with its generation as `If-Match`.
#[tokio::test]
async fn the_limit_is_the_last_size_of_obj_and_one_more_byte_is_routed() {
    let rig = LargeRig::new("routing-limit");
    let at = object(LIMIT, 17);
    rig.stored("cas/at", &at, generation(17));
    let (_, _, served) = rig.read("cas/at", None).await.unwrap();
    assert_eq!(served, at.to_vec());
    assert!(rig.gets().is_empty());
    assert_eq!((counts(&rig).small, counts(&rig).routed), (1, 0));
    assert_eq!(rig.locates(), 0);

    let over = object(LIMIT + 1, 18);
    rig.stored("cas/over", &over, generation(18));
    let (meta, _, served) = rig.read("cas/over", None).await.unwrap();
    assert_eq!(served, over.to_vec());
    assert_eq!(meta.tag, generation(18).to_string());
    assert!(!rig.gets().is_empty());
    assert!(
        rig.gets()
            .iter()
            .all(|get| get.generation == generation(18))
    );
    assert_eq!((counts(&rig).small, counts(&rig).routed), (1, 1));
    assert_eq!(counts(&rig).locates, 1);
}

/// Asserts that a whole read of a small object the cache keeps and does not hold is the read's GET
/// alone: the bytes are right, the cache's upstream is read once, the engine's upstream is never
/// asked (`LOCATE` count 0), the read is counted `small` once, and the copy is kept. Fails on a
/// read that asks `LOCATE` before its GET.
#[tokio::test]
async fn a_small_object_that_misses_is_read_with_its_get_alone_and_no_locate() {
    let rig = LargeRig::new("routing-small-alone");
    let bytes = object(MIB / 2, 21);
    rig.stored("cas/small-alone", &bytes, generation(21));
    let before = rig.rig.calls(Op::Get);
    let (meta, _, got) = rig.read("cas/small-alone", None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(meta.size, MIB / 2);
    assert_eq!(rig.rig.calls(Op::Get), before + 1);
    assert_eq!(rig.locates(), 0);
    assert_eq!(
        counts(&rig),
        LargeCounts {
            small: 1,
            ..LargeCounts::default()
        }
    );
    assert!(rig.gets().is_empty());
    // The copy of the read is kept after its last byte.
    settled(&rig.rig.cache).await;
    assert!(rig.rig.has_file("cas/small-alone"));
}

/// Asserts that a ranged read of a small object the cache does not hold makes no `LOCATE` either:
/// the bytes of the range are right, the engine's upstream is never asked, and the read is counted
/// `small` once. Fails on a read that asks `LOCATE` before its GET.
#[tokio::test]
async fn a_ranged_read_of_a_small_object_that_misses_makes_no_locate() {
    let rig = LargeRig::new("routing-small-range");
    let bytes = object(MIB / 2, 22);
    rig.stored("cas/small-range", &bytes, generation(22));
    let (meta, _, got) = rig.read("cas/small-range", span(100, 199)).await.unwrap();
    assert_eq!(got, bytes[100..200].to_vec());
    assert_eq!(meta.size, MIB / 2);
    assert!(rig.rig.calls(Op::Get) >= 1);
    assert_eq!(
        counts(&rig),
        LargeCounts {
            small: 1,
            ..LargeCounts::default()
        }
    );
    settled(&rig.rig.cache).await;
    assert_eq!(rig.locates(), 0);
    assert!(rig.gets().is_empty());
}

/// Asserts that a key that is not in the upstream is the `404` of the read's own GET: the read is
/// `NotFound`, the cache's upstream is asked once, and no `LOCATE` is asked and no miss is counted
/// (nothing is remembered: the next read asks the upstream again). Fails on a read that asks
/// `LOCATE` before its GET.
#[tokio::test]
async fn a_key_not_in_the_upstream_is_the_404_of_its_get_with_no_locate() {
    let rig = LargeRig::new("routing-404");
    assert!(matches!(
        rig.open("cas/none", None).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(rig.rig.calls_on(Op::Get, "cas/none"), 1);
    assert_eq!(rig.locates(), 0);
    assert_eq!(counts(&rig), LargeCounts::default());
    assert!(matches!(
        rig.open("cas/none", None).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(rig.rig.calls_on(Op::Get, "cas/none"), 2);
    assert_eq!(counts(&rig), LargeCounts::default());
}

/// Asserts the order of a large object's first read and what follows: the read's GET is sent to
/// the cache's upstream and answered (its size is over the limit), `LOCATE` is asked once, and the
/// object is routed, its bytes served through the engine; the book then knows it, so a second
/// read sends no GET to the cache's upstream and asks no `LOCATE` (counted `known`).
#[tokio::test]
async fn a_large_object_is_routed_after_its_get_answers_and_the_book_skips_both_after() {
    let rig = LargeRig::new("routing-large-order");
    let bytes = object(3 * MIB, 23);
    rig.stored(BIG, &bytes, generation(23));
    let (meta, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, bytes.to_vec());
    assert_eq!(meta.tag, generation(23).to_string());
    assert_eq!(rig.rig.calls(Op::Get), 1);
    assert_eq!(asked(&rig), 1);
    assert_eq!(
        counts(&rig),
        LargeCounts {
            locates: 1,
            routed: 1,
            ..LargeCounts::default()
        }
    );
    assert!(!rig.gets().is_empty());

    let (_, _, again) = rig.read(BIG, None).await.unwrap();
    assert_eq!(again, bytes.to_vec());
    assert_eq!(rig.rig.calls(Op::Get), 1);
    assert_eq!(
        counts(&rig),
        LargeCounts {
            locates: 1,
            routed: 2,
            known: 1,
            ..LargeCounts::default()
        }
    );
}

/// Asserts that a whole read of a large object that misses, once its GET answered over the limit
/// and was dropped for the engine's read, gives back what the read's copy had taken: no stage file
/// is left, the one permit of `max_concurrent_fills` is free, and no `fills_skipped*` counter
/// moved; a small object that misses next is copied, not skipped as busy.
#[tokio::test]
async fn a_large_answer_gives_its_copy_place_and_permit_back() {
    let rig = LargeRig::build(
        "routing-gives-back",
        usize::MAX,
        EngineConfig::default(),
        |config| config.max_concurrent_fills = 1,
        |store| store,
    );
    let counters = rig.rig.cache.counters();
    let big = object(3 * MIB, 24);
    rig.stored(BIG, &big, generation(24));
    let (_, _, got) = rig.read(BIG, None).await.unwrap();
    assert_eq!(got, big.to_vec());
    assert_eq!(counts(&rig).routed, 1);
    settled(&rig.rig.cache).await;
    assert_eq!(counter(&counters.staging_files), 0);
    assert_eq!(rig.rig.staged_files(), 0);
    assert_eq!(rig.rig.cache.inner.permits.available_permits(), 1);
    assert!(!rig.rig.has_file(BIG));
    for skipped in [
        &counters.fills_skipped,
        &counters.fills_skipped_busy,
        &counters.fills_skipped_slow,
        &counters.fills_skipped_cut,
    ] {
        assert_eq!(counter(skipped), 0);
    }

    let small = object(MIB / 2, 25);
    rig.stored("cas/after", &small, generation(25));
    let (_, _, got) = rig.read("cas/after", None).await.unwrap();
    assert_eq!(got, small.to_vec());
    settled(&rig.rig.cache).await;
    assert!(rig.rig.has_file("cas/after"));
    assert_eq!(counter(&counters.fills_skipped_busy), 0);
    assert_eq!(counter(&counters.fills_skipped), 0);
}

/// Asserts that an object the book already knows is not located again by a later read, and that
/// the read is then judged by the limit it is given: opened above its size the first time it is
/// routed to the engine (one `LOCATE`), opened at its own size the second time it is `small`, left
/// to the path of `obj/` with no body and no second `LOCATE`, and the book's answer is counted
/// `known` once.
#[tokio::test]
async fn a_known_large_object_is_not_located_again_and_is_small_under_a_larger_limit() {
    let rig = LargeRig::new("routing-known-small");
    let bytes = object(2 * MIB, 26);
    rig.stored("cas/known", &bytes, generation(26));
    let parts = LargeParts {
        engine: rig.engine.clone(),
        upstream: rig.upstream.clone(),
        store: rig.store.clone(),
        holder: HOLDER,
    };
    let large = Arc::new(LargeObjects::new(parts));
    let first = large.open("cas/known", None, LIMIT, 0).await.unwrap();
    let first = first.unwrap();
    assert_eq!(collect(first.body).await.unwrap(), bytes.to_vec());
    let located = large.counters().counts();
    assert_eq!((located.locates, located.routed, located.known), (1, 1, 0));

    let second = large.open("cas/known", None, 2 * MIB, 0).await.unwrap();
    assert!(second.is_none());
    let counts = large.counters().counts();
    assert_eq!(
        (counts.locates, counts.routed, counts.small, counts.known),
        (1, 1, 1, 1)
    );
}
