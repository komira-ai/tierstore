//! The fetch engine and the budget together, over a store that is one device (as a cache node's
//! S3 cold store is), whose parts first wait in the upstream for a place of its own pool and then
//! for their first byte, each on a gate the test opens; the clock moves only by hand.

use std::pin::pin;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::stream;
use tierstore_budget::{BudgetConfig, ClientBudget, Topology};
use tierstore_fetch::timer::ManualTimer;
use tierstore_fetch::{EngineConfig, EngineParts, FetchEngine};
use tierstore_fetch_api::budget::Budget;
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::engine::{Engine, PackSpec};
use tierstore_fetch_api::fake::{FakeObject, FakeUpstream, MemEntryStore};
use tierstore_fetch_api::ids::{
    ByteRange, CellRun, Class, ClientId, PackId, PackKey, PackRoot, Rank,
};
use tierstore_fetch_api::upstream::{
    DeviceRef, GetRequest, Located, Location, PartResponse, PartStream, Report, Sent, Source,
    SourceKind, Upstream, UpstreamError,
};
use tierstore_fetch_api::verify::{CellJob, Verdict, Verifier};
use tierstore_format::ids::{Generation, NodeId};
use tokio::sync::{Notify, Semaphore};

use super::MIB;

/// The one device of the store, as a cache node's S3 store is.
pub const STORE: DeviceRef = DeviceRef::Hot(NodeId(0));

/// The parts of a controller window (4.3: 16).
pub const WINDOW_PARTS: u32 = 16;

/// The time floor of a controller window (4.3: 2 s).
pub const WINDOW_MS: u64 = 2_000;

/// How long each part of the loaded windows is held: half the engine's pre-first-byte timeout
/// floor, so no part is taken for stalled however the time is counted, and fifty times the
/// budget's signal floor, so a device judged on it is above twice its baseline.
pub const HELD_MS: u64 = 1_000;

/// The topology of a cache node over an S3 store: one hot device of eight places.
pub fn store_topology() -> Topology {
    Topology {
        cold_drives: 0,
        hot_devices: 1,
        clients: 1,
        drive_streams: 1,
        hot_queue_depth: 8,
    }
}

/// How many parts have reached each gate of the upstream.
#[derive(Default)]
pub struct Reached {
    pub place: u32,
    pub answer: u32,
}

/// A store of one device whose parts first wait for a place of the upstream's own pool (marked
/// on their `Sent`: waiting, then out once a place is given) and then for their first byte, each
/// until the test adds a permit to that gate.
struct Pooled {
    fake: FakeUpstream,
    place: Arc<Semaphore>,
    answer: Arc<Semaphore>,
    reached: Arc<Mutex<Reached>>,
    changed: Arc<Notify>,
}

impl Pooled {
    fn reach(reached: &Mutex<Reached>, changed: &Notify, at: impl FnOnce(&mut Reached)) {
        at(&mut reached.lock().unwrap());
        changed.notify_waiters();
    }
}

#[async_trait::async_trait]
impl Upstream for Pooled {
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        self.fake.locate(key).await
    }

    async fn get(&self, req: GetRequest) -> Result<PartResponse, UpstreamError> {
        self.fake.get(req).await
    }

    async fn get_sent(&self, req: GetRequest, sent: &Sent) -> Result<PartResponse, UpstreamError> {
        sent.waiting();
        Self::reach(&self.reached, &self.changed, |r| r.place += 1);
        self.place.acquire().await.unwrap().forget();
        sent.now();
        let mut response = self.fake.get(req).await?;
        let (answer, reached, changed) = (
            self.answer.clone(),
            self.reached.clone(),
            self.changed.clone(),
        );
        // The first byte waits for the gate: a stream that yields nothing once the gate opens,
        // then the body.
        let first = stream::once(async move {
            Self::reach(&reached, &changed, |r| r.answer += 1);
            answer.acquire_owned().await.unwrap().forget();
        })
        .filter_map(|()| std::future::ready(None::<Result<Bytes, UpstreamError>>));
        let body = std::mem::replace(&mut response.body, stream::empty().boxed());
        response.body = first.chain(body).boxed();
        Ok(response)
    }

    async fn report(&self, key: &PackKey, source: &Source, range: ByteRange, report: Report) {
        self.fake.report(key, source, range, report).await;
    }
}

/// The bytes of a part's body (`bytes::Bytes`), named through the body's type, so this test
/// needs no dependency of its own for it.
type Bytes = <<PartStream as futures::Stream>::Item as OkOf>::Ok;

/// The success type of a `Result`.
trait OkOf {
    type Ok;
}

impl<T, E> OkOf for Result<T, E> {
    type Ok = T;
}

/// The objects have no cell digests, so nothing is verified.
struct Unverified;

#[async_trait::async_trait]
impl Verifier for Unverified {
    async fn verify(&self, job: CellJob) -> (Verdict, Bytes) {
        (Verdict::Match, job.bytes)
    }
}

/// The engine and the budget over [`Pooled`], on a manual clock.
pub struct EngineRig {
    pub clock: ManualClock,
    pub budget: ClientBudget,
    pub engine: FetchEngine,
    upstream: Arc<Pooled>,
    /// The parts sent so far.
    parts: u32,
}

impl EngineRig {
    pub fn new() -> Self {
        let clock = ManualClock::new();
        let timer = Arc::new(ManualTimer::new(clock.clone()));
        let config = BudgetConfig::new(store_topology());
        let budget = ClientBudget::new(config, timer.clone()).unwrap();
        let upstream = Arc::new(Pooled {
            fake: FakeUpstream::new(),
            place: Arc::new(Semaphore::new(0)),
            answer: Arc::new(Semaphore::new(0)),
            reached: Arc::default(),
            changed: Arc::default(),
        });
        let parts = EngineParts {
            store: Arc::new(MemEntryStore::new()),
            upstream: upstream.clone(),
            budget: Arc::new(budget.clone()) as Arc<dyn Budget>,
            verifier: Arc::new(Unverified),
            timer,
            cache_metrics: None,
        };
        let engine = FetchEngine::new(
            parts,
            EngineConfig::default(),
            &tokio::runtime::Handle::current(),
        );
        Self {
            clock,
            budget,
            engine,
            upstream,
            parts: 0,
        }
    }

    /// Waits until `f` holds of the parts that reached the upstream's gates.
    async fn until(&self, f: impl Fn(&Reached) -> bool) {
        loop {
            let mut changed = pin!(self.upstream.changed.notified());
            changed.as_mut().enable();
            if f(&self.upstream.reached.lock().unwrap()) {
                return;
            }
            changed.await;
        }
    }

    /// One part, the whole of a new one-cell object: held `local_ms` for a place of the
    /// upstream's pool before its request leaves, then `drive_ms` for its first byte. Returns once
    /// its cell is published, with nothing else in flight.
    pub async fn part(&mut self, local_ms: u64, drive_ms: u64) {
        self.parts += 1;
        let n = self.parts;
        let key = PackKey(format!("local-wait/{n}"));
        let generation = Generation([1; 16]);
        let location = Location {
            generation,
            size: Some(MIB),
            sources: vec![Source {
                device: STORE,
                kind: SourceKind::Hot {
                    file: "s3".to_owned(),
                    offset: 0,
                },
                extent: ByteRange {
                    offset: 0,
                    len: MIB,
                },
            }],
            conflicts: Vec::new(),
        };
        let object = FakeObject {
            generation,
            bytes: vec![u8::try_from(n % 251).unwrap(); MIB as usize].into(),
            location,
        };
        self.upstream.fake.insert(key.clone(), object);
        let spec = PackSpec {
            id: PackId {
                key,
                root: PackRoot::Etag(generation),
            },
            size: MIB,
            digests: None,
        };
        let cells = [CellRun { first: 0, count: 1 }];
        self.engine
            .ensure(&spec, &cells, Class::Prepare, ClientId(1), Rank(0));
        self.until(|r| r.place == n).await;
        self.clock.advance(local_ms);
        self.upstream.place.add_permits(1);
        self.until(|r| r.answer == n).await;
        self.clock.advance(drive_ms);
        self.upstream.answer.add_permits(1);
        self.engine
            .until(|s| s.cells_published == u64::from(n))
            .await;
    }

    /// One window of the device with every part answered at once: its first-byte baseline is
    /// the signal floor. The window's time floor passes between its last two parts, with nothing
    /// in flight.
    pub async fn quiet_window(&mut self) {
        for _ in 1..WINDOW_PARTS {
            self.part(0, 0).await;
        }
        self.clock.advance(WINDOW_MS);
        self.part(0, 0).await;
    }

    /// One window of the device with every part held `local_ms` before it leaves and `drive_ms`
    /// for its first byte (its 16 parts take at least 16 s, past the window's time floor and the
    /// cooldown of a decrease).
    pub async fn window(&mut self, local_ms: u64, drive_ms: u64) {
        for _ in 0..WINDOW_PARTS {
            self.part(local_ms, drive_ms).await;
        }
    }
}
