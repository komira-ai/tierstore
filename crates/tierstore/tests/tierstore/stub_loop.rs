//! The life of a key over a marks proxy and its leader, with every tier in memory
//! (`docs/design/hot-tier-at-store-speed.md`, section 5): a key is put through the proxy, the
//! leader copies it to the cold tier and evicts its hot object, which leaves a zero-byte stub, and
//! the proxy's requests then meet the stub: a create-only put is refused by the hot store alone, a
//! read goes to the cold tier, a plain put replaces the stub, and a delete removes it.
//!
//! The leader is the public one: an [`EntryReconciler`] given the marks bucket copies, and a
//! [`MarkEvictor`] evicts the keys it is given. Time is the monotonic clock of the test, which no
//! step reads against a wait, so nothing here sleeps.

use std::sync::Arc;
use std::time::Duration;

use tierstore::{
    Backend, ByteRange, CopyRecords, EntryReconciler, EntryReconcilerConfig, Error, EvictConfig,
    FaultyBackend, LeaderLease, MarkEvictor, MarkerState, Markers, MarkersConfig, MemoryBackend,
    Mono, Proxy, ProxyConfig, PutClaim, ReconcilerConfig, RecordingSleeper, TestClock,
    decode_marker,
};

use crate::support::{FORMAT, body, chunks, open_live};

/// The format object: writes are made on markers, which the marks bucket `hot-marks` holds.
const ACTIVE_MARKS: &str = r#"{"epoch":3,"marks_bucket":"hot-marks","phase":"active-marks"}"#;

/// The marks bucket's name in the format object and in the leader.
const BUCKET: &str = "hot-marks";

/// The bytes of the key the tests evict.
const TEN: &str = "0123456789";

/// The three tiers in memory, each behind a fault injector that logs its requests, the proxy over
/// them, and the monotonic clock of the leader.
struct World {
    clock: Arc<TestClock>,
    mono: Arc<Mono>,
    hot_mem: Arc<MemoryBackend>,
    marks_mem: Arc<MemoryBackend>,
    cold_mem: Arc<MemoryBackend>,
    hot: Arc<FaultyBackend>,
    marks: Arc<FaultyBackend>,
    cold: Arc<FaultyBackend>,
    proxy: Proxy,
}

impl World {
    /// The tiers and a live proxy over them, whose format says `active-marks`.
    async fn new() -> Self {
        let clock = Arc::new(TestClock::new());
        let tier = || Arc::new(MemoryBackend::with_clock(clock.clone()));
        let (hot_mem, marks_mem, cold_mem) = (tier(), tier(), tier());
        hot_mem.put(FORMAT, body(ACTIVE_MARKS)).await.unwrap();
        let hot = Arc::new(FaultyBackend::new(hot_mem.clone()));
        let marks = Arc::new(FaultyBackend::new(marks_mem.clone()));
        let cold = Arc::new(FaultyBackend::new(cold_mem.clone()));
        let mut config = ProxyConfig::new("p1", 1 << 20, clock.clone());
        config.marks = Some(marks.clone());
        config.marks_name = Some(BUCKET.to_owned());
        let proxy = open_live(hot.clone(), cold.clone(), config).await.unwrap();
        Self {
            clock,
            mono: Arc::new(Mono::new()),
            hot_mem,
            marks_mem,
            cold_mem,
            hot,
            marks,
            cold,
            proxy,
        }
    }

    /// One step of the leader `r1`, which copies every `DIRTY` marker's key to the cold tier and
    /// clears the marker, and then gives its lease up.
    async fn copy(&self) {
        let mut base = ReconcilerConfig::new("r1", 1 << 20, self.clock.clone());
        base.mono = self.mono.clone();
        base.sleeper = Arc::new(RecordingSleeper::new());
        let mut config = EntryReconcilerConfig::new(base);
        config.waiter = Arc::new(RecordingSleeper::new());
        let reconciler = EntryReconciler::new(self.hot.clone(), self.cold.clone(), config);
        let mut leader = reconciler.with_marks(self.marks.clone(), BUCKET).unwrap();
        let done = leader.step().await;
        assert!(done.active && done.held, "{done:?}");
        assert!(done.failed.is_empty(), "{:?}", done.failed);
        leader.stop().await;
    }

    /// The leader `r2` evicts `keys` from the hot tier, with no minimum age for the cold copy.
    async fn evict(&self, keys: &[&str]) {
        let mut base = ReconcilerConfig::new("r2", 1 << 20, self.clock.clone());
        base.mono = self.mono.clone();
        base.lease_ttl = Duration::from_secs(3600);
        let lease = LeaderLease::new(self.hot.clone(), &base);
        assert!(lease.take().await);
        let markers = Markers::new(
            self.marks.clone(),
            "r2",
            MarkersConfig::default(),
            self.mono.clone(),
            Arc::new(RecordingSleeper::new()),
        )
        .unwrap();
        let config = EvictConfig {
            evict_min_age: Duration::ZERO,
            ..EvictConfig::default()
        };
        let evictor = MarkEvictor::new(
            self.hot.clone(),
            self.cold.clone(),
            markers,
            BUCKET,
            lease,
            Arc::new(CopyRecords::default()),
            self.mono.clone(),
            config,
        );
        let names = keys.iter().map(|key| (*key).to_owned()).collect();
        let report = evictor.evict_pass(names, 1).await;
        assert!(report.active, "{report:?}");
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(report.evicted, keys.len(), "{report:?}");
    }

    /// The keys `keys` put through the proxy with the bytes [`TEN`], copied to the cold tier and
    /// evicted from the hot tier.
    async fn evicted(keys: &[&str]) -> Self {
        let world = Self::new().await;
        for key in keys {
            world.proxy.put(key, body(TEN)).await.unwrap();
        }
        world.copy().await;
        for key in keys {
            assert_eq!(world.cold_mem.get(key, None).await.unwrap(), body(TEN));
        }
        world.evict(keys).await;
        for key in keys {
            assert!(world.holds_stub(key).await, "{key}");
        }
        world
    }

    /// Whether the hot tier holds a zero-byte stub at `key`.
    async fn holds_stub(&self, key: &str) -> bool {
        let meta = self.hot_mem.head(key).await.unwrap();
        meta.size == 0 && meta.stub.is_some()
    }

    /// The marker of `key` as the marks bucket holds it: its state and whether it says `gone`.
    async fn marker(&self, key: &str) -> Option<(MarkerState, bool)> {
        let body = self.marks_mem.get(key, None).await.ok()?;
        let marker = decode_marker(&body).unwrap();
        Some((marker.st, marker.gone))
    }
}

/// Asserts that a key put, copied and evicted is left in the hot tier as a stub of no bytes while
/// the cold tier holds its bytes and no marker stands for it.
#[tokio::test(start_paused = true)]
async fn an_evicted_key_leaves_a_zero_byte_stub_in_the_hot_tier() {
    let world = World::evicted(&["k"]).await;
    let meta = world.hot_mem.head("k").await.unwrap();
    assert_eq!(meta.size, 0);
    assert!(meta.stub.is_some());
    assert_eq!(world.cold_mem.get("k", None).await.unwrap(), body(TEN));
    assert_eq!(world.marker("k").await, None);
}

/// Asserts that a create-only put of an evicted key, held or streamed, is refused as
/// `AlreadyExists` (412 at the front) with no request to the cold tier: the hot store's refusal of
/// the stub answers. The stub and the cold object stay as they were.
/// Catches: a create-only put that asks the cold tier, and an eviction that leaves no stub, which
/// would let the put make a key that exists.
#[tokio::test(start_paused = true)]
async fn a_create_only_put_of_an_evicted_key_is_412_and_asks_the_cold_tier_nothing() {
    let world = World::evicted(&["k"]).await;
    let asked = world.cold.call_log().len();

    let held = world.proxy.put("k", body("new")).await;
    assert_eq!(held, Err(Error::AlreadyExists("k".to_owned())));
    let streamed = world.proxy.put_stream("k", Some(3), chunks(&["new"])).await;
    assert_eq!(streamed, Err(Error::AlreadyExists("k".to_owned())));

    assert_eq!(world.cold.call_log().len(), asked);
    assert!(world.holds_stub("k").await);
    assert_eq!(world.cold_mem.get("k", None).await.unwrap(), body(TEN));
}

/// Asserts that a ranged read and a whole read of an evicted key give the bytes of the cold object
/// while the hot tier keeps its stub: the stub is a miss, not an empty object and not a range past
/// its end.
/// Catches: a stub served as the object.
#[tokio::test(start_paused = true)]
async fn a_get_and_a_ranged_get_of_an_evicted_key_read_the_cold_tier() {
    let world = World::evicted(&["k"]).await;

    let ranged = world.proxy.get("k", Some(ByteRange::new(2, 3))).await;
    assert_eq!(ranged.unwrap(), body("234"));
    assert!(world.holds_stub("k").await);

    let whole = world.proxy.get("k", None).await;
    assert_eq!(whole.unwrap(), body(TEN));
    assert!(world.holds_stub("k").await);
}

/// Asserts that a plain put of an evicted key replaces the stub: it is accepted, the hot tier then
/// holds the new bytes and no stub, its marker says `DIRTY` and not `gone`, and a read through the
/// proxy gives the new bytes.
#[tokio::test(start_paused = true)]
async fn a_plain_put_over_the_stub_of_an_evicted_key_lands_and_reads_back() {
    let world = World::evicted(&["k"]).await;
    let claim = PutClaim::default();

    let put = world
        .proxy
        .put_stream_replacing("k", Some(3), chunks(&["new"]), &claim)
        .await;
    assert!(put.is_ok(), "{put:?}");

    let meta = world.hot_mem.head("k").await.unwrap();
    assert_eq!((meta.size, meta.stub), (3, None));
    assert_eq!(world.hot_mem.get("k", None).await.unwrap(), body("new"));
    assert_eq!(world.marker("k").await, Some((MarkerState::Dirty, false)));
    assert_eq!(world.proxy.get("k", None).await.unwrap(), body("new"));
}

/// Asserts that a client's delete of an evicted key removes its stub (a hot HEAD is then
/// `NotFound`) and leaves the marker saying `gone`, and that a create-only put of the key then
/// succeeds and reads back, while another evicted key is untouched.
/// Catches: a delete that leaves the stub, which a later create-only put would take for a key that
/// exists.
#[tokio::test(start_paused = true)]
async fn a_client_delete_of_an_evicted_key_removes_the_stub_and_a_create_only_put_then_succeeds() {
    let world = World::evicted(&["d", "other"]).await;

    world.proxy.delete("d").await.unwrap();
    let head = world.hot_mem.head("d").await;
    assert_eq!(head, Err(Error::NotFound("d".to_owned())));
    assert_eq!(world.marker("d").await, Some((MarkerState::Dirty, true)));
    assert!(world.holds_stub("other").await);

    world.proxy.put("d", body("again")).await.unwrap();
    assert_eq!(world.hot_mem.get("d", None).await.unwrap(), body("again"));
    assert_eq!(world.proxy.get("d", None).await.unwrap(), body("again"));
    assert!(world.holds_stub("other").await);
}
