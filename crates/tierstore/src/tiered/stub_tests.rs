//! The stubs of `docs/design/hot-tier-at-store-speed.md`, section 5, as the proxy sees them: an
//! eviction over a hot tier that judges `If-Match` on a DELETE and keeps write tokens leaves a
//! zero-byte stub at the key in the hot tier, a create-only put is one wave (the object create-only
//! in hot beside the marker) whose 412 for a key held only in cold is the hot store's own refusal
//! of the stub, and reads and listings take a stub for a hot miss.
//!
//! The eviction is the leader's own ([`MarkEvictor`]) over the rig's memory stores, so its requests
//! are not in the logs the tests read; time is the rig's monotonic clock.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;

use super::plain_put_tests::{MARKS_FORMAT, Rig, body, chunks, until_parked};
use crate::{
    Backend, ByteRange, CopyRecords, Error, EvictConfig, Evicted, LeaderLease, MarkEvictor,
    MarkerState, Markers, MarkersConfig, Op, Phase, ReconcilerConfig, RecordingSleeper,
};

fn calls(list: &[(Op, &str)]) -> Vec<(Op, String)> {
    list.iter()
        .map(|(op, key)| (*op, (*key).to_owned()))
        .collect()
}

/// The leader `r1` evicts `key` from the rig's hot tier, its lease taken and its cold copy old
/// enough at once.
pub(super) async fn evict(rig: &Rig, key: &str) -> Evicted {
    let mut base = ReconcilerConfig::new("r1", 1 << 20, rig.hot_mem.clock());
    base.mono = rig.mono.clone();
    base.lease_ttl = Duration::from_secs(3600);
    let lease = LeaderLease::new(rig.hot_mem.clone(), &base);
    assert!(lease.take().await);
    let markers = Markers::with_boot(
        rig.marks_mem.clone(),
        "r1",
        MarkersConfig::default(),
        rig.mono.clone(),
        Arc::new(RecordingSleeper::new()),
        "r1",
    )
    .expect("the default settings hold together");
    let config = EvictConfig {
        evict_min_age: Duration::ZERO,
        ..EvictConfig::default()
    };
    let evictor = MarkEvictor::new(
        rig.hot_mem.clone(),
        rig.cold_mem.clone(),
        markers,
        "hot-marks",
        lease,
        Arc::new(CopyRecords::default()),
        rig.mono.clone(),
        config,
    );
    evictor.evict_one(key).await.unwrap()
}

/// A rig whose key `k` was in both tiers with `text` and was evicted: hot holds its stub.
async fn evicted(text: &str) -> Rig {
    let rig = Rig::new().await;
    rig.seed_hot("k", text).await;
    rig.seed_cold("k", text).await;
    let freed = u64::try_from(text.len()).unwrap();
    let removed = Evicted::Removed {
        freed,
        unreleased: None,
    };
    assert_eq!(evict(&rig, "k").await, removed);
    rig
}

/// The size of the hot object of `key`, if hot has one.
async fn hot_size(rig: &Rig, key: &str) -> Option<u64> {
    rig.hot_mem.head(key).await.ok().map(|meta| meta.size)
}

/// Asserts that a create-only put of a key the eviction left only in cold is refused with 412 by
/// the hot store's own refusal of the stub: the only request to hot is the object's create-only
/// write, cold is never asked, the marker the put created beside it is removed, the stub stays and
/// cold keeps its object. For a streamed and a held body.
/// Catches: a create-only put that asks cold (or reads hot or the marker) before it writes, and an
/// eviction that deletes the hot object instead of leaving a stub, which would let a create-only
/// put with no cold request make a key that exists.
#[tokio::test]
async fn a_create_only_put_of_an_evicted_key_is_412_without_a_cold_request() {
    for stream in [false, true] {
        let rig = evicted("the bytes").await;
        let put = if stream {
            rig.proxy.put_stream("k", Some(3), chunks(&["new"])).await
        } else {
            rig.proxy.put("k", body("new")).await
        };

        assert_eq!(
            put,
            Err(Error::AlreadyExists("k".to_owned())),
            "stream {stream}"
        );
        assert!(rig.cold_faults.call_log().is_empty(), "stream {stream}");
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert!(rig.marker("k").await.is_none(), "stream {stream}");
        assert_eq!(hot_size(&rig, "k").await, Some(0), "stream {stream}");
        assert_eq!(
            rig.cold_text("k").await.as_deref(),
            Some("the bytes"),
            "stream {stream}"
        );
    }
}

/// Asserts that a create-only put of a new key with a small body sends nothing before its two
/// writes and sends them together: when the marker create is held before it reaches the marks
/// bucket, the object write has already reached hot and is the one request hot has seen (no HEAD,
/// no marker read before it); while that write is held after the store took it, the marks bucket
/// has seen nothing. Cold is never asked; the put lands and its marker is `DIRTY`, naming the
/// object's write token for a streamed body. For a streamed and a held body.
/// Catches: the hot HEAD, the cold HEAD or the marker read of the two-wave create-only put.
#[tokio::test]
async fn a_create_only_put_sends_one_wave_when_its_body_is_small() {
    for stream in [false, true] {
        let rig = Rig::new().await;
        let marker_create = rig.marks.gate(Op::Put, "k", Phase::Pre);
        let object_write = rig.hot.gate(Op::Put, "k", Phase::Post);
        let proxy = rig.proxy.clone();
        let mut put = Box::pin(async move {
            if stream {
                proxy.put_stream("k", Some(3), chunks(&["new"])).await
            } else {
                proxy.put("k", body("new")).await
            }
        });

        until_parked(&marker_create, &mut put).await;
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        object_write.parked().await;
        assert!(rig.marks_log().is_empty(), "stream {stream}");
        assert_eq!(
            rig.hot_text("k").await.as_deref(),
            Some("new"),
            "stream {stream}"
        );

        assert!(object_write.release());
        assert!(marker_create.release());
        put.await.unwrap();

        let made = rig.marker("k").await.unwrap();
        let shape = (made.st, made.gone, made.dirty);
        assert_eq!(shape, (MarkerState::Dirty, false, true), "stream {stream}");
        let token = rig.hot_mem.head("k").await.unwrap().write_token;
        let named = if stream { token } else { None };
        assert_eq!(made.put, named, "stream {stream}");
        assert_eq!(rig.marks_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert_eq!(rig.hot_log(), calls(&[(Op::Put, "k")]), "stream {stream}");
        assert!(rig.cold_faults.call_log().is_empty(), "stream {stream}");
    }
}

/// Asserts that a read of a range of an evicted key gives the bytes of the cold object, whether it
/// is a ranged get, a ranged stream or a ranged open, and so does a whole get, while the hot tier
/// holds the key's zero-byte stub.
/// Catches: a stub served as the object (an empty body, or a range past its end as an error), and
/// an eviction that leaves no stub.
#[tokio::test]
async fn a_ranged_read_of_an_evicted_key_reads_cold() {
    let rig = evicted("0123456789").await;
    assert_eq!(hot_size(&rig, "k").await, Some(0));

    let range = ByteRange::new(2, 3);
    let got = rig.proxy.get("k", Some(range)).await.unwrap();
    assert_eq!(got, body("234"));

    let mut stream = rig.proxy.get_stream("k", Some(range)).await.unwrap();
    let mut streamed = Vec::new();
    while let Some(piece) = stream.next().await {
        streamed.extend_from_slice(&piece.unwrap());
    }
    assert_eq!(streamed, b"234");

    let whole = rig.proxy.get("k", None).await.unwrap();
    assert_eq!(whole, body("0123456789"));
    assert_eq!(hot_size(&rig, "k").await, Some(0));
}

/// Asserts that a listing through the proxy shows an evicted key once, with the size of its cold
/// object (whole and by page), while the hot tier's own listing shows the key's zero-byte stub.
/// Catches: a stub listed as an empty object, and an eviction that leaves no stub.
#[tokio::test]
async fn a_listing_shows_the_cold_entry_of_an_evicted_key() {
    let rig = evicted("0123456789").await;
    let in_hot = rig.hot_mem.list("k").await.unwrap();
    let sizes: Vec<(String, u64)> = in_hot.into_iter().map(|o| (o.key, o.size)).collect();
    assert_eq!(sizes, vec![("k".to_owned(), 0)]);
    let cold = rig.cold_mem.head("k").await.unwrap();

    let listed = rig.proxy.list("").await.unwrap();
    let paged = rig.proxy.list_page("", None, 10).await.unwrap();
    for page in [listed, paged] {
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].key, "k");
        assert_eq!(page[0].size, 10);
        assert_eq!(page[0].tag, cold.tag);
        assert_eq!(page[0].modified, cold.modified);
    }
}

/// Asserts that a proxy says a create-only put of a key it holds is refused only after the whole
/// body where it writes on entries: always with no marks bucket, and with one when the kept format
/// object says entries; on markers the refusal is the hot store's own, before the body or after a
/// HEAD of a large one, so a cache over it need not send a HEAD of its own.
/// Catches: a proxy on markers that tells its cache to HEAD before every put, and a proxy on
/// entries that tells it not to.
#[tokio::test]
async fn a_proxy_refuses_a_held_key_after_the_body_only_where_it_writes_entries() {
    let entries = r#"{"epoch":2,"phase":"active"}"#;
    let cases = [
        (MARKS_FORMAT, false, true),
        (entries, false, true),
        (MARKS_FORMAT, true, false),
        (entries, true, true),
    ];
    for (format, has_marks, refuses) in cases {
        let rig = Rig::with(format, |config| {
            if !has_marks {
                config.marks = None;
            }
        })
        .await;
        let _ = rig.proxy.inner.format_state().await;
        let says = rig.proxy.refuses_held_key_after_body();
        assert_eq!(says, refuses, "{format} with a marks bucket {has_marks}");
    }
}
