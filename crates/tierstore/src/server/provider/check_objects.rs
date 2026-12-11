//! [`CheckObjects`]: the upstream of the read path of a cache node with a mount provider, which
//! answers the update check's objects itself.
//!
//! A cache node over an S3 cold store has a read path (`local_cache::large::stack`) whose upstream
//! is the cold store's own client, not the node's upstream that
//! [`CheckUpstream`](super::CheckUpstream) is in front of, and the check's objects are in no store.
//! Two readers ask it:
//! - the local cache, for a key it holds none of whose GET (through the node's upstream, where
//!   [`CheckUpstream`](super::CheckUpstream) answers the check's keys) found it larger than
//!   `whole_fill_limit`, locates the key there before the engine reads it, and a definitive miss is
//!   the read's `NotFound`;
//! - the tree placed from its manifest is served from the read path, whose session reads the
//!   tree's pack through the fetch engine: without this front every file of that tree is an I/O
//!   error through the mount.
//!
//! So the keys [`CheckUpstream`](super::CheckUpstream) answers are answered here the same way:
//! a `locate` of the check's pack, of the list of one of its trees, or of the manifest of
//! [`WITH_SIDECAR`](super::WITH_SIDECAR) is found from memory, of the generation the cold store's
//! client would name for the tag [`CheckUpstream`](super::CheckUpstream) gives the object (the hex
//! of its SHA-256), with its size and one source, the whole of it; and a `locate` of the manifest
//! key of [`WITHOUT_SIDECAR`](super::WITHOUT_SIDECAR) is a definitive miss. The cache reads a small
//! object, and one whose tag the cold store's client does not remember, through the node's
//! upstream, where [`CheckUpstream`](super::CheckUpstream) answers it. A part of one of the objects
//! is its bytes over the range asked, of that generation: a part of another generation is
//! `PreconditionFailed` naming this one, a range not within the object a transport failure, and a
//! part of the absent manifest `NotFound`, as the cold store's client answers them. A report on
//! any of these keys is dropped, as the cold store's client drops every report. Every other key
//! goes to the upstream unchanged, so a job's objects are read as before; the keys are exact.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt as _;
use sha2::{Digest as _, Sha256};
use tierstore_fetch_api::ids::{ByteRange, Class, PackKey};
use tierstore_fetch_api::upstream::{
    DriveSignals, GetRequest, Located, Location, PartResponse, Report, Source, Upstream,
    UpstreamError,
};
use tierstore_format::ids::Generation;

use super::{TREES, pack, pack_key};
use crate::ContentAddressed;
use crate::server::local_cache::large::upstream::{STORE, generation_of, whole};

/// One object of the check.
struct Object {
    /// Its bytes.
    bytes: Bytes,
    /// Its generation.
    generation: Generation,
}

impl Object {
    /// The object of `bytes`.
    fn of(bytes: Bytes) -> Self {
        let generation = generation_of(&hex::encode(Sha256::digest(&bytes)));
        Self { bytes, generation }
    }

    /// Its bytes over `range`: none when the range is empty or not within them.
    fn slice(&self, range: ByteRange) -> Option<Bytes> {
        let end = range.end()?;
        let within = range.len > 0 && end <= self.bytes.len() as u64;
        // Both bounds are at most the object's length, which came from a `usize`.
        within.then(|| self.bytes.slice(range.offset as usize..end as usize))
    }

    /// The part `req` asks of it (see the module).
    fn part(&self, req: &GetRequest) -> Result<PartResponse, UpstreamError> {
        if req.generation != self.generation {
            return Err(UpstreamError::PreconditionFailed {
                key: req.key.clone(),
                device: STORE,
                actual: Some(self.generation),
            });
        }
        let Some(bytes) = self.slice(req.range) else {
            return Err(UpstreamError::Transport {
                key: req.key.clone(),
                device: STORE,
                reason: format!(
                    "the range {:?} is not within the update check's object of {} bytes",
                    req.range,
                    self.bytes.len()
                ),
            });
        };
        Ok(PartResponse {
            generation: self.generation,
            signals: DriveSignals::default(),
            body: futures::stream::once(std::future::ready(Ok(bytes))).boxed(),
        })
    }
}

/// The read path's upstream with the update check's objects in front of it.
pub(in crate::server) struct CheckObjects {
    /// The check's objects, by key.
    objects: BTreeMap<PackKey, Object>,
    /// The keys the check says are not there: the manifest of the tree without one.
    absent: BTreeSet<PackKey>,
    /// The upstream.
    inner: Arc<dyn Upstream>,
}

impl CheckObjects {
    /// `inner`, with the check's objects in front of it, the trees' named under the folder
    /// `content`.
    pub(in crate::server) fn new(inner: Arc<dyn Upstream>, content: &ContentAddressed) -> Self {
        let mut objects = BTreeMap::new();
        objects.insert(PackKey(pack_key()), Object::of(Bytes::from(pack())));
        let mut absent = BTreeSet::new();
        for tree in TREES {
            objects.insert(
                PackKey(tree.key_in(content)),
                Object::of(Bytes::from_static(tree.list)),
            );
            let manifest = PackKey(tree.sidecar_key_in(content));
            match tree.sidecar {
                Some(bytes) => {
                    objects.insert(manifest, Object::of(Bytes::from_static(bytes)));
                }
                None => {
                    absent.insert(manifest);
                }
            }
        }
        Self {
            objects,
            absent,
            inner,
        }
    }

    /// Whether `key` is one of the check's, there or not.
    fn owns(&self, key: &PackKey) -> bool {
        self.objects.contains_key(key) || self.absent.contains(key)
    }
}

#[async_trait::async_trait]
impl Upstream for CheckObjects {
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        self.locate_as(key, Class::Demand).await
    }

    /// The check's own objects are located here; any other as of `class` by the upstream it wraps.
    async fn locate_as(&self, key: &PackKey, class: Class) -> Result<Located, UpstreamError> {
        if self.absent.contains(key) {
            return Ok(Located::DefinitiveMiss);
        }
        let Some(object) = self.objects.get(key) else {
            return self.inner.locate_as(key, class).await;
        };
        let size = object.bytes.len() as u64;
        Ok(Located::Found(Location {
            generation: object.generation,
            size: Some(size),
            sources: vec![whole(size)],
            conflicts: Vec::new(),
        }))
    }

    async fn get(&self, req: GetRequest) -> Result<PartResponse, UpstreamError> {
        if self.absent.contains(&req.key) {
            return Err(UpstreamError::NotFound {
                key: req.key,
                device: STORE,
            });
        }
        match self.objects.get(&req.key) {
            Some(object) => object.part(&req),
            None => self.inner.get(req).await,
        }
    }

    async fn report(&self, key: &PackKey, source: &Source, range: ByteRange, report: Report) {
        if !self.owns(key) {
            self.inner.report(key, source, range, report).await;
        }
    }
}
