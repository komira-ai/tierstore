//! [`CheckPacks`]: the upstream of the read path of a build node with a mount provider, which
//! answers the fills of the update check's pack itself.
//!
//! A build node over an S3 cold store serves a tree placed from its manifest from its read path
//! (`local_cache::large::stack`): the tree's session reads the tree's packs through the fetch
//! engine, whose upstream is the cold store's own client, not the node's upstream that
//! [`CheckUpstream`](super::CheckUpstream) is in front of. The check's pack is in no store, so
//! without this front the read path finds it nowhere, and every file of the tree of the check
//! placed from its manifest is an I/O error through the mount.
//!
//! A `locate` of the key of the check's pack ([`pack_key`]) is answered from memory: found, of the
//! generation the cold store's client would name for the tag
//! [`CheckUpstream`](super::CheckUpstream) gives it (the hex of its SHA-256), with its size and one
//! source, the whole of it. A part of it
//! is its bytes over the range asked, of that generation: a part of another generation is
//! `PreconditionFailed` naming this one, and a range not within the pack a transport failure, as
//! the cold store's client answers them. A report on it is dropped, as the cold store's client
//! drops every report. Every other key goes to the upstream unchanged, so a job's packs are read as
//! before; the key is exact, as [`CheckUpstream`](super::CheckUpstream)'s keys are.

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

use super::{pack, pack_key};
use crate::server::local_cache::large::upstream::{STORE, generation_of, whole};

/// The read path's upstream with the update check's pack in front of it.
pub(in crate::server) struct CheckPacks {
    /// The key of the check's pack.
    key: PackKey,
    /// Its bytes.
    bytes: Bytes,
    /// Its generation.
    generation: Generation,
    /// The upstream.
    inner: Arc<dyn Upstream>,
}

impl CheckPacks {
    /// `inner`, with the check's pack in front of it.
    pub(in crate::server) fn new(inner: Arc<dyn Upstream>) -> Self {
        let bytes = Bytes::from(pack());
        let generation = generation_of(&hex::encode(Sha256::digest(&bytes)));
        Self {
            key: PackKey(pack_key()),
            bytes,
            generation,
            inner,
        }
    }

    /// The bytes of the pack over `range`: none when the range is empty or not within it.
    fn slice(&self, range: ByteRange) -> Option<Bytes> {
        let end = range.end()?;
        let within = range.len > 0 && end <= self.bytes.len() as u64;
        // Both bounds are at most the pack's length, which came from a `usize`.
        within.then(|| self.bytes.slice(range.offset as usize..end as usize))
    }

    /// The part `req` asks of the check's pack (see the module).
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
                    "the range {:?} is not within the update check's pack of {} bytes",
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

#[async_trait::async_trait]
impl Upstream for CheckPacks {
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        if *key != self.key {
            return self.inner.locate(key).await;
        }
        let size = self.bytes.len() as u64;
        Ok(Located::Found(Location {
            generation: self.generation,
            size: Some(size),
            sources: vec![whole(size)],
            conflicts: Vec::new(),
        }))
    }

    async fn get(&self, req: GetRequest) -> Result<PartResponse, UpstreamError> {
        if req.key != self.key {
            return self.inner.get(req).await;
        }
        self.part(&req)
    }

    async fn report(&self, key: &PackKey, source: &Source, range: ByteRange, report: Report) {
        if *key != self.key {
            self.inner.report(key, source, range, report).await;
        }
    }
}
