//! The rig of the large-object tests: a cache (`super::super::testing::Rig`) with a real
//! [`FetchEngine`] attached, over the in-memory entry store and the fake upstream of
//! `tierstore-fetch-api`, on an injected clock that no test moves. The fake upstream holds every
//! object, with a location that names its generation and a hot copy. Its `get` answers `412` to
//! an `If-Match` other than the object's generation.
//!
//! The rig has two upstreams, as the cache has two clients of one store: the engine's (that fake,
//! which `LOCATE` and the engine's parts read) and the cache's own (the memory upstream of
//! `Rig`, which the read's GET reads). In production both are the same S3 bucket, so
//! [`LargeRig::stored`] and [`LargeRig::insert`] put an object in both.

use std::num::NonZeroUsize;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::StreamExt as _;
use tierstore_entry::inproc::InProcStore;
use tierstore_fetch::timer::ManualTimer;
use tierstore_fetch::{EngineConfig, EngineParts, FetchEngine};
use tierstore_fetch_api::budget::{Budget, Charge, Observation, Permit};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::EntryStore;
use tierstore_fetch_api::fake::MemEntryStore;
use tierstore_fetch_api::fake::{FakeObject, FakeUpstream};
use tierstore_fetch_api::ids::{ByteRange as PackRange, HolderId, PackId, PackKey, PackRoot};
use tierstore_fetch_api::upstream::{
    DeviceRef, GetRequest, Located, Location, PartResponse, Report, Source, SourceKind, Upstream,
    UpstreamError,
};
use tierstore_format::ids::{Generation, NodeId};
use tierstore_hashpool::HashPool;
use tierstore_journal::BootId;
use tokio::sync::{Notify, Semaphore};

use super::super::CacheConfig;
use super::super::testing::Rig;
use super::{LargeObjects, LargeParts};
use crate::server::cache_cli_tests::QUICK;
use crate::server::config::settings_from_text;
use crate::server::config_cache::CacheSettings;
use crate::server::testing::{BUCKET, KEY_ID, SECRET};
use crate::{Backend, Error, Meta, Span, Window};

/// One cell: 1 MiB.
pub(in crate::server) const MIB: u64 = 1 << 20;

/// The `whole_fill_limit` of the rig's cache: an object of more than one cell is large.
pub(in crate::server::local_cache) const LIMIT: u64 = MIB;

/// The buffers of the pool the front's reads of present cells take, in the rigs.
pub(in crate::server) const READ_BUFFERS: usize = 4;

/// The holder of the front's reads.
pub(in crate::server::local_cache) const HOLDER: HolderId = HolderId(7);

/// A budget that grants every part at once, with the parts of 32 MiB of 4.4.
pub(in crate::server::local_cache) struct Unlimited;

#[async_trait::async_trait]
impl Budget for Unlimited {
    async fn acquire(&self, _charge: Charge) -> Permit {
        Permit::new(|| {})
    }

    fn observe(&self, _observation: Observation) {}

    fn part_size(&self, _pack_size: u64) -> u64 {
        32 * MIB
    }
}

/// The fake upstream, with scripted `LOCATE` answers and an optional gate that holds `LOCATE`s
/// until the test lets them go.
pub(in crate::server::local_cache) struct Gated {
    /// The fake that answers.
    pub fake: FakeUpstream,
    /// Woken at each `LOCATE` that reaches the upstream.
    arrived: Notify,
    /// `LOCATE` answers to give before the fake's own, in order.
    locates: Mutex<Vec<Result<Located, UpstreamError>>>,
    /// When set, every `LOCATE` waits for a permit of it before it is answered.
    locate_gate: Mutex<Option<Arc<Semaphore>>>,
    /// The `LOCATE`s that have reached the upstream (answered or waiting).
    locating: AtomicUsize,
}

impl Gated {
    fn new() -> Self {
        Self {
            fake: FakeUpstream::new(),
            arrived: Notify::new(),
            locates: Mutex::new(Vec::new()),
            locate_gate: Mutex::new(None),
            locating: AtomicUsize::new(0),
        }
    }

    /// Holds every `LOCATE` from now until a permit of the semaphore returned is added for it.
    pub(in crate::server::local_cache) fn hold_locates(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *self.locate_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    /// Waits until `n` `LOCATE`s have reached the upstream (answered or held).
    pub(in crate::server::local_cache) async fn located(&self, n: usize) {
        loop {
            let arrived = self.arrived.notified();
            if self.locating.load(Ordering::SeqCst) >= n {
                return;
            }
            arrived.await;
        }
    }

    /// The next `LOCATE` (of any key) answers `answer`.
    pub(in crate::server::local_cache) fn script_locate(
        &self,
        answer: Result<Located, UpstreamError>,
    ) {
        self.locates.lock().unwrap().push(answer);
    }
}

#[async_trait::async_trait]
impl Upstream for Gated {
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        let gate = self.locate_gate.lock().unwrap().clone();
        self.locating.fetch_add(1, Ordering::SeqCst);
        self.arrived.notify_waiters();
        if let Some(gate) = gate {
            gate.acquire().await.unwrap().forget();
        }
        let scripted = {
            let mut locates = self.locates.lock().unwrap();
            (!locates.is_empty()).then(|| locates.remove(0))
        };
        match scripted {
            Some(answer) => {
                // Recorded by the fake as every `LOCATE` is.
                let _ = self.fake.locate(key).await;
                answer
            }
            None => self.fake.locate(key).await,
        }
    }

    async fn get(&self, req: GetRequest) -> Result<PartResponse, UpstreamError> {
        self.fake.get(req).await
    }

    async fn report(&self, key: &PackKey, source: &Source, range: PackRange, report: Report) {
        self.fake.report(key, source, range, report).await;
    }
}

/// The cache of a [`LargeRig`] named `name`, its path of large objects attached (the cache holds
/// it), for a test outside the cache that looks at what such a cache shows.
pub(in crate::server) fn cache_with_large(name: &str) -> Rig {
    LargeRig::new(name).rig
}

/// A cache with the large-object path attached.
pub(in crate::server::local_cache) struct LargeRig {
    /// The cache, its memory upstream (for the small objects of `obj/`) and its clock.
    pub rig: Rig,
    /// The engine's upstream.
    pub upstream: Arc<Gated>,
    /// The engine's entry store.
    pub store: Arc<MemEntryStore>,
    /// The engine.
    pub engine: Arc<FetchEngine>,
    /// The path, attached to the cache.
    pub large: Arc<LargeObjects>,
}

impl LargeRig {
    /// A rig named `name`, whose cache's `whole_fill_limit` is [`LIMIT`].
    pub(in crate::server::local_cache) fn new(name: &str) -> Self {
        Self::with(name, usize::MAX, EngineConfig::default())
    }

    /// The same, with a book of at most `limit` objects and the engine's settings `config`.
    pub(in crate::server::local_cache) fn with(
        name: &str,
        limit: usize,
        config: EngineConfig,
    ) -> Self {
        Self::build(name, limit, config, |_| {}, |store| store)
    }

    /// The general rig: the cache's settings changed by `change` after the limit is set to
    /// [`LIMIT`], and the entry store the front reads from made by `front` out of the engine's
    /// (the engine always fills the in-memory store; `front` may wrap it).
    pub(in crate::server::local_cache) fn build(
        name: &str,
        limit: usize,
        config: EngineConfig,
        change: impl FnOnce(&mut CacheConfig),
        front: impl FnOnce(Arc<dyn EntryStore>) -> Arc<dyn EntryStore>,
    ) -> Self {
        let rig = Rig::with(name, |cache| {
            cache.whole_limit = LIMIT;
            change(cache);
        });
        let upstream = Arc::new(Gated::new());
        let store = Arc::new(MemEntryStore::new());
        let engine_store: Arc<dyn EntryStore> = store.clone();
        Self::assemble(rig, (upstream, engine_store, store), (limit, config), front)
    }

    /// A rig whose engine fills, and whose front reads, the store of the cache directory `dir`
    /// on disk (`tierstore-entry`'s in-process store, the one of production). The in-memory store
    /// of [`Self::store`] is there but unused.
    pub(in crate::server::local_cache) fn on_disk(name: &str, dir: &Path) -> Self {
        let rig = Rig::with(name, |cache| cache.whole_limit = LIMIT);
        let disk = InProcStore::new(dir, Some(BootId([7; 16]))).unwrap();
        let upstream = Arc::new(Gated::new());
        let store = Arc::new(MemEntryStore::new());
        let engine_store: Arc<dyn EntryStore> = Arc::new(disk);
        let settings = (usize::MAX, EngineConfig::default());
        Self::assemble(rig, (upstream, engine_store, store), settings, |store| {
            store
        })
    }

    /// The engine over `engine_store` and the path attached to the cache of `rig`; `mem` is
    /// [`Self::store`].
    fn assemble(
        rig: Rig,
        (upstream, engine_store, mem): (Arc<Gated>, Arc<dyn EntryStore>, Arc<MemEntryStore>),
        (limit, config): (usize, EngineConfig),
        front: impl FnOnce(Arc<dyn EntryStore>) -> Arc<dyn EntryStore>,
    ) -> Self {
        let (engine, large) = attached(
            &rig,
            (upstream.clone(), engine_store),
            (limit, config, READ_BUFFERS),
            front,
        );
        Self {
            rig,
            upstream,
            store: mem,
            engine,
            large,
        }
    }

    /// Puts a stored object: its location names `generation` and a hot copy.
    pub(in crate::server::local_cache) fn stored(
        &self,
        key: &str,
        bytes: &Bytes,
        generation: Generation,
    ) {
        let size = bytes.len() as u64;
        let location = Location {
            generation,
            size: Some(size),
            sources: vec![hot(size)],
            conflicts: Vec::new(),
        };
        self.insert(key, bytes, generation, location);
    }

    /// Puts `key` in the fake upstream with `location`, and its bytes in the cache's own upstream
    /// (replacing what that holds of the key), as the one store of production holds both.
    pub(in crate::server::local_cache) fn insert(
        &self,
        key: &str,
        bytes: &Bytes,
        generation: Generation,
        location: Location,
    ) {
        let object = FakeObject {
            generation,
            bytes: bytes.clone(),
            location,
        };
        self.upstream.fake.insert(PackKey(key.to_owned()), object);
        self.keep_cold(key, bytes);
    }

    /// Puts `bytes` as `key` in the cache's own upstream, under whatever it held of the key. Not
    /// counted as a call of that upstream (the memory store is written, not the cache's client).
    fn keep_cold(&self, key: &str, bytes: &Bytes) {
        let memory = &self.rig.tamper.memory;
        futures::executor::block_on(async {
            // A key it does not hold is no error here.
            let _ = memory.delete(key).await;
            memory
                .put(key, bytes.clone())
                .await
                .expect("a put in the cache's own upstream");
        });
    }

    /// The GETs the upstream answered or holds, in order.
    pub(in crate::server::local_cache) fn gets(&self) -> Vec<GetRequest> {
        self.upstream.fake.gets()
    }

    /// The `LOCATE`s asked, in order.
    pub(in crate::server::local_cache) fn locates(&self) -> usize {
        self.upstream.fake.locates().len()
    }

    /// Opens a read through the S3 front's path ([`Backend::open_read`]).
    pub(in crate::server::local_cache) async fn open(
        &self,
        key: &str,
        span: Option<Span>,
    ) -> Result<crate::Opened, Error> {
        self.rig.cache.open_read(key, span).await
    }

    /// Reads `span` of `key` through the S3 front's path: what it says of the object, the window
    /// and every byte, or the error of the call or of the body.
    pub(in crate::server::local_cache) async fn read(
        &self,
        key: &str,
        span: Option<Span>,
    ) -> Result<(Meta, Window, Vec<u8>), Error> {
        let opened = self.open(key, span).await?;
        let (meta, window) = (opened.meta, opened.window);
        let bytes = collect(opened.body).await?;
        Ok((meta, window, bytes))
    }

    /// The entry of `key` at `generation`, if the engine opened one.
    pub(in crate::server::local_cache) fn entry(
        &self,
        key: &str,
        generation: Generation,
    ) -> Option<Arc<tierstore_fetch_api::fake::MemEntry>> {
        self.store.mem_entry(&pack_id(key, generation))
    }
}

/// Every byte of `body`, or its first error.
pub(in crate::server::local_cache) async fn collect(
    mut body: crate::ReadBody,
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    while let Some(piece) = body.next().await {
        bytes.extend_from_slice(&piece?);
    }
    Ok(bytes)
}

/// The pack of an S3-front object.
pub(in crate::server::local_cache) fn pack_id(key: &str, generation: Generation) -> PackId {
    PackId {
        key: PackKey(key.to_owned()),
        root: PackRoot::Etag(generation),
    }
}

/// `len` bytes that differ from cell to cell and with `seed`.
pub(in crate::server) fn object(len: u64, seed: u8) -> Bytes {
    (0..len)
        .map(|i| (i % 251) as u8 ^ ((i >> 20) as u8).wrapping_mul(17) ^ seed)
        .collect::<Vec<u8>>()
        .into()
}

/// A generation made of one byte.
pub(in crate::server::local_cache) fn generation(b: u8) -> Generation {
    Generation([b; 16])
}

/// A hot copy of the whole of an object of `len` bytes.
pub(in crate::server::local_cache) fn hot(len: u64) -> Source {
    Source {
        device: DeviceRef::Hot(NodeId(1)),
        kind: SourceKind::Hot {
            file: "seg-1".to_owned(),
            offset: 0,
        },
        extent: PackRange { offset: 0, len },
    }
}

/// The span `first..=last`.
pub(in crate::server::local_cache) fn span(first: u64, last: u64) -> Option<Span> {
    Some(Span::From {
        first,
        last: Some(last),
    })
}

/// The text of a cache node's file over an S3 cold store at `endpoint` (bucket `tier-cold`), its
/// cache in `dir/cache` with a `whole_fill_limit` of one cell, keeping `cas/`, its front signed
/// with the key of `server::testing`, and `cache` as the body of its `[cache]` table (no table
/// if it is empty). The key files it names are written under `dir`, mode 0600.
pub(in crate::server) fn cache_node_file(dir: &Path, endpoint: &str, cache: &str) -> String {
    let key = dir.join("access.key");
    let credentials = dir.join("cold.credentials");
    for (path, text) in [
        (&key, format!("{KEY_ID}\n{SECRET}\n")),
        (&credentials, "fake-key\nfake-secret\n".to_owned()),
    ] {
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let table = if cache.is_empty() {
        String::new()
    } else {
        format!("[cache]\n{cache}\n")
    };
    format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "c1"
bucket          = "{BUCKET}"
access_key_file = "{key}"

[local_cache]
path             = "{cache_dir}"
budget           = "64MiB"
whole_fill_limit = "1MiB"

[cold_store]
kind             = "s3"
bucket           = "tier-cold"
endpoint         = "{endpoint}"
credentials_file = "{credentials}"

{table}
[[policy]]
prefix = "cas/"
cache  = true
"#,
        key = key.display(),
        cache_dir = dir.join("cache").display(),
        credentials = credentials.display(),
    )
}

/// The settings of the cache node's file `text`.
pub(in crate::server) fn cache_settings(text: &str) -> CacheSettings {
    settings_from_text(text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap()
}

/// The engine over `engine_store` and the path of large objects over it, its book of at most
/// `limit` objects, the engine's settings `config` and a pool of `buffers` read buffers, attached
/// to the cache of `rig`.
fn attached(
    rig: &Rig,
    (upstream, engine_store): (Arc<Gated>, Arc<dyn EntryStore>),
    (limit, config, buffers): (usize, EngineConfig, usize),
    front: impl FnOnce(Arc<dyn EntryStore>) -> Arc<dyn EntryStore>,
) -> (Arc<FetchEngine>, Arc<LargeObjects>) {
    let clock = ManualClock::new();
    let parts = EngineParts {
        store: engine_store.clone(),
        upstream: upstream.clone(),
        budget: Arc::new(Unlimited),
        // An object of the S3 front has no cell digests: the engine never asks the pool.
        verifier: Arc::new(HashPool::start(NonZeroUsize::MIN, Arc::new(clock.clone())).unwrap()),
        // No test moves the engine's clock: no timer of the engine fires.
        timer: Arc::new(ManualTimer::new(clock)),
        cache_metrics: None,
    };
    let engine = Arc::new(FetchEngine::new(
        parts,
        config,
        &tokio::runtime::Handle::current(),
    ));
    let large = LargeObjects::with_limit(
        LargeParts {
            engine: engine.clone(),
            upstream,
            store: front(engine_store),
            holder: HOLDER,
        },
        limit,
    );
    let large = Arc::new(large.with_read_buffers(buffers));
    assert!(rig.cache.route_large(large.clone()));
    (engine, large)
}

/// The path of large objects attached to the cache of another rig (the provider's bench): its
/// engine over the in-memory entry store and a fake upstream of its own, as [`LargeRig`]'s, with a
/// pool of read buffers of the test's size. The cache's own upstream already holds the objects
/// (the rig put them there); [`Attached::stored`] gives the engine's the same.
pub(in crate::server) struct Attached {
    upstream: Arc<Gated>,
    large: Arc<LargeObjects>,
}

impl Attached {
    /// The path attached to the cache of `rig`, its reads of present cells taking their buffers
    /// from a pool of `buffers`.
    pub(in crate::server) fn to(rig: &Rig, buffers: usize) -> Self {
        let upstream = Arc::new(Gated::new());
        let store: Arc<dyn EntryStore> = Arc::new(MemEntryStore::new());
        let settings = (usize::MAX, EngineConfig::default(), buffers);
        let (_, large) = attached(rig, (upstream.clone(), store), settings, |store| store);
        Self { upstream, large }
    }

    /// Puts `bytes` as `key` in the engine's upstream, its location of one generation and a hot
    /// copy: `LOCATE` routes a read of it to the engine.
    pub(in crate::server) fn stored(&self, key: &str, bytes: &Bytes) {
        let generation = generation(1);
        let size = bytes.len() as u64;
        let object = FakeObject {
            generation,
            bytes: bytes.clone(),
            location: Location {
                generation,
                size: Some(size),
                sources: vec![hot(size)],
                conflicts: Vec::new(),
            },
        };
        self.upstream.fake.insert(PackKey(key.to_owned()), object);
    }

    /// The keys the `LOCATE`s asked, in order.
    pub(in crate::server) fn located(&self) -> Vec<String> {
        let locates = self.upstream.fake.locates();
        locates.into_iter().map(|key| key.0).collect()
    }

    /// The read buffers the reads of present cells hold now.
    pub(in crate::server) fn buffers_in_use(&self) -> usize {
        self.large.buffers.in_use()
    }

    /// The reads that found no read buffer free and waited for theirs.
    pub(in crate::server) fn buffer_waits(&self) -> u64 {
        self.large.buffers.waits()
    }
}
