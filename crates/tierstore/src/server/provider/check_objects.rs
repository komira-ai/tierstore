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
//! a `locate` of the check's pack, of the list of its tree, or of the manifest of
//! [`WITH_SIDECAR`](super::WITH_SIDECAR) is found from memory, of the generation the cold store's
//! client would name for the tag [`CheckUpstream`](super::CheckUpstream) gives the object (the hex
//! of its SHA-256), with its size and one source, the whole of it. The cache reads a small
//! object, and one whose tag the cold store's client does not remember, through the node's
//! upstream, where [`CheckUpstream`](super::CheckUpstream) answers it. A part of one of the objects
//! is its bytes over the range asked, of that generation: a part of another generation is
//! `PreconditionFailed` naming this one, and a range not within the object a transport failure, as
//! the cold store's client answers them. A report on any of these keys is dropped, as the cold
//! store's client drops every report. Every other key goes to the upstream unchanged, so a job's
//! objects are read as before; the keys are exact.

use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt as _;
use sha2::{Digest as _, Sha256};
use tierstore_fetch_api::ids::{ByteRange, PackKey};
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
    /// The upstream.
    inner: Arc<dyn Upstream>,
}

impl CheckObjects {
    /// `inner`, with the check's objects in front of it, the trees' named under the folder
    /// `content`.
    pub(in crate::server) fn new(inner: Arc<dyn Upstream>, content: &ContentAddressed) -> Self {
        let mut objects = BTreeMap::new();
        objects.insert(PackKey(pack_key()), Object::of(Bytes::from(pack())));
        for tree in TREES {
            objects.insert(
                PackKey(tree.key_in(content)),
                Object::of(Bytes::from_static(tree.list)),
            );
            objects.insert(
                PackKey(tree.sidecar_key_in(content)),
                Object::of(Bytes::from_static(tree.sidecar)),
            );
        }
        Self { objects, inner }
    }
}

#[async_trait::async_trait]
impl Upstream for CheckObjects {
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        let Some(object) = self.objects.get(key) else {
            return self.inner.locate(key).await;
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
        match self.objects.get(&req.key) {
            Some(object) => object.part(&req),
            None => self.inner.get(req).await,
        }
    }

    async fn report(&self, key: &PackKey, source: &Source, range: ByteRange, report: Report) {
        if !self.objects.contains_key(key) {
            self.inner.report(key, source, range, report).await;
        }
    }
}
