//! The marker's `put`, the write token of the object it names, through the store calls on
//! markers: every change of a marker carries it over unchanged (the bump of a put, the locks of a
//! delete, an eviction and a copy-back, their refresh, release and settle, the delete's `gone`,
//! the leader's reap), and only the copier's changes to `CLEARING` (`Clear`, `ClearOrphan`) drop
//! it. A marker is planted naming a put, and each move is taken by the actor that makes it.

use std::sync::Arc;

use crate::{
    Backend, MARKER_VERSION, MarkMove, MarkSeen, Marker, MarkerState, MarkerWhy, Markers,
    MarkersConfig, MemoryBackend, Mono, Outcome, RecordingSleeper, TestClock, decode_marker,
    encode_marker,
};

/// The token the planted markers name.
const PUT: &str = "00112233445566778899aabbccddeeff";

struct Rig {
    mono: Arc<Mono>,
    marks: Arc<MemoryBackend>,
}

impl Rig {
    fn new() -> Self {
        let marks = MemoryBackend::with_clock(Arc::new(TestClock::new()));
        Self {
            mono: Arc::new(Mono::new()),
            marks: Arc::new(marks),
        }
    }

    /// The actor `id` over the marks bucket.
    fn actor(&self, id: &str) -> Markers {
        let markers = Markers::with_boot(
            self.marks.clone(),
            id,
            MarkersConfig::default(),
            self.mono.clone(),
            Arc::new(RecordingSleeper::new()),
            id,
        );
        markers.expect("the default settings hold together")
    }

    /// Stores `marker` under its key, replacing what is there, and gives it as stored.
    async fn plant(&self, marker: &Marker) -> MarkSeen {
        self.marks.delete(&marker.key).await.ok();
        self.marks
            .put(&marker.key, encode_marker(marker))
            .await
            .unwrap();
        self.stored(&marker.key).await
    }

    /// The marker of `key` as stored.
    async fn stored(&self, key: &str) -> MarkSeen {
        let (body, tag) = self.marks.get_tagged(key, None).await.unwrap();
        let marker = decode_marker(&body).unwrap();
        MarkSeen { marker, tag }
    }
}

/// A marker of `k` in the state given, naming the put [`PUT`].
fn naming(st: MarkerState, gone: bool, why: Option<MarkerWhy>, owner: Option<&str>) -> Marker {
    Marker {
        v: MARKER_VERSION,
        key: "k".to_owned(),
        dirty: st != MarkerState::Want,
        st,
        gone,
        why,
        owner: owner.map(str::to_owned),
        nonce: "planted".to_owned(),
        put: Some(PUT.to_owned()),
        extra: serde_json::Map::new(),
    }
}

/// `actor` takes `mv` on `from`, which must be done; gives the marker as stored after it.
async fn take(rig: &Rig, actor: &Markers, from: &MarkSeen, mv: MarkMove) -> MarkSeen {
    let outcome = actor.advance(from, mv.clone()).await.unwrap();
    assert!(matches!(outcome, Outcome::Done(_)), "{mv:?}: {outcome:?}");
    rig.stored("k").await
}

/// Asserts that every change of a marker naming a put keeps the name, as stored: a put's bump of
/// a `DIRTY` and of a `WANT`; a delete's lock, its `gone`, its refresh and its release; an
/// eviction's lock and its settle to `CLEARING`; a copy-back's lock and its release; and the
/// leader's reap of a lock and of a state this release does not know.
/// Catches: a change that drops the name, after which the copier clears the marker while the
/// put it named is still in flight.
#[tokio::test]
async fn a_bump_lock_or_reap_keeps_the_put_the_marker_names() {
    let rig = Rig::new();
    let (put, deleter, leader) = (rig.actor("p2"), rig.actor("d1"), rig.actor("r1"));
    let lock =
        |why: MarkerWhy, owner: &str| naming(MarkerState::Lock, false, Some(why), Some(owner));
    let planted = [
        (
            naming(MarkerState::Dirty, false, None, None),
            &put,
            MarkMove::Bump,
        ),
        (
            naming(MarkerState::Want, false, None, None),
            &put,
            MarkMove::Bump,
        ),
        (
            naming(MarkerState::Dirty, true, None, None),
            &deleter,
            MarkMove::Lock(MarkerWhy::Delete),
        ),
        (lock(MarkerWhy::Delete, "d1"), &deleter, MarkMove::Gone),
        (lock(MarkerWhy::Delete, "d1"), &deleter, MarkMove::Refresh),
        (
            lock(MarkerWhy::Delete, "d1"),
            &deleter,
            MarkMove::Release { changed: false },
        ),
        (
            naming(MarkerState::Dirty, false, None, None),
            &leader,
            MarkMove::Lock(MarkerWhy::Evict),
        ),
        (lock(MarkerWhy::Evict, "r1"), &leader, MarkMove::Settle),
        (
            naming(MarkerState::Want, false, None, None),
            &leader,
            MarkMove::Lock(MarkerWhy::CopyBack),
        ),
        (
            lock(MarkerWhy::CopyBack, "r1"),
            &leader,
            MarkMove::Release { changed: true },
        ),
        (
            lock(MarkerWhy::Overwrite, "gone-proxy"),
            &leader,
            MarkMove::Reap,
        ),
        (
            naming(MarkerState::Other("LATER".to_owned()), false, None, None),
            &leader,
            MarkMove::Reap,
        ),
    ];
    for (marker, actor, mv) in planted {
        let from = rig.plant(&marker).await;
        let after = take(&rig, actor, &from, mv.clone()).await;
        assert_eq!(
            after.marker.put.as_deref(),
            Some(PUT),
            "{mv:?} from {:?}",
            marker.st
        );
        assert!(after.marker.extra.is_empty(), "{mv:?}");
    }
}

/// Asserts that the copier's changes to `CLEARING`, the clear after a copy and the clear of an
/// orphan, drop the name: the `CLEARING` marker names no put.
#[tokio::test]
async fn the_copiers_clear_drops_the_put_the_marker_names() {
    let rig = Rig::new();
    let leader = rig.actor("r1");
    for mv in [MarkMove::Clear, MarkMove::ClearOrphan] {
        let from = rig
            .plant(&naming(MarkerState::Dirty, false, None, None))
            .await;
        let after = take(&rig, &leader, &from, mv.clone()).await;
        assert_eq!(after.marker.st, MarkerState::Clearing, "{mv:?}");
        assert_eq!(after.marker.put, None, "{mv:?}");
    }
}
