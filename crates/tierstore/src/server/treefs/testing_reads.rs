//! The read path of the core's rig (`testing.rs`, [`Rig::reading`](super::testing::Rig)): the
//! read path of `[cache]` (`local_cache::large::stack`) started over the rig's own upstream, as
//! the engine reads a cold store, and its trees attached to the rig's cache, so a tree of folder
//! records mounted lazily (`core/lazy.rs`) reads its records and files through it.
//!
//! [`ReadUpstream`] answers the engine's `locate` and `get` from the objects the rig's
//! [`Upstream`] holds, as an S3 cold store does: an object's generation is the entity tag of its
//! bytes, and a part of another generation is refused (`412`). It keeps what it was asked of the
//! records and the files' objects in the words of the rig: `record <digest>` for each record read
//! or found absent ([`Upstream::records`]), and `get <key> <offset> <len>` for each part of a
//! file's object ([`Upstream::gets`]).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt as _, stream};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::ids::{ByteRange, PackKey};
use tierstore_fetch_api::upstream::{
    DriveSignals, GetRequest, Located, Location, PartResponse, Report, Source, Upstream as Engine,
    UpstreamError,
};
use tierstore_journal::BootId;

use super::testing_upstream::Upstream;
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::large::stack::{self, Stack, StackParts};
use crate::server::local_cache::large::upstream::{STORE, generation_of, whole};
use crate::server::local_cache::testing::FakeDisk;

/// The boot every read path of the rigs runs in.
const BOOT: BootId = BootId([7; 16]);

/// The rig's upstream as the engine reads a cold store (see the module).
pub(in crate::server) struct ReadUpstream(pub Arc<Upstream>);

/// The digest a key of a record names, if it is one: `trees/<digest>`.
fn record_of(key: &str) -> Option<&str> {
    key.strip_prefix("trees/")
}

#[async_trait]
impl Engine for ReadUpstream {
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        // A key a test made fail answers 503, as an S3 store that is not answering does.
        if self.0.unavailable(&key.0) {
            return Err(UpstreamError::Unavailable {
                key: key.clone(),
                device: STORE,
                retry_after_ms: 0,
                signals: DriveSignals::default(),
            });
        }
        if record_of(&key.0).is_some() {
            // A test may hold the asks of records in flight (`Upstream::gate_records`).
            self.0.ask_record();
        }
        let Some((bytes, tag)) = self.0.object(&key.0).await else {
            if let Some(digest) = record_of(&key.0) {
                self.0.asked_record(digest);
            }
            return Ok(Located::DefinitiveMiss);
        };
        let size = bytes.len() as u64;
        Ok(Located::Found(Location {
            generation: generation_of(&tag),
            size: Some(size),
            sources: vec![whole(size)],
            conflicts: Vec::new(),
        }))
    }

    async fn get(&self, req: GetRequest) -> Result<PartResponse, UpstreamError> {
        let Some((bytes, tag)) = self.0.object(&req.key.0).await else {
            return Err(UpstreamError::NotFound {
                key: req.key.clone(),
                device: req.source.device,
            });
        };
        let generation = generation_of(&tag);
        if generation != req.generation {
            return Err(UpstreamError::PreconditionFailed {
                key: req.key.clone(),
                device: req.source.device,
                actual: Some(generation),
            });
        }
        match record_of(&req.key.0) {
            Some(digest) => self.0.asked_record(digest),
            None => self.0.got(&req.key.0, req.range),
        }
        let ByteRange { offset, len } = req.range;
        let start = usize::try_from(offset).unwrap().min(bytes.len());
        let end = usize::try_from(offset + len).unwrap().min(bytes.len());
        let part: Bytes = bytes.slice(start..end);
        Ok(PartResponse {
            generation,
            signals: DriveSignals::default(),
            body: stream::iter([Ok(part)]).boxed(),
        })
    }

    async fn report(&self, _: &PackKey, _: &Source, _: ByteRange, _: Report) {}
}

/// The read path of a rig, its `packs-v2/` in `root`, over `upstream`, started on the runtime of
/// `handle` and attached to `cache` as the trees it serves.
pub(in crate::server) fn read_path(
    cache: &LocalCache,
    upstream: &Arc<Upstream>,
    root: &Path,
    handle: &tokio::runtime::Handle,
) -> Stack {
    let _entered = handle.enter();
    let disk = Arc::new(FakeDisk::new());
    disk.set_space(1 << 40, 1 << 39);
    let parts = StackParts {
        root: root.to_owned(),
        budget: 1 << 30,
        beside: None,
        legacy: root.join("legacy"),
        upstream: Arc::new(ReadUpstream(Arc::clone(upstream))),
        boot: Some(BOOT),
        clock: Arc::new(ManualClock::new()),
        // The tests run no pass of the evictor's loop: the first is an hour away.
        evict_every: Duration::from_secs(3600),
        tags: None,
        disk,
        free_floor: 10,
        read_buffers: crate::server::local_cache::large::READ_BUFFERS,
        limits: tierstore_limits::Manager::unlimited(),
        keep_until_named: false,
        before_count: None,
    };
    let stack = stack::start(parts).unwrap();
    assert!(cache.serve_trees(stack.served()));
    stack
}
