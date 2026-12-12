//! The outbox under claims (slice C1 of `docs/design/write-behind-ownership.md`): no write is
//! taken behind without a live claim on its key's claimable prefix, a trailer that finds the claim
//! gone makes its record void with its body still readable once, and a release counts what has
//! not passed.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use tierstore_journal::fake::MemFs;
use tierstore_limits::Manager;

use crate::server::outbox::claims::{Asked, ClaimError};
use crate::server::outbox::files::LaneName;
use crate::server::outbox::format::Level;
use crate::server::outbox::node::{Behind, Gate, OpenPrefix, Outbox, Reserve, Slot, Wrote};
use crate::server::outbox::node_tests::settings;
use crate::{Backend, Clock, MemoryBackend, Mono, PartBody, TestClock, TokioSleeper};

const MINUTE: u64 = 60_000;

/// An outbox whose keys under `wb/` are claimed a segment below it, by the node `node-a`, with its
/// claim objects in `store` and its deadlines on `boot`.
fn claiming(store: &Arc<MemoryBackend>, boot: &Arc<Mono>) -> Outbox {
    let mut settings = settings();
    settings.open[0].claim_segments = NonZeroU32::new(1);
    settings.state_prefix = Some("state/".to_owned());
    settings.node = "node-a".to_owned();
    let upstream: Arc<dyn Backend> = store.clone();
    let opened = Outbox::open(
        Arc::new(MemFs::<LaneName>::default()),
        &settings,
        Arc::clone(&upstream),
        Arc::new(TestClock::new()),
        Arc::new(TokioSleeper),
        Manager::unlimited(),
    );
    let boot: Arc<dyn Clock> = boot.clone();
    opened.unwrap().with_claims(upstream, boot)
}

/// A `disk` write under `wb/`, whose keys are claimed a segment below it.
fn behind() -> Behind {
    Behind {
        level: Level::Disk,
        open: OpenPrefix {
            prefix: "wb/".to_owned(),
            order: None,
            claim_segments: NonZeroU32::new(1),
        },
    }
}

fn body(bytes: &'static [u8]) -> PartBody<'static> {
    stream::iter([Ok(Bytes::from_static(bytes))]).boxed()
}

fn slot(outbox: &Outbox, key: &str) -> Slot {
    match outbox.reserve(&behind(), key) {
        Reserve::Behind(slot) => slot,
        _ => panic!("{key} goes behind"),
    }
}

async fn put(outbox: &Outbox, key: &str) {
    let way = behind();
    let wrote = outbox.put_or_void(slot(outbox, key), &way, key, false, None, body(b"x"));
    assert!(matches!(wrote.await.unwrap(), Wrote::Behind(_)), "{key}");
}

/// Asserts that no write is taken behind (answered at `page` or `disk`) under a claimable prefix
/// the node holds no live claim on: before the claim, after its deadline and after its release; a
/// write is taken only while the claim is live, under the generation the node holds.
#[tokio::test]
async fn no_page_or_disk_answer_without_a_live_claim() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    let refused = |outbox: &Outbox| match outbox.reserve(&behind(), "wb/t1/a") {
        Reserve::Refused(why) => why,
        _ => panic!("wb/t1/a is refused"),
    };
    assert_eq!(outbox.gate_for("wb/t1/a"), None);
    assert_eq!(
        refused(&outbox),
        "this node's claim on the prefix of wb/t1/a ended as the write arrived; retry"
    );
    let claims = outbox.claims();
    claims.claim("wb/t1/", Asked::At(2), MINUTE).await.unwrap();
    let held = Gate::Held {
        prefix: "wb/t1/".to_owned(),
        generation: 2,
    };
    assert_eq!(outbox.gate_for("wb/t1/a"), Some(held));
    assert_eq!(outbox.gate_for("wb/t2/a"), None, "another claimable prefix");
    assert_eq!(
        outbox.gate_for("other/a"),
        Some(Gate::Free),
        "under no open prefix"
    );
    put(&outbox, "wb/t1/a").await;
    assert_eq!(outbox.unpassed_under("wb/t1/"), 1);
    boot.advance(Duration::from_millis(MINUTE));
    refused(&outbox);
    claims.claim("wb/t1/", Asked::At(2), MINUTE).await.unwrap();
    drop(slot(&outbox, "wb/t1/a"));
    outbox.release("wb/t1/", 2).unwrap();
    refused(&outbox);
    assert!(outbox.is_claimable("wb/t1/"));
    assert!(!outbox.is_claimable("wb/t1/a/"));
    assert!(!outbox.is_claimable("other/t1/"));
}

/// Asserts that a key under a prefix with claim segments that has none of its own (too few
/// segments) is never taken behind, whatever the node holds.
#[tokio::test]
async fn a_key_of_a_claimed_prefix_with_too_few_segments_goes_through() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    outbox
        .claims()
        .claim("wb/t1/", Asked::At(1), MINUTE)
        .await
        .unwrap();
    for key in ["wb/a", "wb/t1", "wb//a"] {
        assert_eq!(outbox.gate_for(key), None, "{key}");
    }
}

/// Asserts that a record whose trailer is written after the claim's deadline (its slot was taken
/// while the claim was live) ends void: it is not indexed, not served and not counted unpassed, so
/// no copier finds it, and its body, of its length and SHA-256, reads back from its lane to be
/// written through; a delete whose claim is released before its trailer does the same; and the
/// test-only `put` names a void record as an error.
#[tokio::test]
async fn a_trailer_after_the_deadline_is_void_and_written_through() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    outbox
        .claims()
        .claim("wb/t1/", Asked::At(1), MINUTE)
        .await
        .unwrap();
    let taken = slot(&outbox, "wb/t1/a");
    boot.advance(Duration::from_millis(MINUTE));
    let way = behind();
    let wrote = outbox.put_or_void(taken, &way, "wb/t1/a", false, None, body(b"bytes"));
    let Wrote::Void(void) = wrote.await.unwrap() else {
        panic!("the record is void");
    };
    assert_eq!(void.len(), 5);
    let sha256: [u8; 32] = <sha2::Sha256 as sha2::Digest>::digest(b"bytes").into();
    assert_eq!(void.sha256(), sha256);
    assert!(outbox.lookup("wb/t1/a").is_none());
    assert_eq!(outbox.unpassed(), 0);
    let read: Vec<Bytes> = void.body().try_collect().await.unwrap();
    assert_eq!(read.concat(), b"bytes");

    outbox
        .claims()
        .claim("wb/t1/", Asked::At(1), MINUTE)
        .await
        .unwrap();
    let taken = slot(&outbox, "wb/t1/b");
    outbox.release("wb/t1/", 1).unwrap();
    let wrote = outbox.delete_or_void(taken, &behind(), "wb/t1/b").await;
    assert!(matches!(wrote.unwrap(), Wrote::Void(_)));
    assert!(!outbox.has_record("wb/t1/b"));
    assert!(
        store
            .list("")
            .await
            .unwrap()
            .iter()
            .all(|o| !o.key.starts_with("wb/"))
    );
    let way = behind();
    let void = outbox.put(
        slot_after_claim(&outbox).await,
        &way,
        "wb/t1/c",
        false,
        None,
        body(b"c"),
    );
    assert_eq!(
        void.await.unwrap_err().to_string(),
        crate::Error::Other("the record ended void".to_owned()).to_string()
    );
}

/// A slot of `wb/t1/c` taken under a fresh claim, which is then released.
async fn slot_after_claim(outbox: &Outbox) -> Slot {
    let claims = outbox.claims();
    claims.claim("wb/t1/", Asked::At(1), MINUTE).await.unwrap();
    let taken = slot(outbox, "wb/t1/c");
    outbox.release("wb/t1/", 1).unwrap();
    taken
}

/// Asserts that a release answers the records of this node under the prefix that have not passed
/// (puts and deletes, none of another prefix), and that it is refused at another generation.
#[tokio::test]
async fn release_reports_the_unpassed_count() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    assert_eq!(outbox.release("wb/t1/", 1).unwrap(), 0, "no lanes yet");
    let claims = outbox.claims();
    claims.claim("wb/t1/", Asked::At(1), MINUTE).await.unwrap();
    claims.claim("wb/t2/", Asked::At(1), MINUTE).await.unwrap();
    put(&outbox, "wb/t1/a").await;
    put(&outbox, "wb/t1/a").await;
    put(&outbox, "wb/t2/a").await;
    let way = behind();
    let deleted = outbox.delete_or_void(slot(&outbox, "wb/t1/b"), &way, "wb/t1/b");
    assert!(matches!(deleted.await.unwrap(), Wrote::Behind(_)));
    let refused = outbox.release("wb/t1/", 2).unwrap_err();
    assert!(matches!(refused, ClaimError::NotHeld { .. }), "{refused:?}");
    assert_eq!(outbox.release("wb/t1/", 1).unwrap(), 3);
    assert_eq!(outbox.unpassed_under("wb/t2/"), 1);
    let metrics = outbox.metrics();
    assert_eq!(
        metrics.claims,
        [1, 0, 1],
        "held, lapsed, released with records"
    );
    boot.advance(Duration::from_millis(MINUTE));
    assert_eq!(outbox.metrics().claims, [0, 1, 1]);
}
