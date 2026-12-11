//! The upstream of the read path: the S3 cold store a cache node is configured with
//! (`[cold_store] kind = "s3"`), as the fetch engine's [`Upstream`] (section 9 of
//! `docs/design/fetch-cache-serve.md`). `LOCATE` is one HEAD of the key; a part is one ranged
//! GET that carries `If-Match` with the object's entity tag, so no part reads another object
//! than the one `LOCATE` found.
//!
//! **Generations.** A location names the object's generation, and every part carries it. The
//! generation of an object is its entity tag: a tag of 32 hex digits (the MD5 of an object put
//! whole, or the content-derived generation of a tierstore storage node) is read as the 16 bytes
//! it spells, so the client of the S3 front sees the store's own tag; any other tag (an object
//! made by a multipart upload, `<hex>-<parts>`) is named by the first 16 bytes of the SHA-256 of
//! its text. The tag a generation came from is remembered, for at most [`TAGS_LIMIT`] objects
//! (the oldest is forgotten first), so that its parts can send it. A part of a generation that is
//! not remembered (an entry the journal restored after a restart, or one forgotten) asks HEAD
//! first: the part is sent when the object's tag still names that generation, and is a `412`
//! ([`UpstreamError::PreconditionFailed`]) when it names another. The front shows its clients the
//! remembered tag ([`S3Upstream::tag`]), so a GET and a HEAD of the key show one `ETag`.
//!
//! **The generation of the bytes.** The generation a part answers with is the one the `ETag` of
//! the store's answer names, never the one asked for: the engine refuses a part of another
//! generation, and an answer without an `ETag` is refused here
//! ([`UpstreamError::Transport`]), as nothing then says which object its bytes are of. So a
//! store that did not keep the `If-Match` of a ranged GET still cannot put the bytes of another
//! object in a fill, as long as it names the object its bytes are of.
//!
//! **Sources.** The store is one device, [`STORE`], which holds the whole of every object: a
//! location has one source, a hot copy of the object from its first byte to its last.
//!
//! **Time.** A part's GET may wait in this process before it is sent, for a place of the store's
//! pool of connections (`objstore-s3`'s `slots.rs`, shared with the cache's own reads and the
//! mount provider's). That is not the store's time: [`Upstream::get_sent`] marks the part's
//! `Sent` waiting from when its GET asks for a place until it is handed to a connection, so the
//! engine's pre-first-byte timeout and the first-byte time it records (its baselines, and what
//! the budget is told) run from there (4.3: local time is excluded): a busy pool neither cancels
//! a part as a stall nor stretches the baseline its timeout is made of. The HEAD that
//! finds the tag of a generation not remembered is a round trip to the store, before the mark: it
//! is the part's time. A GET sent again after a failure is timed from its new send; the wait
//! before it (the retry's pause and the pool) is not marked, and counts as before.
//!
//! **Failures.** A HEAD that finds no object is a definitive miss (a GET's is
//! [`UpstreamError::NotFound`]); a `412` is [`UpstreamError::PreconditionFailed`]; a `503`, a
//! `500` or another answer of the 5xx class is [`UpstreamError::Unavailable`], to be retried after
//! [`RETRY_AFTER_MS`]; anything else, a failure of the transport included, is
//! [`UpstreamError::Transport`] with the store's text. A report of a bad cell (`x-ts-report`) has
//! nowhere to go: the store keeps no per-cell checksums of the objects it holds, so it is dropped.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use futures::StreamExt as _;
use objstore_s3::s3::RequestClass;
use objstore_s3::{ByteRange, ObjectKey, ObjectStoreError};
use sha2::{Digest as _, Sha256};
use tierstore_fetch_api::ids::{ByteRange as PackRange, Class, PackKey};
use tierstore_fetch_api::upstream::{
    DeviceRef, DriveSignals, GetRequest, Located, Location, PartResponse, Report, Sent, Source,
    SourceKind, Upstream, UpstreamError,
};
use tierstore_format::ids::{Generation, NodeId};

use crate::S3Backend;

/// The one device of the store.
pub(crate) const STORE: DeviceRef = DeviceRef::Hot(NodeId(0));

/// The most objects whose tags are remembered.
pub(crate) const TAGS_LIMIT: usize = 65_536;

/// How long the engine waits before it asks again after the store answered `503` or another
/// answer of the 5xx class.
pub(crate) const RETRY_AFTER_MS: u64 = 1_000;

/// The name the location gives the store's copy of an object.
const FILE: &str = "s3";

/// The tags of the generations met, oldest first.
#[derive(Default)]
struct Tags {
    by_generation: BTreeMap<(String, Generation), String>,
    order: VecDeque<(String, Generation)>,
}

/// The S3 cold store as the engine's [`Upstream`] (see the module).
pub(crate) struct S3Upstream {
    backend: Arc<S3Backend>,
    tags: Mutex<Tags>,
    limit: usize,
}

impl S3Upstream {
    /// The upstream over the bucket of `backend`.
    #[must_use]
    pub(crate) fn new(backend: Arc<S3Backend>) -> Self {
        Self::with_limit(backend, TAGS_LIMIT)
    }

    /// The same, remembering the tags of at most `limit` objects (at least one).
    #[must_use]
    pub(crate) fn with_limit(backend: Arc<S3Backend>, limit: usize) -> Self {
        Self {
            backend,
            tags: Mutex::new(Tags::default()),
            limit: limit.max(1),
        }
    }

    fn tags(&self) -> std::sync::MutexGuard<'_, Tags> {
        self.tags.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Remembers that `generation` of `key` is the tag `etag`.
    fn remember(&self, key: &str, generation: Generation, etag: &str) {
        let mut tags = self.tags();
        let id = (key.to_owned(), generation);
        if tags
            .by_generation
            .insert(id.clone(), etag.to_owned())
            .is_none()
        {
            tags.order.push_back(id);
        }
        let excess = tags.order.len().saturating_sub(self.limit);
        let forgotten: Vec<(String, Generation)> = tags.order.drain(..excess).collect();
        for oldest in forgotten {
            tags.by_generation.remove(&oldest);
        }
    }

    /// The tag of `generation` of `key`, if it is remembered.
    fn remembered(&self, key: &str, generation: Generation) -> Option<String> {
        let id = (key.to_owned(), generation);
        self.tags().by_generation.get(&id).cloned()
    }

    /// The entity tag of `generation` of `key` without its quotes, as a HEAD of the key shows it,
    /// if it is remembered.
    #[must_use]
    pub(crate) fn tag(&self, key: &str, generation: Generation) -> Option<String> {
        let etag = self.remembered(key, generation)?;
        Some(etag.trim_matches('"').to_owned())
    }

    /// The tag of `generation` of `key`: remembered, or from a HEAD that finds the object still
    /// at that generation.
    async fn tag_of(&self, key: &PackKey, generation: Generation) -> Result<String, UpstreamError> {
        if let Some(etag) = self.remembered(&key.0, generation) {
            return Ok(etag);
        }
        let object = object_key(key)?;
        let head = self.backend.store.head(&object).await;
        let head = head.map_err(|error| failed(key, &error))?;
        let now = generation_of(&head.etag);
        if now != generation {
            return Err(UpstreamError::PreconditionFailed {
                key: key.clone(),
                device: STORE,
                actual: Some(now),
            });
        }
        self.remember(&key.0, generation, &head.etag);
        Ok(head.etag)
    }
}

/// The class of the store's queue that a request of the engine's `class` waits in.
fn request_class(class: Class) -> RequestClass {
    match class {
        Class::Demand => RequestClass::Demand,
        Class::Prepare => RequestClass::Prepare,
        Class::Background => RequestClass::Background,
    }
}

impl S3Upstream {
    /// `LOCATE`: one HEAD of `key`.
    async fn located(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        let object = object_key(key)?;
        let head = match self.backend.store.head(&object).await {
            Ok(head) => head,
            Err(ObjectStoreError::NotFound(_)) => return Ok(Located::DefinitiveMiss),
            Err(error) => return Err(failed(key, &error)),
        };
        let generation = generation_of(&head.etag);
        self.remember(&key.0, generation, &head.etag);
        Ok(Located::Found(Location {
            generation,
            size: Some(head.size),
            sources: vec![whole(head.size)],
            conflicts: Vec::new(),
        }))
    }

    /// One part: a ranged GET with `If-Match`, after a HEAD if the tag is not remembered;
    /// `waiting` called once its tag is known and before the GET asks for a connection, `sent`
    /// each time the GET is handed to one (see the module).
    async fn part(
        &self,
        req: GetRequest,
        waiting: &(dyn Fn() + Sync),
        sent: &(dyn Fn() + Sync),
    ) -> Result<PartResponse, UpstreamError> {
        let etag = self.tag_of(&req.key, req.generation).await?;
        waiting();
        let object = object_key(&req.key)?;
        let range = ByteRange::new(req.range.offset, req.range.len)
            .ok_or_else(|| transport(&req.key, format!("no bytes in the range {:?}", req.range)))?;
        let read = self
            .backend
            .store
            .get_stream_if_match_sent(&object, range, &etag, sent);
        let read = read.await.map_err(|error| failed(&req.key, &error))?;
        // The tag of the answer is the one the bytes are of (see the module).
        let Some(answered) = read.etag.as_deref() else {
            let why = "the store's answer to the part has no ETag: which object its bytes are of \
                       cannot be told";
            return Err(transport(&req.key, why.to_owned()));
        };
        let generation = generation_of(answered);
        let key = req.key.clone();
        let body = read
            .body
            .map(move |piece| piece.map_err(|error| failed(&key, &error)))
            .boxed();
        Ok(PartResponse {
            generation,
            signals: DriveSignals::default(),
            body,
        })
    }
}

#[async_trait::async_trait]
impl Upstream for S3Upstream {
    /// `LOCATE` as of class `demand`, as every request outside a scope (module docs).
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        self.locate_as(key, Class::Demand).await
    }

    async fn locate_as(&self, key: &PackKey, class: Class) -> Result<Located, UpstreamError> {
        request_class(class).scope(self.located(key)).await
    }

    async fn get(&self, req: GetRequest) -> Result<PartResponse, UpstreamError> {
        let class = request_class(req.class);
        class.scope(self.part(req, &|| {}, &|| {})).await
    }

    async fn get_sent(&self, req: GetRequest, sent: &Sent) -> Result<PartResponse, UpstreamError> {
        let class = request_class(req.class);
        class
            .scope(self.part(req, &|| sent.waiting(), &|| sent.now()))
            .await
    }

    async fn report(&self, _key: &PackKey, _source: &Source, _range: PackRange, _report: Report) {}
}

/// The generation an entity tag names (see the module).
#[must_use]
pub(crate) fn generation_of(etag: &str) -> Generation {
    let text = etag.trim_matches('"');
    let mut bytes = [0u8; 16];
    if hex::decode_to_slice(text, &mut bytes).is_ok() {
        return Generation(bytes);
    }
    let digest = Sha256::digest(text.as_bytes());
    bytes.copy_from_slice(&digest[..16]);
    Generation(bytes)
}

/// The one source of an object of `size` bytes: the store's copy of the whole of it.
pub(crate) fn whole(size: u64) -> Source {
    Source {
        device: STORE,
        kind: SourceKind::Hot {
            file: FILE.to_owned(),
            offset: 0,
        },
        extent: PackRange {
            offset: 0,
            len: size,
        },
    }
}

/// The store's name for `key`.
fn object_key(key: &PackKey) -> Result<ObjectKey, UpstreamError> {
    ObjectKey::new(key.0.as_str()).map_err(|error| transport(key, error.to_string()))
}

/// A failure of the transport, or one the engine has no other name for, with `reason`.
fn transport(key: &PackKey, reason: String) -> UpstreamError {
    UpstreamError::Transport {
        key: key.clone(),
        device: STORE,
        reason,
    }
}

/// What a failed call of the store on `key` is to the engine (see the module).
fn failed(key: &PackKey, error: &ObjectStoreError) -> UpstreamError {
    match error {
        ObjectStoreError::NotFound(_) => UpstreamError::NotFound {
            key: key.clone(),
            device: STORE,
        },
        ObjectStoreError::Service { status: 412, .. } => UpstreamError::PreconditionFailed {
            key: key.clone(),
            device: STORE,
            actual: None,
        },
        ObjectStoreError::Service { status, .. } if (500..600).contains(status) => {
            UpstreamError::Unavailable {
                key: key.clone(),
                device: STORE,
                retry_after_ms: RETRY_AFTER_MS,
                signals: DriveSignals::default(),
            }
        }
        other => transport(key, other.to_string()),
    }
}
