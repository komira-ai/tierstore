//! The sending of `tierstore tree put` (`docs/design/trees-for-users.md`, sections 3.3 to 3.5 and
//! 5.1): the tree a first read of the folder made ([`tree_from_folder`](crate::tree_from_folder))
//! is written to the store of the node.
//!
//! 1. **Is the tree there already?** A HEAD of the manifest, `<folder>l2/<id>`, and a listing of
//!    the tree's roots, `<folder>roots/<id>/`. A manifest of a tree that has no root, a root
//!    `never` or a root not yet past means a whole tree (the manifest is written after every
//!    object it names): the put goes to step 4. A manifest of an expired tree proves nothing, and
//!    the put goes on with step 2.
//! 2. **Send what is missing.** Each pack and whole file, at most [`AT_ONCE`] at a time: a HEAD of
//!    its key; there with the right length, it is skipped; absent, the folder's files are read
//!    again and sent create-only, naming the object's SHA-256. The bytes are hashed as they are
//!    read, and the last piece of a file is given only once the file has hashed to what the first
//!    read found: a file that changed ends the body with an error, so nothing is stored under a
//!    name its bytes do not have, and the put fails naming the file. An object of another length
//!    at the key (a cut object) is deleted and written again, once.
//! 3. **The list, then the manifest**, `<folder>l/<id>` and `<folder>l2/<id>`, create-only.
//! 4. **The root**, `<folder>roots/<id>/<expiry>`, an empty object written create-only: `never`
//!    without a time to live, else the time now plus it, in milliseconds, in 20 digits.
//!
//! A create-only write answered 412 is followed by a HEAD: the right length is the same bytes,
//! written by someone else. An answer 409 (a conditional write of the key in flight), 5xx, or a
//! request that failed in transport is tried again after a wait that doubles from 100 ms to at
//! most 5 s, while the key's first failure is less than [`BUDGET`] ago on the put's clock; any
//! other answer fails the put, naming the key.
//!
//! **The lock** ([`tree_lock`](super::tree_lock)). The verb takes the put's lock before step 1 and
//! holds it to the end. A put whose lock has lapsed when it is about to write the list, the
//! manifest or the root takes the lock again and goes back to step 2, with no trust in a manifest:
//! it looks at every object again and sends what is missing, so a manifest is written only under a
//! lock that has counted all the time since its objects were last looked at.
//!
//! The requests of a collection and of a delete are a [`Sender`]'s too: the same tries, through
//! the same [`TreeStore`].

use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use objstore_s3::s3::S3Store;
use objstore_s3::{
    BodyStream, ByteRange, KeyError, KeyPrefix, ListPage, ListToken, ObjectKey, ObjectStore as _,
    ObjectStoreError, PageSize,
};
use sha2::{Digest as _, Sha256};

use super::tree_lock::Holder;
use crate::{Clock, ContentAddressed, FolderTree, PlannedFile, PlannedObject, Sleeper, TreeDigest};

/// The most packs and whole files sent at once.
pub(super) const AT_ONCE: usize = 16;

/// How long the requests of one key are tried again from its first failure.
pub(super) const BUDGET: Duration = Duration::from_secs(60);

/// The wait before the first try again of a key; each wait after it is twice the one before.
const FIRST_WAIT: Duration = Duration::from_millis(100);

/// The longest wait between two tries of a key.
const LONGEST_WAIT: Duration = Duration::from_secs(5);

/// The most bytes of a file held at once while it is sent.
const READ_BYTES: usize = 1 << 20;

/// The name of the root that keeps a tree until it is deleted.
const NEVER: &str = "never";

/// What a put, a collection and a delete ask of the store: the S3 front of the node
/// ([`S3Store`]), or a store of a test.
#[async_trait]
pub(super) trait TreeStore: Send + Sync {
    /// The length of the object at `key`, or `None` when there is none: a HEAD.
    async fn length(&self, key: &ObjectKey) -> Result<Option<u64>, ObjectStoreError>;

    /// Writes the `len` bytes of `body`, whose SHA-256 is `sha256`, at `key` if it has no object
    /// (`If-None-Match: *`): [`ObjectStoreError::AlreadyExists`] if it has one.
    async fn create(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        sha256: [u8; 32],
    ) -> Result<(), ObjectStoreError>;

    /// Deletes the object at `key`.
    async fn remove(&self, key: &ObjectKey) -> Result<(), ObjectStoreError>;

    /// One page of the keys under `prefix`, from where `after` says.
    async fn page(
        &self,
        prefix: &KeyPrefix,
        after: Option<&ListToken>,
    ) -> Result<ListPage, ObjectStoreError>;

    /// The bytes of the object at `key`, or `None` when there is none.
    async fn read(&self, key: &ObjectKey) -> Result<Option<Bytes>, ObjectStoreError>;
}

#[async_trait]
impl TreeStore for S3Store {
    async fn length(&self, key: &ObjectKey) -> Result<Option<u64>, ObjectStoreError> {
        self.len(key).await
    }

    async fn create(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        sha256: [u8; 32],
    ) -> Result<(), ObjectStoreError> {
        self.put_stream_new_sha256(key, len, body, &sha256)
            .await
            .map(drop)
    }

    async fn remove(&self, key: &ObjectKey) -> Result<(), ObjectStoreError> {
        self.delete(key).await
    }

    async fn page(
        &self,
        prefix: &KeyPrefix,
        after: Option<&ListToken>,
    ) -> Result<ListPage, ObjectStoreError> {
        self.list(prefix, after, PageSize::MAX).await
    }

    async fn read(&self, key: &ObjectKey) -> Result<Option<Bytes>, ObjectStoreError> {
        let Some(len) = self.len(key).await? else {
            return Ok(None);
        };
        match ByteRange::new(0, len) {
            Some(range) => self.get_range(key, range).await.map(Some),
            None => Ok(Some(Bytes::new())),
        }
    }
}

/// Why a put failed. Each names the file or the key it is about.
#[derive(Debug, thiserror::Error)]
pub(super) enum PutError {
    /// A file whose bytes, on the second read, are not those the first read hashed.
    #[error("{}: changed while it was being put; put the folder again", .path.display())]
    Changed {
        /// The file on disk.
        path: PathBuf,
    },
    /// A file that could not be read again.
    #[error("{}: cannot read: {source}", .path.display())]
    Read {
        /// The file on disk.
        path: PathBuf,
        /// The error of the read.
        source: io::Error,
    },
    /// A key the store's client refuses.
    #[error("{key:?} is not a key: {source}")]
    Key {
        /// The key.
        key: String,
        /// Why it is refused.
        source: KeyError,
    },
    /// An answer that is not tried again.
    #[error("{key}: {source}")]
    Store {
        /// The key, or the prefix listed.
        key: String,
        /// The answer.
        source: ObjectStoreError,
    },
    /// An answer tried again until the budget was spent.
    #[error("{key}: {source}, and so for {secs} s of tries")]
    GaveUp {
        /// The key, or the prefix listed.
        key: String,
        /// The last answer.
        source: ObjectStoreError,
        /// The budget, in seconds.
        secs: u64,
    },
    /// An object of another length at the key, again after it was deleted.
    #[error("{key}: the object there is {found} bytes after it was deleted, not {expected}")]
    Length {
        /// The key.
        key: String,
        /// Its length in the store.
        found: u64,
        /// The length the put writes.
        expected: u64,
    },
    /// The system's random source, which names a lock, failed.
    #[error("the system's random source failed")]
    Random,
}

/// Until when a put keeps its tree: the name of its root. The mount provider names the roots it
/// writes with it (`provider/roots.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Expiry {
    /// Until it is deleted: the root `never`.
    Never,
    /// Until this time, in milliseconds since the Unix epoch.
    At(u64),
}

impl Expiry {
    /// The name of the root: `never`, or the time in 20 digits.
    pub(in crate::server) fn name(self) -> String {
        match self {
            Self::Never => NEVER.to_owned(),
            Self::At(millis) => format!("{millis:020}"),
        }
    }
}

/// What a put did: the objects it wrote (packs, whole files, the list and the manifest; the root is
/// not counted) and their bytes, and the root it wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Done {
    /// The bytes of the objects written.
    pub bytes: u64,
    /// The objects written.
    pub objects: u64,
    /// The root written.
    pub expiry: Expiry,
}

/// Whether `error` is an answer to try again: 409, a 5xx, or a request that failed in transport.
pub(super) fn again(error: &ObjectStoreError) -> bool {
    match error {
        ObjectStoreError::Service { status, .. } => *status == 409 || *status >= 500,
        ObjectStoreError::Transport(_) => true,
        _ => false,
    }
}

/// The expiry a root's name says, `never` as the largest time; `None` for a name that is neither
/// `never` nor 20 digits.
pub(in crate::server) fn root_expiry(name: &str) -> Option<u64> {
    if name == NEVER {
        return Some(u64::MAX);
    }
    if name.len() != 20 || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse().ok()
}

/// The key `text`.
pub(super) fn key_of(text: &str) -> Result<ObjectKey, PutError> {
    ObjectKey::new(text).map_err(|source| PutError::Key {
        key: text.to_owned(),
        source,
    })
}

/// The tries of the requests of one key.
struct Tries<'a> {
    clock: &'a dyn Clock,
    sleeper: &'a dyn Sleeper,
    key: &'a str,
    /// The time of the first failure, once there was one.
    first: Option<u64>,
    /// The next wait.
    wait: Duration,
}

impl<'a> Tries<'a> {
    fn new(sender: &Sender<'a>, key: &'a str) -> Self {
        Self {
            clock: sender.clock,
            sleeper: sender.sleeper,
            key,
            first: None,
            wait: FIRST_WAIT,
        }
    }

    /// Waits before the next try after `error`, or gives the error the put fails with: `error`
    /// is not one to try again, or the budget is spent.
    async fn failed(&mut self, error: ObjectStoreError) -> Result<(), PutError> {
        let key = self.key.to_owned();
        if !again(&error) {
            return Err(PutError::Store { key, source: error });
        }
        let now = self.clock.now();
        let first = *self.first.get_or_insert(now);
        let spent = Duration::from_millis(now.saturating_sub(first));
        let left = BUDGET.saturating_sub(spent);
        if left.is_zero() {
            let secs = BUDGET.as_secs();
            return Err(PutError::GaveUp {
                key,
                source: error,
                secs,
            });
        }
        self.sleeper.sleep(self.wait.min(left)).await;
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
        Ok(())
    }
}

/// Where the bytes written at a key come from.
enum Source<'t> {
    /// The files of an object, read again from the folder `root`.
    Files {
        root: &'t Path,
        object: &'t PlannedObject,
    },
    /// Bytes held: the list, the manifest, or the empty root.
    Held(Bytes),
}

/// The fault that ended a body read from the folder, kept for the put to give.
type Fault = Arc<Mutex<Option<PutError>>>;

impl Source<'_> {
    /// The body to send, and where a fault of the folder that ends it is kept.
    fn body(&self) -> (BodyStream, Fault) {
        let fault: Fault = Arc::default();
        let body: BodyStream = match self {
            Self::Held(bytes) => stream::iter([Ok(bytes.clone())]).boxed(),
            Self::Files { root, object } => {
                let reading = Reading {
                    root: root.to_path_buf(),
                    files: object.files.clone(),
                    sha256: object.sha256,
                    at: 0,
                    open: None,
                    whole: Sha256::new(),
                    buffer: vec![0; READ_BYTES],
                    fault: Arc::clone(&fault),
                    ended: false,
                };
                stream::unfold(reading, |mut reading| async move {
                    let piece = reading.next_piece()?;
                    Some((piece, reading))
                })
                .boxed()
            }
        };
        (body, fault)
    }
}

/// A file of an object being read.
struct Open {
    file: File,
    disk: PathBuf,
    /// Its bytes not yet read.
    left: u64,
    sha256: Sha256,
}

/// The bytes of an object read again from the folder, checked as they are read.
struct Reading {
    root: PathBuf,
    files: Vec<PlannedFile>,
    /// The SHA-256 of the whole object.
    sha256: TreeDigest,
    /// The file being read, or the next to open.
    at: usize,
    open: Option<Open>,
    whole: Sha256,
    buffer: Vec<u8>,
    fault: Fault,
    /// Whether the body has given its error.
    ended: bool,
}

/// Reads from `file` until `buffer` is full or the file ends: how many bytes it read.
fn fill(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buffer.len() {
        match file.read(&mut buffer[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

/// The SHA-256 a hasher has taken.
fn digest(hasher: Sha256) -> TreeDigest {
    TreeDigest::from_bytes(hasher.finalize().into())
}

impl Reading {
    /// The next piece of the body, nothing at its end, or the body's error once, after a fault
    /// of the folder that is kept for the put.
    fn next_piece(&mut self) -> Option<Result<Bytes, ObjectStoreError>> {
        if self.ended {
            return None;
        }
        match self.piece() {
            Ok(piece) => piece.map(Ok),
            Err(fault) => {
                let said = fault.to_string();
                *self.fault.lock().unwrap_or_else(PoisonError::into_inner) = Some(fault);
                self.ended = true;
                Some(Err(ObjectStoreError::Body(said)))
            }
        }
    }

    /// The next piece, or `None` after the last. The last piece of a file is given only once the
    /// file has its size and its SHA-256, and the last of the object once the object has its.
    fn piece(&mut self) -> Result<Option<Bytes>, PutError> {
        let mut open = match self.open.take() {
            Some(open) => open,
            None => {
                let Some(next) = self.files.get(self.at) else {
                    return Ok(None);
                };
                let disk = self.root.join(&next.path);
                let file = File::open(&disk).map_err(|source| PutError::Read {
                    path: disk.clone(),
                    source,
                })?;
                Open {
                    file,
                    disk,
                    left: next.size,
                    sha256: Sha256::new(),
                }
            }
        };
        let want = usize::try_from(open.left)
            .unwrap_or(usize::MAX)
            .min(self.buffer.len());
        let got =
            fill(&mut open.file, &mut self.buffer[..want]).map_err(|source| PutError::Read {
                path: open.disk.clone(),
                source,
            })?;
        if got < want {
            return Err(PutError::Changed { path: open.disk });
        }
        let piece = Bytes::copy_from_slice(&self.buffer[..got]);
        open.sha256.update(&piece);
        self.whole.update(&piece);
        open.left -= got as u64;
        if open.left > 0 {
            self.open = Some(open);
            return Ok(Some(piece));
        }
        // The file's last piece: is there more of the file, and is it the file first read?
        let mut more = [0u8; 1];
        let extra = fill(&mut open.file, &mut more).map_err(|source| PutError::Read {
            path: open.disk.clone(),
            source,
        })?;
        let expected = self.files.get(self.at).map(|file| file.sha256);
        if extra > 0 || expected != Some(digest(open.sha256)) {
            return Err(PutError::Changed { path: open.disk });
        }
        self.at += 1;
        if self.at == self.files.len() && digest(self.whole.clone()) != self.sha256 {
            return Err(PutError::Changed { path: open.disk });
        }
        Ok(Some(piece))
    }
}

/// One write: the key, the bytes and where they come from, and whether the key is looked at
/// before it is written (a pack or a whole file) or only after a 412 (the list, the manifest and
/// the root).
struct Write<'t> {
    key: String,
    size: u64,
    sha256: [u8; 32],
    source: Source<'t>,
    look_first: bool,
}

/// What the put has written so far.
#[derive(Default)]
struct Written {
    bytes: AtomicU64,
    objects: AtomicU64,
}

impl Written {
    fn add(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.objects.fetch_add(1, Ordering::Relaxed);
    }
}

/// The requests of a put, a collection or a delete to a store, by a clock and a sleeper; a put's
/// held under its lock when it has one.
#[derive(Clone, Copy)]
pub(super) struct Sender<'a> {
    /// The store.
    pub store: &'a dyn TreeStore,
    /// The clock of the tries and of the root's time.
    pub clock: &'a dyn Clock,
    /// The waits between tries.
    pub sleeper: &'a dyn Sleeper,
    /// The private folder of the store, whose keys the tree names.
    pub folder: &'a ContentAddressed,
    /// The put's lock, which it holds while it runs; none for a put the caller keeps from a
    /// collection by other means, and for the requests of a lock itself.
    pub lock: Option<&'a Holder<'a>>,
}

impl Sender<'_> {
    /// Puts `tree`, made of the folder `root`, with the time to live `ttl` (none: kept until it
    /// is deleted).
    ///
    /// # Errors
    /// The first key whose write failed, or the first file that changed or cannot be read; no
    /// manifest is written then, unless it was there before.
    pub(super) async fn put(
        &self,
        root: &Path,
        tree: &FolderTree,
        ttl: Option<Duration>,
    ) -> Result<Done, PutError> {
        let id = tree.id.to_string();
        let manifest = self.folder.cell_index_key(&tree.id);
        let list = self.folder.object_key(&id);
        let written = Written::default();
        // Only the first pass trusts a manifest of a tree in use: a pass after the lock lapsed
        // looks at every object.
        let mut trust = true;
        let expiry = 'pass: loop {
            let whole = trust && self.whole(&manifest, &id).await?;
            trust = false;
            if !whole {
                self.send(root, tree, &written).await?;
                for (key, bytes) in [(&list, &tree.list), (&manifest, &tree.manifest)] {
                    if self.lapsed().await? {
                        continue 'pass;
                    }
                    let size = bytes.len() as u64;
                    let write = Write {
                        key: key.clone(),
                        size,
                        sha256: *TreeDigest::of(bytes).as_bytes(),
                        source: Source::Held(Bytes::copy_from_slice(bytes)),
                        look_first: false,
                    };
                    if self.write(write).await? {
                        written.add(size);
                    }
                }
            }
            if self.lapsed().await? {
                continue 'pass;
            }
            let expiry = match ttl {
                None => Expiry::Never,
                Some(ttl) => {
                    let millis = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
                    Expiry::At(self.clock.now().saturating_add(millis))
                }
            };
            let root_key = format!("{}roots/{id}/{}", self.folder.prefix(), expiry.name());
            self.create_empty(&root_key).await?;
            break expiry;
        };
        Ok(Done {
            bytes: written.bytes.load(Ordering::Relaxed),
            objects: written.objects.load(Ordering::Relaxed),
            expiry,
        })
    }

    /// Sends each pack and whole file of `tree`, made of the folder `root`, that the store does not
    /// hold with its length, at most [`AT_ONCE`] at a time, counting what it writes in `written`.
    async fn send(
        &self,
        root: &Path,
        tree: &FolderTree,
        written: &Written,
    ) -> Result<(), PutError> {
        stream::iter(tree.objects.iter().map(Ok::<_, PutError>))
            .try_for_each_concurrent(AT_ONCE, |object| async move {
                let write = Write {
                    key: object.key.clone(),
                    size: object.size,
                    sha256: *object.sha256.as_bytes(),
                    source: Source::Files { root, object },
                    look_first: true,
                };
                if self.write(write).await? {
                    written.add(object.size);
                }
                Ok(())
            })
            .await
    }

    /// Whether the put's lock had lapsed: then it has taken it again.
    ///
    /// # Errors
    /// The lock could not be taken again.
    async fn lapsed(&self) -> Result<bool, PutError> {
        match self.lock {
            Some(lock) if lock.lapsed() => lock.acquire().await.map(|_| true),
            _ => Ok(false),
        }
    }

    /// Writes the empty object `key` create-only: written, or there already.
    ///
    /// # Errors
    /// The write failed, or the object there is not empty.
    pub(super) async fn create_empty(&self, key: &str) -> Result<(), PutError> {
        let write = Write {
            key: key.to_owned(),
            size: 0,
            sha256: *TreeDigest::of(&[]).as_bytes(),
            source: Source::Held(Bytes::new()),
            look_first: false,
        };
        self.write(write).await.map(drop)
    }

    /// Deletes the object at `key`, tried again as a write is; an absent key is deleted.
    ///
    /// # Errors
    /// The delete failed.
    pub(super) async fn remove(&self, key: &str) -> Result<(), PutError> {
        let object = key_of(key)?;
        let mut tries = Tries::new(self, key);
        loop {
            match self.store.remove(&object).await {
                Ok(()) => return Ok(()),
                Err(error) => tries.failed(error).await?,
            }
        }
    }

    /// The bytes of the object at `key`, or `None` when there is none, tried again as a write is.
    ///
    /// # Errors
    /// The read failed.
    pub(super) async fn read(&self, key: &str) -> Result<Option<Bytes>, PutError> {
        let object = key_of(key)?;
        let mut tries = Tries::new(self, key);
        loop {
            match self.store.read(&object).await {
                Ok(found) => return Ok(found),
                Err(error) => tries.failed(error).await?,
            }
        }
    }

    /// Whether the tree `id`, whose manifest is at `manifest`, is whole in the store: its
    /// manifest is there and it has not expired (no root, a root `never`, or one not yet past).
    async fn whole(&self, manifest: &str, id: &str) -> Result<bool, PutError> {
        if self.look(manifest).await?.is_none() {
            return Ok(false);
        }
        let prefix = format!("{}roots/{id}/", self.folder.prefix());
        let names = self.names(&prefix).await?;
        let now = self.clock.now();
        let roots: Vec<u64> = names
            .iter()
            .filter_map(|name| root_expiry(name.strip_prefix(&prefix)?))
            .collect();
        Ok(roots.is_empty() || roots.iter().any(|&expiry| expiry >= now))
    }

    /// The length of the object at `key`, or `None` when there is none, tried again as a write is.
    ///
    /// # Errors
    /// The HEAD failed.
    pub(super) async fn look(&self, key: &str) -> Result<Option<u64>, PutError> {
        let object = key_of(key)?;
        let mut tries = Tries::new(self, key);
        loop {
            match self.store.length(&object).await {
                Ok(found) => return Ok(found),
                Err(error) => tries.failed(error).await?,
            }
        }
    }

    /// Every key under `prefix`, every page read, each page tried again as a write is.
    ///
    /// # Errors
    /// A page could not be read.
    pub(super) async fn names(&self, prefix: &str) -> Result<Vec<String>, PutError> {
        let under = KeyPrefix::new(prefix).map_err(|source| PutError::Key {
            key: prefix.to_owned(),
            source,
        })?;
        let mut names = Vec::new();
        let mut after: Option<ListToken> = None;
        let mut tries = Tries::new(self, prefix);
        loop {
            match self.store.page(&under, after.as_ref()).await {
                Ok(page) => {
                    names.extend(
                        page.objects
                            .into_iter()
                            .map(|info| info.key.as_str().to_owned()),
                    );
                    match page.next {
                        Some(next) => after = Some(next),
                        None => return Ok(names),
                    }
                }
                Err(error) => tries.failed(error).await?,
            }
        }
    }

    /// Writes `write`: whether this put wrote it (`false` when the key held its bytes already).
    async fn write(&self, write: Write<'_>) -> Result<bool, PutError> {
        let key = key_of(&write.key)?;
        let mut tries = Tries::new(self, &write.key);
        let mut look = write.look_first;
        let mut deleted = false;
        loop {
            if look {
                match self.store.length(&key).await {
                    Ok(Some(found)) if found == write.size => return Ok(false),
                    Ok(Some(found)) if deleted => {
                        return Err(PutError::Length {
                            key: write.key.clone(),
                            found,
                            expected: write.size,
                        });
                    }
                    Ok(Some(_)) => match self.store.remove(&key).await {
                        Ok(()) => deleted = true,
                        Err(error) => {
                            tries.failed(error).await?;
                            continue;
                        }
                    },
                    Ok(None) => {}
                    Err(error) => {
                        tries.failed(error).await?;
                        continue;
                    }
                }
            }
            look = true;
            let (body, fault) = write.source.body();
            match self
                .store
                .create(&key, write.size, body, write.sha256)
                .await
            {
                Ok(()) => return Ok(true),
                Err(error) => {
                    let faulted = fault.lock().unwrap_or_else(PoisonError::into_inner).take();
                    if let Some(fault) = faulted {
                        return Err(fault);
                    }
                    if !matches!(error, ObjectStoreError::AlreadyExists(_)) {
                        tries.failed(error).await?;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "tree_put_tests.rs"]
mod tests;
