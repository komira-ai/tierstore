//! An in-memory [`Backend`]: the executable spec of the contract, for tests.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use sha2::{Digest, Sha256};

use crate::backend::{part_page, upload_page};
use crate::{
    Backend, BodyDigests, ByteRange, Clock, Error, Listed, Meta, OpenUpload, Opened, PartBody,
    PutAnswer, PutCondition, PutKind, Span, Stub, UploadedPart, UploadsAfter, Window,
};

/// A clock a test sets by hand, for the times a [`MemoryBackend`] gives its objects. It starts
/// at zero and moves only when told to, so two tiers that share one clock agree on the time.
#[derive(Default)]
pub struct TestClock {
    now: AtomicU64,
}

impl TestClock {
    /// A clock at zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The time, in milliseconds.
    #[must_use]
    pub fn now(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    /// Sets the time, in milliseconds.
    pub fn set(&self, now: u64) {
        self.now.store(now, Ordering::SeqCst);
    }

    /// Moves the time on by `millis` milliseconds.
    pub fn advance(&self, millis: u64) {
        self.now.fetch_add(millis, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now(&self) -> u64 {
        TestClock::now(self)
    }
}

/// An object held in memory, with the time it was written, the write token it was written with,
/// if its put named one, what it stands for if it is a stub, and the generation it was written at
/// if its put named one.
struct Stored {
    body: Bytes,
    modified: u64,
    token: Option<String>,
    stub: Option<Stub>,
    generation: Option<u64>,
}

/// An object as a read finds it: its bytes, its time, its write token, its stub and its
/// generation.
type Found = (Bytes, u64, Option<String>, Option<Stub>, Option<u64>);

/// The content tag of a body: the hex of its SHA-256, or its first 32 digits where `short`.
fn tag_of(body: &Bytes, short: bool) -> String {
    let full = hex::encode(Sha256::digest(body));
    if short { full[..32].to_owned() } else { full }
}

/// The chunks of `body`, joined.
async fn collect(body: &mut PartBody<'_>) -> Result<Bytes, Error> {
    let mut whole = BytesMut::new();
    while let Some(chunk) = body.next().await {
        whole.extend_from_slice(&chunk?);
    }
    Ok(whole.freeze())
}

/// A multipart upload in progress: the key it is for, when it was started, and the parts stored
/// so far by number, each with its content tag.
struct Upload {
    key: String,
    initiated: u64,
    parts: BTreeMap<u32, Part>,
}

/// A part of an upload: its bytes, its content tag and when it was stored.
struct Part {
    bytes: Bytes,
    tag: String,
    modified: u64,
}

/// The multipart uploads in progress, by upload id.
#[derive(Default)]
struct Uploads {
    /// How many uploads were started, which numbers the next.
    started: u64,
    open: BTreeMap<String, Upload>,
}

/// A bucket held in memory. Its content tag is the hex of the SHA-256 of the body, and an
/// object's time of last write is what its [`TestClock`] said when it was put.
///
/// It does multipart uploads too, holding the parts in memory until the upload is completed or
/// aborted; the parts of an upload are not objects, and are not listed.
#[derive(Default)]
pub struct MemoryBackend {
    objects: Mutex<BTreeMap<String, Stored>>,
    uploads: Mutex<Uploads>,
    clock: Arc<TestClock>,
    short_tags: bool,
}

impl MemoryBackend {
    /// An empty bucket with a clock of its own, which stays at zero unless it is read with
    /// [`MemoryBackend::clock`] and moved.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty bucket that stamps its objects with the time of `clock`.
    #[must_use]
    pub fn with_clock(clock: Arc<TestClock>) -> Self {
        Self {
            objects: Mutex::new(BTreeMap::new()),
            uploads: Mutex::default(),
            clock,
            short_tags: false,
        }
    }

    /// This bucket with content tags of 32 hex digits, the shape of the ETag of an S3 object put
    /// in one piece, so that a test can have two tiers whose tags are comparable. The tag is still
    /// a function of the bytes, which an MD5 is not here: [`Backend::tags_are_md5`] says `false`,
    /// as an S3 Express One Zone directory bucket's does.
    #[must_use]
    pub fn with_short_tags(mut self) -> Self {
        self.short_tags = true;
        self
    }

    /// The clock that stamps the objects.
    #[must_use]
    pub fn clock(&self) -> Arc<TestClock> {
        Arc::clone(&self.clock)
    }

    fn objects(&self) -> MutexGuard<'_, BTreeMap<String, Stored>> {
        // No method panics while holding the lock, so a poisoned map is still whole.
        self.objects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn object(&self, key: &str) -> Result<(Bytes, u64), Error> {
        let (body, modified, ..) = self.named_object(key)?;
        Ok((body, modified))
    }

    /// The object of `key` with the write token it was written with, its stub and its generation.
    fn named_object(&self, key: &str) -> Result<Found, Error> {
        let found = self.objects().get(key).map(|stored| {
            let (body, token) = (stored.body.clone(), stored.token.clone());
            let (stub, generation) = (stored.stub.clone(), stored.generation);
            (body, stored.modified, token, stub, generation)
        });
        found.ok_or_else(|| Error::NotFound(key.to_owned()))
    }

    /// Creates the object if the key has none.
    fn create(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.create_named(key, body, None)
    }

    /// Creates the object if the key has none, with the write token `token`.
    fn create_named(&self, key: &str, body: Bytes, token: Option<String>) -> Result<(), Error> {
        let modified = self.clock.now();
        let mut objects = self.objects();
        if objects.contains_key(key) {
            return Err(Error::AlreadyExists(key.to_owned()));
        }
        let stored = Stored {
            body,
            modified,
            token,
            stub: None,
            generation: None,
        };
        objects.insert(key.to_owned(), stored);
        Ok(())
    }

    /// Stores the object at `key`, whatever the key holds, with the write token `token`.
    fn store_named(&self, key: &str, body: Bytes, token: Option<String>) {
        let modified = self.clock.now();
        let stored = Stored {
            body,
            modified,
            token,
            stub: None,
            generation: None,
        };
        self.objects().insert(key.to_owned(), stored);
    }

    /// Replaces the object if it has the tag `etag`, and gives the new tag.
    fn replace(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.replace_named(key, body, etag, None)
    }

    /// [`MemoryBackend::replace`], the new object kept with the write token `token`.
    fn replace_named(
        &self,
        key: &str,
        body: Bytes,
        etag: &str,
        token: Option<String>,
    ) -> Result<String, Error> {
        let modified = self.clock.now();
        let mut objects = self.objects();
        let current = objects
            .get(key)
            .ok_or_else(|| Error::NotFound(key.to_owned()))?;
        if tag_of(&current.body, self.short_tags) != etag {
            return Err(Error::PreconditionFailed(key.to_owned()));
        }
        let tag = tag_of(&body, self.short_tags);
        let stored = Stored {
            body,
            modified,
            token,
            stub: None,
            generation: None,
        };
        objects.insert(key.to_owned(), stored);
        Ok(tag)
    }

    fn uploads(&self) -> MutexGuard<'_, Uploads> {
        // No method panics while holding the lock, so a poisoned map is still whole.
        self.uploads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The bytes of the parts named, joined in the order given, of the upload `id` of `key`.
    fn joined_parts(&self, key: &str, id: &str, parts: &[(u32, String)]) -> Result<Bytes, Error> {
        let uploads = self.uploads();
        let upload = uploads.open.get(id).filter(|up| up.key == key);
        let upload = upload.ok_or_else(|| Error::NotFound(id.to_owned()))?;
        let mut whole = BytesMut::new();
        for (number, tag) in parts {
            let named = upload.parts.get(number).filter(|held| held.tag == *tag);
            let Some(part) = named else {
                return Err(Error::InvalidPart(format!("part {number}")));
            };
            whole.extend_from_slice(&part.bytes);
        }
        Ok(whole.freeze())
    }

    /// Whether the upload `id` is open and is for `key`.
    fn check_upload(&self, key: &str, id: &str) -> Result<(), Error> {
        let uploads = self.uploads();
        let found = uploads.open.get(id);
        let known = found.is_some_and(|upload| upload.key == key);
        if known {
            Ok(())
        } else {
            Err(Error::NotFound(id.to_owned()))
        }
    }
}

#[async_trait]
impl Backend for MemoryBackend {
    /// Short tags have the form of an MD5 and are not one.
    fn tags_are_md5(&self) -> bool {
        !self.short_tags
    }

    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.create(key, body)
    }

    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        let tag = tag_of(&body, self.short_tags);
        self.create(key, body)?;
        Ok(tag)
    }

    /// The tag of the answer is the tag of the bytes written, which is what a HEAD gives.
    async fn put_stream_answered(
        &self,
        key: &str,
        _len: Option<u64>,
        mut body: PartBody<'_>,
        _hot_only: bool,
    ) -> Result<Option<PutAnswer>, Error> {
        let whole = collect(&mut body).await?;
        let tag = self.put_tagged(key, whole).await?;
        Ok(Some(PutAnswer {
            tag,
            modified: None,
        }))
    }

    /// The write token is kept with the object and given back by a HEAD.
    fn keeps_write_tokens(&self) -> bool {
        true
    }

    /// The tag is compared and the object removed under one lock of the map.
    fn deletes_conditionally(&self) -> bool {
        true
    }

    /// Collected whole, with the write token the digests name kept with the object: a creation
    /// ([`PutKind::Creates`], [`PutKind::CreatesHotOnly`]) as [`Backend::put_stream_answered`] of
    /// this backend makes it, and a plain put ([`PutKind::Replaces`]) as S3's PUT with no
    /// condition, which replaces whatever the key holds (the claim is not used). Both answer the
    /// tag a HEAD gives. [`Backend::put_stream_replacing`] of this backend keeps the provided
    /// create-only implementation.
    async fn put_stream_digested(
        &self,
        key: &str,
        _len: Option<u64>,
        mut body: PartBody<'_>,
        kind: PutKind<'_>,
        digests: BodyDigests,
    ) -> Result<Option<PutAnswer>, Error> {
        let whole = collect(&mut body).await?;
        let tag = tag_of(&whole, self.short_tags);
        let token = digests.write_token.map(hex::encode);
        match kind {
            PutKind::Creates | PutKind::CreatesHotOnly => self.create_named(key, whole, token)?,
            PutKind::Replaces(_) => self.store_named(key, whole, token),
        }
        Ok(Some(PutAnswer {
            tag,
            modified: None,
        }))
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.replace(key, body, etag)
    }

    /// Collects the chunks, then replaces as [`Backend::put_if_match`] does: a body that fails
    /// replaces nothing.
    async fn put_stream_if_match(
        &self,
        key: &str,
        _len: Option<u64>,
        mut body: PartBody<'_>,
        etag: &str,
    ) -> Result<String, Error> {
        let whole = collect(&mut body).await?;
        self.replace(key, whole, etag)
    }

    /// Collects the chunks, then creates as [`Backend::put_tagged`] does or replaces as
    /// [`Backend::put_if_match`] does, the object kept with the token.
    async fn put_stream_with_token(
        &self,
        key: &str,
        _len: Option<u64>,
        mut body: PartBody<'_>,
        if_match: Option<&str>,
        token: [u8; 16],
    ) -> Result<String, Error> {
        let whole = collect(&mut body).await?;
        let token = Some(hex::encode(token));
        match if_match {
            Some(etag) => self.replace_named(key, whole, etag, token),
            None => {
                let tag = tag_of(&whole, self.short_tags);
                self.create_named(key, whole, token)?;
                Ok(tag)
            }
        }
    }

    /// The stub is an object of no bytes kept with what it stands for, made create-only or in
    /// place of the object with the tag `if_match`, under one lock of the map.
    async fn put_stub(
        &self,
        key: &str,
        stub: &Stub,
        if_match: Option<&str>,
    ) -> Result<String, Error> {
        let modified = self.clock.now();
        let mut objects = self.objects();
        match (objects.get(key), if_match) {
            (Some(_), None) => return Err(Error::AlreadyExists(key.to_owned())),
            (None, Some(_)) => return Err(Error::NotFound(key.to_owned())),
            (Some(current), Some(etag)) if tag_of(&current.body, self.short_tags) != etag => {
                return Err(Error::PreconditionFailed(key.to_owned()));
            }
            _ => {}
        }
        let body = Bytes::new();
        let tag = tag_of(&body, self.short_tags);
        let stored = Stored {
            body,
            modified,
            token: None,
            stub: Some(stub.clone()),
            generation: None,
        };
        objects.insert(key.to_owned(), stored);
        Ok(tag)
    }

    /// Collects the chunks, then creates or replaces under `condition` as
    /// [`Backend::put_tagged`] and [`Backend::put_if_match`] do, the object kept with the
    /// generation, under one lock of the map. Any other write of the key leaves it without one.
    async fn put_stream_generation(
        &self,
        key: &str,
        _len: Option<u64>,
        mut body: PartBody<'_>,
        condition: PutCondition<'_>,
        generation: u64,
    ) -> Result<String, Error> {
        let whole = collect(&mut body).await?;
        let modified = self.clock.now();
        let tag = tag_of(&whole, self.short_tags);
        let mut objects = self.objects();
        match (objects.get(key), condition) {
            (Some(_), PutCondition::Absent) => return Err(Error::AlreadyExists(key.to_owned())),
            (None, PutCondition::Tag(_)) => return Err(Error::NotFound(key.to_owned())),
            (Some(current), PutCondition::Tag(etag))
                if tag_of(&current.body, self.short_tags) != etag =>
            {
                return Err(Error::PreconditionFailed(key.to_owned()));
            }
            _ => {}
        }
        let stored = Stored {
            body: whole,
            modified,
            token: None,
            stub: None,
            generation: Some(generation),
        };
        objects.insert(key.to_owned(), stored);
        Ok(tag)
    }

    async fn delete_if_match(&self, key: &str, etag: &str) -> Result<(), Error> {
        let mut objects = self.objects();
        let current = objects
            .get(key)
            .ok_or_else(|| Error::NotFound(key.to_owned()))?;
        if tag_of(&current.body, self.short_tags) != etag {
            return Err(Error::PreconditionFailed(key.to_owned()));
        }
        objects.remove(key);
        Ok(())
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        let (body, _) = self.object(key)?;
        match range {
            Some(range) => range.slice(&body),
            None => Ok(body),
        }
    }

    async fn get_tagged(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<(Bytes, String), Error> {
        let (body, _) = self.object(key)?;
        let tag = tag_of(&body, self.short_tags);
        let read = match range {
            Some(range) => range.slice(&body)?,
            None => body,
        };
        Ok((read, tag))
    }

    /// The meta and the bytes of one object, read under one look at the key.
    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        let (body, modified, write_token, stub, generation) = self.named_object(key)?;
        let meta = Meta {
            size: body.len() as u64,
            tag: tag_of(&body, self.short_tags),
            modified,
            write_token,
            stub,
            generation,
        };
        let window = Window::of(span, meta.size);
        let read = window.slice(&body);
        let body = futures::stream::once(std::future::ready(Ok(read))).boxed();
        Ok(Opened { meta, window, body })
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        let (body, modified, write_token, stub, generation) = self.named_object(key)?;
        Ok(Meta {
            size: body.len() as u64,
            tag: tag_of(&body, self.short_tags),
            modified,
            write_token,
            stub,
            generation,
        })
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.objects().remove(key);
        Ok(())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        let objects = self.objects();
        let listed: Vec<Listed> = objects
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, stored)| Listed {
                key: key.clone(),
                size: stored.body.len() as u64,
                modified: stored.modified,
                tag: tag_of(&stored.body, self.short_tags),
            })
            .collect();
        Ok(listed)
    }

    async fn create_upload(&self, key: &str) -> Result<String, Error> {
        let mut uploads = self.uploads();
        uploads.started += 1;
        let id = format!("upload-{}", uploads.started);
        let upload = Upload {
            key: key.to_owned(),
            initiated: self.clock.now(),
            parts: BTreeMap::new(),
        };
        uploads.open.insert(id.clone(), upload);
        Ok(id)
    }

    async fn upload_part(
        &self,
        key: &str,
        id: &str,
        number: u32,
        mut body: PartBody<'_>,
    ) -> Result<String, Error> {
        self.check_upload(key, id)?;
        let part = collect(&mut body).await?;
        let tag = tag_of(&part, self.short_tags);
        let modified = self.clock.now();
        let mut uploads = self.uploads();
        let upload = uploads.open.get_mut(id).filter(|up| up.key == key);
        let upload = upload.ok_or_else(|| Error::NotFound(id.to_owned()))?;
        let stored = Part {
            bytes: part,
            tag: tag.clone(),
            modified,
        };
        upload.parts.insert(number, stored);
        Ok(tag)
    }

    async fn complete_upload(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
    ) -> Result<String, Error> {
        let object = self.joined_parts(key, id, parts)?;
        let tag = tag_of(&object, self.short_tags);
        self.put(key, object).await?;
        self.uploads().open.remove(id);
        Ok(tag)
    }

    async fn complete_upload_if_match(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
        etag: &str,
    ) -> Result<String, Error> {
        let object = self.joined_parts(key, id, parts)?;
        let tag = self.replace(key, object, etag)?;
        self.uploads().open.remove(id);
        Ok(tag)
    }

    async fn abort_upload(&self, key: &str, id: &str) -> Result<(), Error> {
        self.check_upload(key, id)?;
        self.uploads().open.remove(id);
        Ok(())
    }

    async fn list_uploads(
        &self,
        prefix: &str,
        after: Option<UploadsAfter<'_>>,
        max_uploads: usize,
    ) -> Result<Vec<OpenUpload>, Error> {
        let uploads = self.uploads();
        let open = uploads.open.iter().map(|(id, upload)| OpenUpload {
            key: upload.key.clone(),
            id: id.clone(),
            initiated: upload.initiated,
        });
        Ok(upload_page(open, prefix, after, max_uploads))
    }

    async fn list_parts(
        &self,
        key: &str,
        id: &str,
        after: Option<u32>,
        max_parts: usize,
    ) -> Result<Vec<UploadedPart>, Error> {
        let uploads = self.uploads();
        let upload = uploads.open.get(id).filter(|up| up.key == key);
        let upload = upload.ok_or_else(|| Error::NotFound(id.to_owned()))?;
        let stored = upload.parts.iter().map(|(number, part)| UploadedPart {
            number: *number,
            tag: part.tag.clone(),
            size: part.bytes.len() as u64,
            modified: part.modified,
        });
        Ok(part_page(stored, after, max_parts))
    }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
