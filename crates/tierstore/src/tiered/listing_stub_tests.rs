//! The listings of a proxy where the hot tier may hold stubs (`drop_stubs`): a zero-byte hot entry
//! whose key the cold page also lists costs one hot HEAD, a stub is left to the cold entry and a
//! real empty object is listed from hot. Each is made of the whole listing and of a page, over
//! the format that lists on entries and the one that lists on markers.
//!
//! The tiers are the memory backends of `mark_rig.rs`, behind fault injectors that count the HEADs.

use std::sync::Arc;

use bytes::Bytes;

use crate::tiered::mark_rig::{ACTIVE_MARKS, ENTRIES, MarkRig};
use crate::{Backend, Error, Listed, MarkerState, Op, Phase, Proxy, Stub};

/// The listing of everything, whole or by a page of ten.
async fn listed(proxy: Arc<Proxy>, whole: bool) -> Result<Vec<Listed>, Error> {
    if whole {
        proxy.list("").await
    } else {
        proxy.list_page("", None, 10).await
    }
}

/// Every way the proxy lists: on entries and on markers, the whole listing and a page.
fn every_way() -> Vec<(&'static str, bool)> {
    let mut ways = Vec::new();
    for format in [ENTRIES, ACTIVE_MARKS] {
        for whole in [true, false] {
            ways.push((format, whole));
        }
    }
    ways
}

fn names(listed: &[Listed]) -> Vec<&str> {
    listed.iter().map(|object| object.key.as_str()).collect()
}

/// Leaves the stub of an evicted object at `key` of the hot tier of the rig.
async fn stub_at(rig: &MarkRig, key: &str) {
    let stub = Stub::of("tag-of-the-evicted-object", None);
    rig.hot_mem.put_stub(key, &stub, None).await.unwrap();
}

/// Leaves a real object of no bytes at `key` of the hot tier of the rig.
async fn empty_at(rig: &MarkRig, key: &str) {
    rig.hot_mem.put(key, Bytes::new()).await.unwrap();
}

/// How many HEADs the hot tier has had of `key`.
fn heads(rig: &MarkRig, key: &str) -> u64 {
    rig.hot_faults.calls_on(Op::Head, key)
}

/// Asserts that a listing shows a key whose hot entry is a stub once, with the entry of the cold
/// tier (its size, tag and time), after one HEAD of the stub, and a hot object with bytes as the
/// hot tier lists it with no HEAD.
/// Catches: a stub listed as an empty object, and a HEAD for every entry of the hot page.
#[tokio::test]
async fn a_listing_leaves_the_stub_of_a_key_cold_lists_to_the_cold_entry() {
    for (format, whole) in every_way() {
        let rig = MarkRig::new(format).await;
        rig.put_cold("k", "0123456789").await;
        stub_at(&rig, "k").await;
        rig.put_hot("n", "abc").await;
        let cold = rig.cold_mem.head("k").await.unwrap();

        let page = listed(rig.proxy.clone(), whole).await.unwrap();
        let sizes: Vec<u64> = page.iter().map(|object| object.size).collect();
        let way = format!("{format} {whole}");
        assert_eq!(names(&page), ["k", "n"], "{way}");
        assert_eq!(sizes, [10, 3], "{way}");
        assert_eq!((&page[0].tag, page[0].modified), (&cold.tag, cold.modified));
        assert_eq!(heads(&rig, "k"), 1, "{way}");
        assert_eq!(heads(&rig, "n"), 0, "{way}");
    }
}

/// Asserts that a listing shows an object of no bytes that both tiers list as the hot tier's (its
/// size is zero), after the one HEAD that found it no stub.
/// Catches: a real empty object dropped for a stub, which would show the cold entry of the object
/// it replaced.
#[tokio::test]
async fn a_listing_keeps_an_empty_object_that_both_tiers_list() {
    for (format, whole) in every_way() {
        let rig = MarkRig::new(format).await;
        empty_at(&rig, "e").await;
        rig.put_cold("e", "cold").await;

        let page = listed(rig.proxy.clone(), whole).await.unwrap();
        let way = format!("{format} {whole}");
        assert_eq!(names(&page), ["e"], "{way}");
        assert_eq!(page[0].size, 0, "{way}");
        assert_eq!(heads(&rig, "e"), 1, "{way}");
    }
}

/// Asserts that a zero-byte hot entry the cold tier does not list is listed with no HEAD (an
/// evicted key is listed by the cold tier, so a stub is never one of these).
/// Catches: a HEAD for every empty object of the hot page.
#[tokio::test]
async fn a_listing_sends_no_head_for_an_empty_entry_the_cold_tier_does_not_list() {
    for (format, whole) in every_way() {
        let rig = MarkRig::new(format).await;
        empty_at(&rig, "z").await;
        rig.put_cold("c", "cold").await;

        let page = listed(rig.proxy.clone(), whole).await.unwrap();
        let way = format!("{format} {whole}");
        assert_eq!(names(&page), ["c", "z"], "{way}");
        assert_eq!(page[1].size, 0, "{way}");
        assert_eq!(heads(&rig, "z"), 0, "{way}");
    }
}

/// Asserts that a proxy with no marks bucket, whose hot tier holds no stub, lists a zero-byte hot
/// entry as the hot tier's and sends no HEAD, whole or by page.
/// Catches: a HEAD sent by a proxy that cannot hold stubs.
#[tokio::test]
async fn a_listing_without_a_marks_bucket_sends_no_head() {
    for whole in [true, false] {
        let rig = MarkRig::tuned(ENTRIES, |config| config.marks = None).await;
        empty_at(&rig, "k").await;
        rig.put_cold("k", "cold").await;

        let page = listed(rig.proxy.clone(), whole).await.unwrap();
        assert_eq!(names(&page), ["k"], "{whole}");
        assert_eq!(page[0].size, 0, "{whole}");
        assert_eq!(heads(&rig, "k"), 0, "{whole}");
    }
}

/// Asserts that a key whose empty hot entry is gone by the time of its HEAD (a delete came between
/// the hot page and the HEAD) is listed from the cold entry.
/// Catches: an entry listed from the hot page that no longer exists.
#[tokio::test]
async fn a_listing_whose_head_finds_the_entry_gone_lists_the_cold_entry() {
    for (format, whole) in every_way() {
        let rig = MarkRig::new(format).await;
        empty_at(&rig, "k").await;
        rig.put_cold("k", "cold").await;
        let held = rig.hot.gate(Op::Head, "k", Phase::Pre);
        let task = tokio::spawn(listed(rig.proxy.clone(), whole));
        held.parked().await;
        rig.hot_mem.delete("k").await.unwrap();
        assert!(held.release());

        let page = task.await.unwrap().unwrap();
        let way = format!("{format} {whole}");
        assert_eq!(names(&page), ["k"], "{way}");
        assert_eq!(page[0].size, 4, "{way}");
    }
}

/// Asserts that a listing whose HEAD of a zero-byte entry fails is that failure, for a stub and
/// for an object of no bytes.
/// Catches: a failed HEAD taken for "no stub" and listed.
#[tokio::test]
async fn a_listing_whose_head_fails_is_that_failure() {
    for (format, whole) in every_way() {
        for stub in [true, false] {
            let rig = MarkRig::new(format).await;
            rig.put_cold("k", "cold").await;
            if stub {
                stub_at(&rig, "k").await;
            } else {
                empty_at(&rig, "k").await;
            }
            let failure = Error::Other("the HEAD failed".to_owned());
            rig.hot_faults.fail_next_on(Op::Head, "k", failure.clone());

            let page = listed(rig.proxy.clone(), whole).await;
            let way = format!("{format} {whole} {stub}");
            assert_eq!(page.map(|page| page.len()), Err(failure), "{way}");
        }
    }
}

/// Asserts that a key whose hot entry is a stub is decided by its marker as a key only the cold
/// tier lists: dropped under a `gone` marker, where the re-read of the hot tier finds the stub and
/// no object, and kept under a marker that is not `gone`.
/// Catches: a stub that the listing takes for the object a put made after the delete, which would
/// list a key the delete removed.
#[tokio::test]
async fn a_listing_drops_a_stub_under_a_gone_marker_and_keeps_it_under_another() {
    for whole in [true, false] {
        let rig = MarkRig::new(ACTIVE_MARKS).await;
        for key in ["d", "g"] {
            rig.put_cold(key, "cold").await;
            stub_at(&rig, key).await;
        }
        rig.mark("d", MarkerState::Dirty, false).await;
        rig.mark("g", MarkerState::Dirty, true).await;

        let page = listed(rig.proxy.clone(), whole).await.unwrap();
        assert_eq!(names(&page), ["d"], "{whole}");
        assert_eq!(page[0].size, 4, "{whole}");
        assert_eq!(rig.marks_faults.calls_on(Op::Get, "g"), 1, "{whole}");
        assert_eq!(heads(&rig, "g"), 2, "{whole}");
        assert_eq!(heads(&rig, "d"), 1, "{whole}");
    }
}
