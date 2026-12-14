//! A wrapper that fails or delays the calls of another [`Backend`], for tests.

use std::collections::{BTreeMap, VecDeque};
use std::iter::repeat_n;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;

use crate::{
    Backend, BodyDigests, ByteRange, Error, Listed, Meta, OpenUpload, Opened, PartBody, PutAnswer,
    PutClaim, PutCondition, PutKind, ReadBody, Span, Stub, UploadedPart, UploadsAfter,
};

/// The kinds of call a [`FaultyBackend`] tells apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Op {
    /// [`Backend::put`].
    Put,
    /// [`Backend::put_if_match`].
    PutIfMatch,
    /// [`Backend::get`], [`Backend::get_tagged`], [`Backend::get_stream`] and
    /// [`Backend::open_read`].
    Get,
    /// [`Backend::head`].
    Head,
    /// [`Backend::delete`].
    Delete,
    /// [`Backend::delete_if_match`].
    DeleteIfMatch,
    /// [`Backend::list`].
    List,
    /// [`Backend::create_upload`].
    CreateUpload,
    /// [`Backend::upload_part`].
    UploadPart,
    /// [`Backend::complete_upload`] and [`Backend::complete_upload_if_match`].
    CompleteUpload,
    /// [`Backend::abort_upload`].
    AbortUpload,
    /// [`Backend::list_uploads`].
    ListUploads,
    /// [`Backend::list_parts`].
    ListParts,
}

/// The error of a call that fails because its backend is down or was told to fail it.
fn unavailable(op: Op) -> Error {
    Error::Unavailable(format!("{op:?} failed on purpose"))
}

/// An error for the next call of a kind on a key with a given prefix.
struct Rule {
    op: Op,
    prefix: String,
    /// Taken by the call that fails; a rule without one is used up.
    error: Option<Error>,
}

impl Rule {
    fn applies(&self, op: Op, key: &str) -> bool {
        let matched = (self.op, key.starts_with(&self.prefix), self.error.is_some());
        matched == (op, true, true)
    }
}

#[derive(Default)]
struct Plan {
    /// The errors the next calls of a kind fail with, one for each, the first one first.
    fail: BTreeMap<Op, VecDeque<Error>>,
    /// The errors for single calls chosen by their key.
    keyed: Vec<Rule>,
    /// How long a call of a kind waits before it runs.
    delay: BTreeMap<Op, Duration>,
    /// Whether every call fails.
    down: bool,
    /// How many calls of a kind were made, failed or not.
    calls: BTreeMap<Op, u64>,
    /// How many calls of a kind were made on a key, failed or not (for a list call, the key is
    /// the prefix listed).
    keyed_calls: BTreeMap<(Op, String), u64>,
    /// The kind and key of every call, failed or not, in the order of the calls.
    log: Vec<(Op, String)>,
    /// The prefix of every list call, failed or not, in the order of the calls.
    listed: Vec<String>,
    /// The length every call that uploads a part was given, failed or not, in the order of the
    /// calls.
    lengths: Vec<Option<u64>>,
    /// The range every get was given, failed or not, in the order of the calls.
    ranges: Vec<Option<(u64, u64)>>,
}

/// Passes every call to the backend it wraps, unless it was told to fail or delay it.
///
/// A failed call returns [`Error::Unavailable`] without reaching the wrapped backend.
pub struct FaultyBackend {
    inner: Arc<dyn Backend>,
    plan: Mutex<Plan>,
    /// What this wrapper says is the longest object its backend writes in one request, in place
    /// of the answer of the wrapped backend.
    single_put_max: Option<u64>,
    /// Whether an answer to a streamed write is passed on without the tag the backend gave: a
    /// store whose answer to a write has none.
    untagged: bool,
    /// Whether this wrapper says its backend keeps no write tokens
    /// ([`Backend::keeps_write_tokens`]), whatever the backend says.
    tokenless: bool,
    /// Whether this wrapper says its backend does not judge the tag of a conditional delete
    /// itself ([`Backend::deletes_conditionally`]), whatever the backend says.
    unjudged_deletes: bool,
}

impl FaultyBackend {
    /// A wrapper that passes everything through.
    #[must_use]
    pub fn new(inner: Arc<dyn Backend>) -> Self {
        Self {
            inner,
            plan: Mutex::new(Plan::default()),
            single_put_max: None,
            untagged: false,
            tokenless: false,
            unjudged_deletes: false,
        }
    }

    /// This wrapper saying that its backend writes an object of more than `max` bytes in
    /// several requests ([`Backend::single_put_max`]), whatever the backend says.
    #[must_use]
    pub fn with_single_put_max(mut self, max: u64) -> Self {
        self.single_put_max = Some(max);
        self
    }

    /// This wrapper giving no tag with the answer to a streamed write
    /// ([`Backend::put_stream_answered`]), as a store does whose answer has none.
    #[must_use]
    pub fn without_answers(mut self) -> Self {
        self.untagged = true;
        self
    }

    /// This wrapper saying that its backend keeps no write tokens
    /// ([`Backend::keeps_write_tokens`]), as a store does that keeps no metadata.
    #[must_use]
    pub fn without_write_tokens(mut self) -> Self {
        self.tokenless = true;
        self
    }

    /// This wrapper saying that its backend does not judge the tag of a conditional delete
    /// itself ([`Backend::deletes_conditionally`]), as an S3 tier whose `conditional_delete` is
    /// off says; the deletes it passes on are unchanged.
    #[must_use]
    pub fn without_conditional_delete(mut self) -> Self {
        self.unjudged_deletes = true;
        self
    }

    /// Fails the next `count` calls of kind `op` with [`Error::Unavailable`], in place of the
    /// failures planned for that kind before.
    pub fn fail_next(&self, op: Op, count: u32) {
        let errors: VecDeque<Error> = repeat_n(unavailable(op), count as usize).collect();
        self.plan().fail.insert(op, errors);
    }

    /// Fails one more call of kind `op`, after those already planned to fail, with `error`.
    pub fn fail_next_with(&self, op: Op, error: Error) {
        self.plan().fail.entry(op).or_default().push_back(error);
    }

    /// Fails the next call of kind `op` on a key that starts with `key_prefix` with `error`
    /// (for a list call, the key is the prefix listed). Other calls, and later calls on such
    /// keys, are not affected.
    pub fn fail_next_on(&self, op: Op, key_prefix: &str, error: Error) {
        let rule = Rule {
            op,
            prefix: key_prefix.to_owned(),
            error: Some(error),
        };
        self.plan().keyed.push(rule);
    }

    /// Fails every call while `down`, whatever its kind.
    pub fn set_down(&self, down: bool) {
        self.plan().down = down;
    }

    /// Makes every call of kind `op` wait `delay` (tokio time) before it runs, or stops
    /// doing so for `None`.
    pub fn set_delay(&self, op: Op, delay: Option<Duration>) {
        let mut plan = self.plan();
        match delay {
            Some(delay) => plan.delay.insert(op, delay),
            None => plan.delay.remove(&op),
        };
    }

    /// How many calls of kind `op` were made, the failed ones included.
    #[must_use]
    pub fn calls(&self, op: Op) -> u64 {
        self.plan().calls.get(&op).copied().unwrap_or(0)
    }

    /// How many calls of kind `op` were made on exactly `key`, the failed ones included (for a
    /// list call, `key` is the prefix listed).
    #[must_use]
    pub fn calls_on(&self, op: Op, key: &str) -> u64 {
        let asked = (op, key.to_owned());
        self.plan().keyed_calls.get(&asked).copied().unwrap_or(0)
    }

    /// The kind and key of every call made, the failed ones included, in the order of the calls
    /// (for a list call, the key is the prefix listed).
    #[must_use]
    pub fn call_log(&self) -> Vec<(Op, String)> {
        self.plan().log.clone()
    }

    /// The prefix of every list call made, the failed ones included, in the order of the
    /// calls. A paged listing is a list call too.
    #[must_use]
    pub fn listed_prefixes(&self) -> Vec<String> {
        self.plan().listed.clone()
    }

    /// The length that each call that uploads a part (with or without a length) was given, the
    /// failed ones included, in the order of the calls: `None` where the caller gave none.
    #[must_use]
    pub fn part_lengths(&self) -> Vec<Option<u64>> {
        self.plan().lengths.clone()
    }

    /// The range (offset and length) each get was given, the failed ones included, in the order
    /// of the calls: `None` where the caller gave none.
    #[must_use]
    pub fn get_ranges(&self) -> Vec<Option<(u64, u64)>> {
        self.plan().ranges.clone()
    }

    fn plan(&self) -> MutexGuard<'_, Plan> {
        // No method panics while holding the lock, so a poisoned plan is still whole.
        self.plan.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts the call, and says how long it is to wait and with what error it is to fail, if
    /// it is to. A planned failure is used up by the call even when the backend is down.
    fn arrive(&self, op: Op, key: &str) -> (Option<Duration>, Option<Error>) {
        let mut plan = self.plan();
        *plan.calls.entry(op).or_insert(0) += 1;
        *plan.keyed_calls.entry((op, key.to_owned())).or_insert(0) += 1;
        plan.log.push((op, key.to_owned()));
        let delay = plan.delay.get(&op).copied();
        let injected = match plan.fail.get_mut(&op) {
            Some(planned) => planned.pop_front(),
            None => None,
        };
        let keyed = plan
            .keyed
            .iter_mut()
            .find(|rule| rule.applies(op, key))
            .and_then(|rule| rule.error.take());
        let error = if plan.down {
            Some(unavailable(op))
        } else {
            injected.or(keyed)
        };
        (delay, error)
    }

    async fn enter(&self, op: Op, key: &str) -> Result<(), Error> {
        let (delay, error) = self.arrive(op, key);
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl Backend for FaultyBackend {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.enter(Op::Put, key).await?;
        self.inner.put(key, body).await
    }

    /// A tagged put is a call of kind [`Op::Put`], so what is planned for puts applies to it.
    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        self.enter(Op::Put, key).await?;
        self.inner.put_tagged(key, body).await
    }

    fn needs_length(&self) -> bool {
        self.inner.needs_length()
    }

    fn keeps_write_tokens(&self) -> bool {
        !self.tokenless && self.inner.keeps_write_tokens()
    }

    fn deletes_conditionally(&self) -> bool {
        !self.unjudged_deletes && self.inner.deletes_conditionally()
    }

    fn refuses_held_key_after_body(&self) -> bool {
        self.inner.refuses_held_key_after_body()
    }

    fn single_put_max(&self) -> Option<u64> {
        self.single_put_max.or_else(|| self.inner.single_put_max())
    }

    fn same_version(&self, a: &Meta, b: &Meta) -> bool {
        self.inner.same_version(a, b)
    }

    fn tags_are_md5(&self) -> bool {
        self.inner.tags_are_md5()
    }

    /// A streamed put is a call of kind [`Op::Put`], so what is planned for puts applies to it.
    async fn put_stream(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<(), Error> {
        self.enter(Op::Put, key).await?;
        self.inner.put_stream(key, len, body).await
    }

    /// As `put_stream`, a call of kind [`Op::Put`].
    async fn put_stream_tagged(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        self.enter(Op::Put, key).await?;
        self.inner.put_stream_tagged(key, len, body).await
    }

    /// As `put_stream`, a call of kind [`Op::Put`].
    async fn put_stream_answered(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        hot_only: bool,
    ) -> Result<Option<PutAnswer>, Error> {
        self.enter(Op::Put, key).await?;
        let answer = self
            .inner
            .put_stream_answered(key, len, body, hot_only)
            .await?;
        Ok(answer.filter(|_| !self.untagged))
    }

    /// As `put_stream`, a call of kind [`Op::Put`], the digests (and the write token they name)
    /// passed on.
    async fn put_stream_digested(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        kind: PutKind<'_>,
        digests: BodyDigests,
    ) -> Result<Option<PutAnswer>, Error> {
        self.enter(Op::Put, key).await?;
        let answer = self
            .inner
            .put_stream_digested(key, len, body, kind, digests)
            .await?;
        Ok(answer.filter(|_| !self.untagged))
    }

    /// A plain put is a call of kind [`Op::Put`], as `put_stream` is.
    async fn put_stream_replacing(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        claim: &PutClaim,
    ) -> Result<Option<PutAnswer>, Error> {
        self.enter(Op::Put, key).await?;
        let answer = self
            .inner
            .put_stream_replacing(key, len, body, claim)
            .await?;
        Ok(answer.filter(|_| !self.untagged))
    }

    /// As `put_stream`, a call of kind [`Op::Put`].
    async fn put_stream_hot_only(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<(), Error> {
        self.enter(Op::Put, key).await?;
        self.inner.put_stream_hot_only(key, len, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.enter(Op::PutIfMatch, key).await?;
        self.inner.put_if_match(key, body, etag).await
    }

    /// A streamed replacement is a call of kind [`Op::PutIfMatch`], as a replacement of the bytes
    /// whole is.
    async fn put_stream_if_match(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        etag: &str,
    ) -> Result<String, Error> {
        self.enter(Op::PutIfMatch, key).await?;
        self.inner.put_stream_if_match(key, len, body, etag).await
    }

    /// A call of kind [`Op::PutIfMatch`] with a tag and [`Op::Put`] without one, as the call it
    /// stands for, passed on with the token.
    async fn put_stream_with_token(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        if_match: Option<&str>,
        token: [u8; 16],
    ) -> Result<String, Error> {
        let op = if if_match.is_some() {
            Op::PutIfMatch
        } else {
            Op::Put
        };
        self.enter(op, key).await?;
        let call = self
            .inner
            .put_stream_with_token(key, len, body, if_match, token);
        call.await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        let asked = range.map(|range| (range.offset(), range.size()));
        self.plan().ranges.push(asked);
        self.enter(Op::Get, key).await?;
        self.inner.get(key, range).await
    }

    /// A read with its tag is a call of kind [`Op::Get`], as a read without it is, and is given
    /// by the wrapped backend's own call.
    async fn get_tagged(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<(Bytes, String), Error> {
        let asked = range.map(|range| (range.offset(), range.size()));
        self.plan().ranges.push(asked);
        self.enter(Op::Get, key).await?;
        self.inner.get_tagged(key, range).await
    }

    /// A streamed read is a call of kind [`Op::Get`], as a read of the bytes whole is, and is
    /// given by the wrapped backend's own stream.
    async fn get_stream(&self, key: &str, range: Option<ByteRange>) -> Result<ReadBody, Error> {
        let asked = range.map(|range| (range.offset(), range.size()));
        self.plan().ranges.push(asked);
        self.enter(Op::Get, key).await?;
        self.inner.get_stream(key, range).await
    }

    /// An open read is one call of kind [`Op::Get`], as a streamed read is, and is the wrapped
    /// backend's own open read, so a test can count the calls a read makes.
    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        self.enter(Op::Get, key).await?;
        self.inner.open_read(key, span).await
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        self.enter(Op::Head, key).await?;
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.enter(Op::Delete, key).await?;
        self.inner.delete(key).await
    }

    /// A stub on a tag is a call of kind [`Op::PutIfMatch`], and a create-only stub one of kind
    /// [`Op::Put`], as the writes of bytes are.
    async fn put_stub(
        &self,
        key: &str,
        stub: &Stub,
        if_match: Option<&str>,
    ) -> Result<String, Error> {
        let op = if if_match.is_some() {
            Op::PutIfMatch
        } else {
            Op::Put
        };
        self.enter(op, key).await?;
        self.inner.put_stub(key, stub, if_match).await
    }

    /// A put on a tag is a call of kind [`Op::PutIfMatch`], and a create-only one a call of kind
    /// [`Op::Put`], as the writes of bytes are.
    async fn put_stream_generation(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        condition: PutCondition<'_>,
        generation: u64,
    ) -> Result<String, Error> {
        let op = match condition {
            PutCondition::Tag(_) => Op::PutIfMatch,
            PutCondition::Absent => Op::Put,
        };
        self.enter(op, key).await?;
        let put = self
            .inner
            .put_stream_generation(key, len, body, condition, generation);
        put.await
    }

    async fn delete_if_match(&self, key: &str, etag: &str) -> Result<(), Error> {
        self.enter(Op::DeleteIfMatch, key).await?;
        self.inner.delete_if_match(key, etag).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.plan().listed.push(prefix.to_owned());
        self.enter(Op::List, prefix).await?;
        self.inner.list(prefix).await
    }

    async fn create_upload(&self, key: &str) -> Result<String, Error> {
        self.enter(Op::CreateUpload, key).await?;
        self.inner.create_upload(key).await
    }

    async fn upload_part(
        &self,
        key: &str,
        id: &str,
        number: u32,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        let sized = self.upload_part_with_len(key, id, number, None, body);
        sized.await
    }

    async fn upload_part_with_len(
        &self,
        key: &str,
        id: &str,
        number: u32,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        self.plan().lengths.push(len);
        self.enter(Op::UploadPart, key).await?;
        let inner = &self.inner;
        let upload = inner.upload_part_with_len(key, id, number, len, body);
        upload.await
    }

    async fn complete_upload(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
    ) -> Result<String, Error> {
        self.enter(Op::CompleteUpload, key).await?;
        self.inner.complete_upload(key, id, parts).await
    }

    /// A conditional completion is a call of kind [`Op::CompleteUpload`], as a completion is.
    async fn complete_upload_if_match(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
        etag: &str,
    ) -> Result<String, Error> {
        self.enter(Op::CompleteUpload, key).await?;
        let inner = &self.inner;
        inner.complete_upload_if_match(key, id, parts, etag).await
    }

    async fn abort_upload(&self, key: &str, id: &str) -> Result<(), Error> {
        self.enter(Op::AbortUpload, key).await?;
        self.inner.abort_upload(key, id).await
    }

    async fn list_uploads(
        &self,
        prefix: &str,
        after: Option<UploadsAfter<'_>>,
        max_uploads: usize,
    ) -> Result<Vec<OpenUpload>, Error> {
        self.enter(Op::ListUploads, prefix).await?;
        let listing = self.inner.list_uploads(prefix, after, max_uploads);
        listing.await
    }

    async fn list_parts(
        &self,
        key: &str,
        id: &str,
        after: Option<u32>,
        max_parts: usize,
    ) -> Result<Vec<UploadedPart>, Error> {
        self.enter(Op::ListParts, key).await?;
        let listing = self.inner.list_parts(key, id, after, max_parts);
        listing.await
    }
}
