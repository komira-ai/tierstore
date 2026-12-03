//! The timing wrappers of the `hot-put` verb: a [`tierstore::Backend`] that forwards every call
//! to the backend it wraps and writes down how long the call took, by the class it belongs to
//! ([`Class`]). One [`Recorder`] is shared by the wrapper of the hot tier and the wrapper of the
//! cold tier, so the verb reads both from one place. Time is read from the harness's
//! [`Clock`], so a test moves it by hand.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use tierstore::{
    Backend, BodyDigests, ByteRange, Error, Listed, Meta, OpenUpload, Opened, PartBody, PutAnswer,
    PutClaim, PutKind, ReadBody, Span, Staged, UploadedPart, UploadsAfter,
};

use crate::clock::Clock;

/// The prefix of the keys of entries in the hot tier (`tierstore::entry_key`).
const ENTRIES: &str = "_entries/";

/// What a call is, for the table: the calls of one put that cost differently are told apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// A HEAD of the hot tier.
    HotHead,
    /// A tagged put of an entry: the creation of the entry of a key.
    EntryCreate,
    /// A streamed put of an object: the object's bytes.
    Object,
    /// The staging of an object (`stage_stream`): the bytes are written, not yet visible.
    ObjectStage,
    /// The publishing of a staged object: the object becomes visible.
    ObjectPublish,
    /// A conditional put of an entry: the landing of the put.
    EntryAdvance,
    /// Any other call of the hot tier (a read of the usage object, a heartbeat, a listing).
    HotOther,
    /// A HEAD of the cold tier.
    ColdHead,
    /// Any other call of the cold tier.
    ColdOther,
}

impl Class {
    /// Every class, in the order of the table.
    pub const ALL: [Class; 9] = [
        Class::HotHead,
        Class::EntryCreate,
        Class::Object,
        Class::ObjectStage,
        Class::ObjectPublish,
        Class::EntryAdvance,
        Class::HotOther,
        Class::ColdHead,
        Class::ColdOther,
    ];

    /// The class's name in the table.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Class::HotHead => "hot-head",
            Class::EntryCreate => "entry-create",
            Class::Object => "object",
            Class::ObjectStage => "object-stage",
            Class::ObjectPublish => "object-publish",
            Class::EntryAdvance => "entry-advance",
            Class::HotOther => "hot-other",
            Class::ColdHead => "cold-head",
            Class::ColdOther => "cold-other",
        }
    }

    /// The place of the class in [`Class::ALL`].
    fn index(self) -> usize {
        match self {
            Class::HotHead => 0,
            Class::EntryCreate => 1,
            Class::Object => 2,
            Class::ObjectStage => 3,
            Class::ObjectPublish => 4,
            Class::EntryAdvance => 5,
            Class::HotOther => 6,
            Class::ColdHead => 7,
            Class::ColdOther => 8,
        }
    }
}

/// Which tier a wrapper is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// The hot tier.
    Hot,
    /// The cold tier.
    Cold,
}

/// The kind of a call, as far as the classes care.
#[derive(Clone, Copy)]
enum Kind {
    Head,
    TaggedPut,
    StreamedPut,
    Stage,
    Publish,
    ConditionalPut,
    Other,
}

fn classify(tier: Tier, kind: Kind, key: &str) -> Class {
    let entry = key.starts_with(ENTRIES);
    match (tier, kind) {
        (Tier::Hot, Kind::Head) => Class::HotHead,
        (Tier::Hot, Kind::TaggedPut) if entry => Class::EntryCreate,
        (Tier::Hot, Kind::StreamedPut) if !entry => Class::Object,
        (Tier::Hot, Kind::Stage) if !entry => Class::ObjectStage,
        (Tier::Hot, Kind::Publish) if !entry => Class::ObjectPublish,
        (Tier::Hot, Kind::ConditionalPut) if entry => Class::EntryAdvance,
        (Tier::Hot, _) => Class::HotOther,
        (Tier::Cold, Kind::Head) => Class::ColdHead,
        (Tier::Cold, _) => Class::ColdOther,
    }
}

/// The durations written down, by class, while the recorder is on.
pub struct Recorder {
    clock: Arc<dyn Clock>,
    on: AtomicBool,
    samples: Mutex<Vec<Vec<u64>>>,
}

impl Recorder {
    /// A recorder that is off: calls are passed on and not timed until [`Recorder::enable`].
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Arc<Self> {
        Arc::new(Self {
            clock,
            on: AtomicBool::new(false),
            samples: Mutex::new(vec![Vec::new(); Class::ALL.len()]),
        })
    }

    /// Starts writing calls down (and reading the clock for them).
    pub fn enable(&self) {
        self.on.store(true, Ordering::SeqCst);
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Vec<u64>>> {
        self.samples.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The microseconds of each call of `class`, in the order they ended.
    #[must_use]
    pub fn durations(&self, class: Class) -> Vec<u64> {
        self.lock()[class.index()].clone()
    }

    /// How many calls of each class were written down so far, in the order of [`Class::ALL`].
    #[must_use]
    pub fn counts(&self) -> Vec<usize> {
        self.lock().iter().map(Vec::len).collect()
    }

    async fn timed<T>(&self, class: Class, call: impl Future<Output = T> + Send) -> T {
        if !self.on.load(Ordering::SeqCst) {
            return call.await;
        }
        let start = self.clock.now_us();
        let answer = call.await;
        let took = self.clock.now_us().saturating_sub(start);
        self.lock()[class.index()].push(took);
        answer
    }
}

/// Passes every call to the backend it wraps and writes down how long it took.
pub struct TimingBackend {
    inner: Arc<dyn Backend>,
    recorder: Arc<Recorder>,
    tier: Tier,
}

impl TimingBackend {
    /// A wrapper of `inner`, which is the `tier` of the proxy, writing to `recorder`.
    #[must_use]
    pub fn new(inner: Arc<dyn Backend>, recorder: Arc<Recorder>, tier: Tier) -> Self {
        Self {
            inner,
            recorder,
            tier,
        }
    }

    async fn through<T>(&self, kind: Kind, key: &str, call: impl Future<Output = T> + Send) -> T {
        let class = classify(self.tier, kind, key);
        self.recorder.timed(class, call).await
    }
}

#[async_trait]
impl Backend for TimingBackend {
    fn needs_length(&self) -> bool {
        self.inner.needs_length()
    }

    fn refuses_held_key_after_body(&self) -> bool {
        self.inner.refuses_held_key_after_body()
    }

    fn single_put_max(&self) -> Option<u64> {
        self.inner.single_put_max()
    }

    fn same_version(&self, a: &Meta, b: &Meta) -> bool {
        self.inner.same_version(a, b)
    }

    fn tags_are_md5(&self) -> bool {
        self.inner.tags_are_md5()
    }

    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        let call = self.inner.put(key, body);
        self.through(Kind::Other, key, call).await
    }

    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        let call = self.inner.put_tagged(key, body);
        self.through(Kind::TaggedPut, key, call).await
    }

    async fn put_stream(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<(), Error> {
        let call = self.inner.put_stream(key, len, body);
        self.through(Kind::StreamedPut, key, call).await
    }

    async fn put_stream_tagged(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        let call = self.inner.put_stream_tagged(key, len, body);
        self.through(Kind::StreamedPut, key, call).await
    }

    async fn put_stream_answered(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        hot_only: bool,
    ) -> Result<Option<PutAnswer>, Error> {
        let call = self.inner.put_stream_answered(key, len, body, hot_only);
        self.through(Kind::StreamedPut, key, call).await
    }

    async fn put_stream_replacing(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        claim: &PutClaim,
    ) -> Result<Option<PutAnswer>, Error> {
        let call = self.inner.put_stream_replacing(key, len, body, claim);
        self.through(Kind::StreamedPut, key, call).await
    }

    async fn put_stream_hot_only(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<(), Error> {
        let call = self.inner.put_stream_hot_only(key, len, body);
        self.through(Kind::StreamedPut, key, call).await
    }

    async fn stage_stream<'a>(
        &'a self,
        key: &'a str,
        len: Option<u64>,
        body: PartBody<'a>,
        hot_only: bool,
    ) -> Result<Staged<'a>, Error> {
        let call = self.inner.stage_stream(key, len, body, hot_only);
        let staged = self.through(Kind::Stage, key, call).await?;
        let recorder = Arc::clone(&self.recorder);
        let class = classify(self.tier, Kind::Publish, key);
        Ok(Staged::new(async move {
            recorder.timed(class, staged.publish()).await
        }))
    }

    async fn put_stream_digested(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        kind: PutKind<'_>,
        digests: BodyDigests,
    ) -> Result<Option<PutAnswer>, Error> {
        let call = self
            .inner
            .put_stream_digested(key, len, body, kind, digests);
        self.through(Kind::StreamedPut, key, call).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        let call = self.inner.put_if_match(key, body, etag);
        self.through(Kind::ConditionalPut, key, call).await
    }

    async fn put_stream_if_match(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        etag: &str,
    ) -> Result<String, Error> {
        let call = self.inner.put_stream_if_match(key, len, body, etag);
        self.through(Kind::ConditionalPut, key, call).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        let call = self.inner.get(key, range);
        self.through(Kind::Other, key, call).await
    }

    async fn get_tagged(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<(Bytes, String), Error> {
        let call = self.inner.get_tagged(key, range);
        self.through(Kind::Other, key, call).await
    }

    async fn get_stream(&self, key: &str, range: Option<ByteRange>) -> Result<ReadBody, Error> {
        let call = self.inner.get_stream(key, range);
        self.through(Kind::Other, key, call).await
    }

    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        let call = self.inner.open_read(key, span);
        self.through(Kind::Other, key, call).await
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        let call = self.inner.head(key);
        self.through(Kind::Head, key, call).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        let call = self.inner.delete(key);
        self.through(Kind::Other, key, call).await
    }

    async fn delete_if_match(&self, key: &str, etag: &str) -> Result<(), Error> {
        let call = self.inner.delete_if_match(key, etag);
        self.through(Kind::Other, key, call).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        let call = self.inner.list(prefix);
        self.through(Kind::Other, prefix, call).await
    }

    async fn create_upload(&self, key: &str) -> Result<String, Error> {
        let call = self.inner.create_upload(key);
        self.through(Kind::Other, key, call).await
    }

    async fn upload_part(
        &self,
        key: &str,
        id: &str,
        number: u32,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        let call = self.inner.upload_part(key, id, number, body);
        self.through(Kind::Other, key, call).await
    }

    async fn upload_part_with_len(
        &self,
        key: &str,
        id: &str,
        number: u32,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        let call = self.inner.upload_part_with_len(key, id, number, len, body);
        self.through(Kind::Other, key, call).await
    }

    async fn complete_upload(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
    ) -> Result<String, Error> {
        let call = self.inner.complete_upload(key, id, parts);
        self.through(Kind::Other, key, call).await
    }

    async fn complete_upload_if_match(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
        etag: &str,
    ) -> Result<String, Error> {
        let call = self.inner.complete_upload_if_match(key, id, parts, etag);
        self.through(Kind::Other, key, call).await
    }

    async fn abort_upload(&self, key: &str, id: &str) -> Result<(), Error> {
        let call = self.inner.abort_upload(key, id);
        self.through(Kind::Other, key, call).await
    }

    async fn list_uploads(
        &self,
        prefix: &str,
        after: Option<UploadsAfter<'_>>,
        max_uploads: usize,
    ) -> Result<Vec<OpenUpload>, Error> {
        let call = self.inner.list_uploads(prefix, after, max_uploads);
        self.through(Kind::Other, prefix, call).await
    }

    async fn list_parts(
        &self,
        key: &str,
        id: &str,
        after: Option<u32>,
        max_parts: usize,
    ) -> Result<Vec<UploadedPart>, Error> {
        let call = self.inner.list_parts(key, id, after, max_parts);
        self.through(Kind::Other, key, call).await
    }
}

#[cfg(test)]
#[path = "hotput_timing_tests.rs"]
mod tests;
