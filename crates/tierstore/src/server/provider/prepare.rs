//! The preparation of one source, on a task of its own: the tree's L2 sidecar read and checked,
//! and the tree built from it and placed at the source's path. A tree the read path serves is then
//! opened there (module `serving`); a tree placed from its list is left as placed, and each of its
//! files is read when first opened, whatever `trees.prepare_prefetch` says.
//!
//! The object of the tree read first is its L2 sidecar, `<prefix>l2/<id>`
//! (`docs/design/fetch-cache-serve.md`, 3.5). The sidecar is opened by the reader of
//! `tierstore-list` ([`TreeListL2::open_sidecar`]), which refuses it whole unless its header names
//! the tree and its version 2 projection (its entries, digests, keys, names and ranges) hashes to
//! the id, so every path, mode, size, file digest, pack key, offset and range placed is the one the
//! id names. A sidecar that is a list of another version or digest function is refused with the
//! distinct `ListVersionUnsupported` (`tree list not supported: <reason>`, the reason the `Mount`
//! answers with) and counted (`tierstore_list_refused_total{reason}`); a sidecar that is there and
//! malformed is refused as such and never placed.
//!
//! The sidecar, and the list when it is read, is opened through the cache as a whole object
//! ([`LocalCache::open_whole`]): held by the cache, it is read from the cache's file; else it is
//! one GET of the store, its bytes given as they arrive and copied into the cache beside the read,
//! with no HEAD before or after it and no wait for the copy to be kept. A read that finds a copy of
//! the object already being made, no fill permit free, or a cache that holds no lock, is the same
//! one GET with no copy kept. However large the object is (a tree list of a few MiB is over the
//! `whole_fill_limit` of a build node), it is never read through the path of the large objects:
//! that path's read buffers, the fetch engine's cells and its queues are shared by every large read
//! of the node, another job's tree or an artifact, and a preparation that waited for them waited
//! behind reads that have nothing to do with its tree. The provider bounds the object itself
//! (`max_list_bytes`, the admission of module `lists`) and reads it whole.
//!
//! A tree whose sidecar is not there (the store answers it has no such object) is placed from the
//! list `<prefix>l/<id>` the ref names, as the release before the sidecar placed every tree: the
//! list is read through the cache in the same way, and a version 1 list
//! ([`parse_tree_list`], which checks that its bytes hash to the id) is built into records and
//! placed with [`TreeStore::create`]; a version 2 list is placed as the projection of a sidecar
//! is, once its bytes hash to the id. Each such preparation counts once in
//! `tierstore_l2_sidecar_missing_total`, and each tree so placed once in
//! `tierstore_l2_sidecar_fallback_total`. A tree so placed is remembered (module `missing`): a
//! preparation of it again reads its list at once and asks for no sidecar.
//!
//! The read of the sidecar, or of the list, has no bound of its own, and neither has the listing
//! of the tree's roots beside it or the write of its root (module `roots`). Each call of the store
//! is bounded by the store's client, whose `request_timeout` bounds the wait for a connection, the
//! wait for the answer and each piece of the body after the one before, and fails the call when it
//! passes. The reads and the listing are also ended at once by a release of their source (the
//! agent's `Release` once it gives up on the start, or a `Sweep`). So a read the store answers
//! slowly but steadily is not cut while the agent still asks: each `Mount` meanwhile is "not
//! ready", and the tree is placed once the store has answered, from the one read.
//!
//! The requests of the store that the tree is placed from (the sidecar, the list, the listing of
//! the roots and the write of the root) are of the class `metadata`, the best of the store's queue
//! of requests waiting for a connection (`objstore_s3::s3::RequestClass`): a place let go goes to
//! them before any read of a pack, and they wait in a queue of their own bound, which reads of
//! packs never fill. The tree is placed from these reads alone, and the `Mount`s of the source
//! wait for nothing more.
//!
//! Each step is timed on the cache's clock as it ends (module `timings`), from the `Prepare` that
//! began the preparation: the admission of its list (`turn`: from the step before until the list is
//! admitted, its size learned and its wait in the queue), the read of the sidecar, the read of the
//! list, the parse (the check of what was read, the walk of it, and the wait for the blocking
//! thread that does them), and the place (the tree store's create, and the check that the source is
//! still this preparation's). Each is sampled in `tierstore_prepare_step_seconds{step}`, the whole
//! of a tree placed in `tierstore_prepare_seconds`, and the times of a tree placed are the answer's
//! to the `Mount`s of its source. Three spans that overlap those steps are sampled under the same
//! family, named as the log names its stages: `size`, each read's wait for the store's answer that
//! gives the object's size; `roots`, the listing of the tree's roots beside the read; and `open`,
//! from the tree placed until its root is written and its session opened. Meanwhile it says what it
//! does, and since when, for the log of those `Mount`s (module `waits`): it asks for its list's
//! size, waits for its admission if it must, then reads, then makes and places the tree, then
//! writes its root and opens its session.
//!
//! A tree placed from its list is neither pinned nor marked ready, and no read of its files is
//! queued or made: each file is read by its first open, through the span path of the tree store
//! ([`TreeStore::fetch_span`]). The one line the log has for such a tree says so.
//!
//! The sidecar's projection, the version 2 list of the tree ([`TreeImage`]), is walked on a
//! blocking thread while another writes it ahead in the tree store. The list is then the tree: it
//! is placed as it is ([`TreeStore::create_image`]), named by its own digest, the tree id, with no
//! directory record made or hashed.
//!
//! A preparation holds its tree's list whole (at most 256 MiB) while it reads it, and the list and
//! the walk of it while it makes the tree. So it learns the list's size from the store's answer
//! before it reads any of it, and reads and makes the tree only once admitted by that size in the
//! account of the tree lists (module `lists`): at once with the answer it holds, or, if the room is
//! not there, after a wait in the account's queue holding nothing of the list (the answer let go,
//! and asked for again once admitted), or not at all, refused with the account's numbers when the
//! queue is at its bound. It gives the room back once the tree is made or refused, before it writes
//! the tree's root and opens its session. A release of its source ends the wait, or the read of
//! the list, at once, and a stop of the process fails a preparation still waiting.
//!
//! [`TreeListL2::open_sidecar`]: tierstore_list::TreeListL2::open_sidecar
//! [`LocalCache::open_whole`]: crate::server::local_cache::LocalCache::open_whole
//! [`TreeStore::create`]: crate::server::local_cache::trees::TreeStore::create
//! [`TreeStore::fetch_span`]: crate::server::local_cache::trees::TreeStore::fetch_span
//! [`TreeStore::create_image`]: crate::server::local_cache::trees::TreeStore::create_image

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use futures::StreamExt as _;
use objstore_s3::s3::RequestClass;
use tierstore_limits::Reservation;
use tierstore_list::{OpenError, TreeListL2};
use tokio::sync::watch;

use super::lists::{self, Admitted};
use super::names::SourceId;
use super::roots::{self, Lifetime};
use super::serving::{released as forget_served, serve};
use super::sources::{Owner, Shared, Stage};
use super::timings::{Kept, Laps, Timings, keep};
use super::waits::{Doing, Queued as Place};
use crate::server::local_cache::trees::{
    CreateError, CreateRequest, Created, ImageRequest, PreparePrefetch, StagedImage, TreeStore,
};
use crate::server::local_cache::{LocalCache, PrepareStep as Step};
use crate::{
    BuiltTree, Error, Opened, TreeDigest, TreeImage, TreeLimits, TreeListError, build_tree,
    is_tree_list_v2, parse_tree_list,
};

/// What the refusal of a tree the store has neither a manifest nor a list of begins with; the
/// ref follows. `tierstore mount` tells it from the other refusals by it.
pub(in crate::server) const NO_TREE_LIST: &str = "no tree list at ";

/// A preparation: the source, the tree list it names, and what it reports to.
pub(super) struct Job {
    pub id: SourceId,
    pub key: String,
    pub digest: TreeDigest,
    pub stage: Arc<watch::Sender<Stage>>,
    pub released: Arc<AtomicBool>,
    /// When the preparation began, on the cache's clock: when its `Prepare` began it.
    pub began_ms: u64,
    /// Where it leaves its times once it placed its tree, for the answer to `Mount`, and what it
    /// does meanwhile, for the log of a `Mount` that waits (module `waits`).
    pub timings: Kept,
    /// Where it leaves the lease end of the root it wrote, if it wrote one (module `roots`).
    pub rooted: Arc<AtomicU64>,
}

/// The tree a preparation placed, and how long it took.
struct Made {
    timings: Timings,
    /// The parsed manifest of a tree the read path serves (`serving.rs`): nothing of it is read
    /// here.
    list: Option<Arc<TreeListL2<Vec<u8>>>>,
}

/// Sets the stage of a preparation to `now`, unless the source was released: a release is the
/// last word on a source.
pub(super) fn report(stage: &watch::Sender<Stage>, now: Stage) {
    stage.send_if_modified(|current| {
        let open = *current != Stage::Released;
        if open {
            *current = now;
        }
        open
    });
}

/// Prepares the source of `job`, reporting each stage it reaches: the tree placed, and, for a tree
/// the read path serves, opened there (module docs).
pub(super) async fn run(shared: Arc<Shared>, job: Job) {
    let made = match RequestClass::Metadata.scope(place(&shared, &job)).await {
        Ok(made) => made,
        Err(stage) => {
            if let Stage::Refused(why) | Stage::Failed(why) | Stage::Unmade(why) = &stage {
                tracing::warn!(
                    "tierstore: mount provider: {} of {} not prepared: {why}",
                    job.id.path(),
                    job.key
                );
            }
            report(&job.stage, stage);
            return;
        }
    };
    keep(&job.timings, Some(made.timings));
    report(&job.stage, Stage::Placed);
    // A tree the read path serves is held by its session, not pinned, and Prepare's ensures are
    // the engine's.
    if made.list.is_some() {
        return;
    }
    tracing::info!(
        "tierstore: mount provider: {} of {}: placed; its files are read when first opened",
        job.id.path(),
        job.key
    );
}

/// Reads the tree's L2 sidecar, or its list if it has none, and checks it, builds its tree and
/// places it at the source's path on a blocking thread. A refusal or a failure is the stage it
/// leaves the source at. If the source is no longer this preparation's
/// when the tree is placed, the placement is left to the preparation that holds the source now,
/// or, if none does, removed here, since the release may have looked for it before it was made.
/// Each step is timed as it ends (module `timings`), and a tree placed with the times of all.
async fn place(shared: &Shared, job: &Job) -> Result<Made, Stage> {
    let mut stage = job.stage.subscribe();
    let mut laps = Laps::new(&shared.cache, job.began_ms);
    if *shared.stop.borrow() {
        return Err(stopping());
    }
    // A release ends the read of the list, or the wait for its admission, and the listing of the
    // tree's roots beside it, at once, and gives the room back.
    let (read, lifetime) = tokio::select! {
        biased;
        () = gone(&mut stage) => return Err(Stage::Released),
        both = async {
            tokio::join!(read_tree(shared, job, &mut laps), listed_roots(shared, &job.digest))
        } => both,
    };
    // Held until the tree is made or refused: the list and its walk are dropped by then.
    let (read, admitted) = read?;
    let lifetime = lifetime.map_err(Stage::Failed)?;
    job.timings.progress.set(Doing::Make, shared.cache.now_ms());
    let from_list = matches!(read, Read::List(_));
    let (digest, at) = (job.digest, job.id.location());
    let (ttl, store, cache) = (
        shared.settings.ttl,
        shared.store.clone(),
        shared.cache.clone(),
    );
    // What the work-lane call made, and when the parse ended, on the cache's clock. The parsed
    // manifest of a tree read from its manifest comes last.
    type Placed = (Created, u64, Option<Arc<TreeListL2<Vec<u8>>>>);
    let made = crate::blocking::work(move || -> Result<Placed, Stage> {
        let limits = store.config().limits();
        let (list, l2) = match read {
            Read::Sidecar(fetched) => {
                let (list, l2) = projection(&cache, Some(fetched), &digest)?;
                (list, Some(Arc::new(l2)))
            }
            Read::List(bytes) if is_tree_list_v2(&bytes) => (list_v2(bytes, &digest)?, None),
            Read::List(bytes) => {
                let built = built_v1(&bytes, &digest, &limits)?;
                let parsed = cache.now_ms();
                let request = CreateRequest {
                    built,
                    at: vec![at],
                    ttl: Some(ttl),
                    ready: false,
                };
                let created = store.create(request).map_err(stage_of)?;
                return Ok((created, parsed, None));
            }
        };
        let (image, staged) = image_v2(&store, list.into(), &limits)?;
        let parsed = cache.now_ms();
        let request = ImageRequest {
            image: Arc::new(image),
            digest,
            at: vec![at],
            ttl: Some(ttl),
            ready: false,
            staged,
        };
        let created = store.create_image(request).map_err(stage_of)?;
        Ok((created, parsed, l2))
    });
    let (created, parsed, list) = made
        .await
        .map_err(|why| Stage::Unmade(format!("the tree was not made: {why}")))??;
    drop(admitted);
    laps.lap_at(Step::Parse, parsed);
    match shared.owner(&job.id, &job.released) {
        Owner::Ours => {
            laps.lap(Step::Place);
            let opening = shared.cache.now_ms();
            job.timings.progress.set(Doing::Open, opening);
            // A tree whose roots are all times gets the root of its lease end before its source is
            // placed; one past its expiry, or whose root is not written, is not left placed.
            if let Lifetime::Until(expiry) = lifetime {
                let end = created.expires_ms;
                if let Err(stage) = roots::prepared(shared, &job.digest, expiry, end).await {
                    let _ = shared.store.release_now(&created.placement);
                    return Err(stage);
                }
                job.rooted.fetch_max(end, Ordering::SeqCst);
            }
            if from_list {
                shared.cache.sidecar_fallback();
                // Remembered only once placed: a tree refused or failed is asked for again.
                shared.missing.remember(&job.digest);
            }
            // A tree the read path serves is opened (and Prepare's ensures asked) before the
            // `Mount` is answered (`serving.rs`); one the read path refuses is not left placed.
            let lazy = shared.store.config().prepare_prefetch == PreparePrefetch::None;
            let served = serve(shared, job, list, lazy).await;
            // A release while the tree was being opened ended the open (`serving.rs`). It may
            // have come before the source was recorded in the read path, which then holds it
            // still: the record and the placement are forgotten here. A preparation begun again
            // meanwhile has the source, its record in the read path and its placement now: none
            // is this one's to forget, whatever the open gave.
            match shared.owner(&job.id, &job.released) {
                Owner::Ours => {}
                Owner::Newer => return Err(Stage::Released),
                Owner::Gone => {
                    forget_served(shared, &job.id);
                    let _ = shared.store.release_now(&created.placement);
                    return Err(Stage::Released);
                }
            }
            let list = match served {
                Ok(list) => list,
                Err(stage) => {
                    forget_served(shared, &job.id);
                    let _ = shared.store.release_now(&created.placement);
                    return Err(stage);
                }
            };
            let opened = shared.cache.now_ms().saturating_sub(opening);
            shared.cache.prepare_step(Step::Open, opened);
            Ok(Made {
                timings: laps.placed(),
                list,
            })
        }
        Owner::Newer => Err(Stage::Released),
        Owner::Gone => {
            let _ = shared.store.release_now(&created.placement);
            Err(Stage::Released)
        }
    }
}

/// What the roots of tree `digest` say ([`roots::look`]), the listing's span sampled as `roots`
/// when it ends, whatever it found.
async fn listed_roots(shared: &Shared, digest: &TreeDigest) -> Result<Lifetime, String> {
    let began = shared.cache.now_ms();
    let lifetime = roots::look(shared, digest).await;
    let listed = shared.cache.now_ms().saturating_sub(began);
    shared.cache.prepare_step(Step::Roots, listed);
    lifetime
}

/// What a preparation begun, or waiting for admission, when the process stops fails with.
fn stopping() -> Stage {
    Stage::Failed("the provider is stopping".to_owned())
}

/// Waits for the admission of a list of `size` bytes in the queue of the tree lists (module
/// `lists`), its place there said in `job`'s progress. A stop of the process ends the wait,
/// failed; a refusal leaves the tree unmade, with the account's numbers, and the next `Mount`
/// begins the preparation again.
async fn admission(shared: &Shared, job: &Job, size: u64) -> Result<Reservation, Stage> {
    let place = Place {
        place: shared.places.fetch_add(1, Ordering::SeqCst),
        bytes: size,
    };
    job.timings.progress.queue(place, shared.cache.now_ms());
    let mut stop = shared.stop.subscribe();
    tokio::select! {
        biased;
        _ = stop.wait_for(|stopped| *stopped) => Err(stopping()),
        admitted = lists::wait(&shared.store, size) => {
            admitted.map_err(|refusal| Stage::Unmade(lists::refused(&refusal)))
        }
    }
}

/// The version 2 list of tree `digest` that its L2 sidecar `fetched` (none if the store has
/// none) holds, and the L2 list itself, once the sidecar is checked whole and its projection
/// hashes to the tree id. A
/// sidecar refused as a list this release does not read is counted in `cache` under its reason,
/// and is the refusal `ListVersionUnsupported` says, word for word; any other is refused as the
/// sidecar of the tree.
fn projection(
    cache: &LocalCache,
    fetched: Option<Vec<u8>>,
    digest: &TreeDigest,
) -> Result<(Vec<u8>, TreeListL2<Vec<u8>>), Stage> {
    match TreeListL2::open_sidecar(fetched, digest.as_bytes()) {
        Ok(list) => Ok((list.projection(), list)),
        Err(OpenError::Unsupported(unsupported)) => {
            cache.list_refused(unsupported.reason);
            Err(Stage::Refused(unsupported.to_string()))
        }
        Err(OpenError::Malformed(why)) => Err(Stage::Refused(format!(
            "the L2 sidecar {} is refused: {why}",
            cache.config().content_addressed.cell_index_key(digest)
        ))),
    }
}

/// What a preparation read of its tree: the L2 sidecar, or, when the store has none, the list
/// `<prefix>l/<id>` the ref names.
enum Read {
    Sidecar(Vec<u8>),
    List(Vec<u8>),
}

/// The tree's L2 sidecar, or, if the store has none (counted in the cache), its list `job.key`,
/// with the admission of what was read (module `lists`), each read timed in `laps` as it ends,
/// before what it found is counted. A tree whose sidecar the store did not have when this process
/// last asked (module `missing`) is read from its list at once, and counted as a missing sidecar as
/// before (it is remembered once placed, by `place`). A sidecar the store does not have is no
/// admission: only what is read is.
async fn read_tree(shared: &Shared, job: &Job, laps: &mut Laps) -> Result<(Read, Admitted), Stage> {
    if !shared.missing.knows(&job.digest) {
        let key = sidecar_key(shared, &job.digest);
        let what = format!("the L2 sidecar {key}");
        let sidecar = read_admitted(shared, job, laps, &key, &what).await;
        laps.lap(Step::Sidecar);
        if let Some((sidecar, admitted)) = sidecar? {
            return Ok((Read::Sidecar(sidecar), admitted));
        }
    }
    shared.cache.sidecar_missing();
    let list = read_admitted(shared, job, laps, &job.key, "the tree list").await;
    laps.lap(Step::List);
    match list? {
        Some((list, admitted)) => Ok((Read::List(list), admitted)),
        None => Err(Stage::Refused(format!("{NO_TREE_LIST}{}", job.key))),
    }
}

/// The object `key`, which a refusal or a failure calls `what`, read through the cache, and its
/// admission; none if the store has no such object. Its size is learned from the answer the cache
/// gives before any of its bytes are read: an object over the largest tree list is refused and
/// none of it is read. It is then admitted whole by that size (module `lists`): at once, and the
/// answer held is read; or, if the room is not there, the answer is let go, the preparation waits
/// for its admission in the queue, and once admitted asks again and reads that answer, which must
/// be of the size admitted. The end of the wait is timed in `laps` as the step `turn`.
async fn read_admitted(
    shared: &Shared,
    job: &Job,
    laps: &mut Laps,
    key: &str,
    what: &str,
) -> Result<Option<(Vec<u8>, Admitted)>, Stage> {
    let Some(opened) = open(shared, key, what).await? else {
        return Ok(None);
    };
    let most = shared.settings.max_list_bytes;
    let size = opened.served();
    let Some(len) = usize::try_from(size).ok().filter(|len| *len <= most) else {
        return Err(Stage::Refused(format!("{what} is over {most} bytes")));
    };
    let (opened, room) = match lists::now(&shared.store, size) {
        Some(room) => {
            job.timings.progress.set(Doing::Read, shared.cache.now_ms());
            (opened, room)
        }
        None => {
            drop(opened);
            let room = admission(shared, job, size).await?;
            // Admitted: the list is read from here, the second answer's wait included.
            job.timings.progress.set(Doing::Read, shared.cache.now_ms());
            match open(shared, key, what).await? {
                Some(again) if again.served() == size => (again, room),
                again => {
                    let now = again.as_ref().map_or(0, Opened::served);
                    return Err(Stage::Failed(format!(
                        "{what} was {size} bytes and is {now} bytes once admitted"
                    )));
                }
            }
        }
    };
    laps.lap(Step::Turn);
    let admitted = Admitted::new(room, shared.counts.enter());
    let mut body = opened.body;
    let mut bytes = Vec::with_capacity(len);
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|why| Stage::Failed(format!("{what} was not read: {why}")))?;
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some((bytes, admitted)))
}

/// The answer of the cache to a read of the whole object `key`, which a failure calls `what`, or
/// none if the store has no such object: its size and its body, none of which is read yet. Read
/// whole, never through the large objects' path (module docs); the wait for the answer is sampled
/// as `size`, whatever the answer was.
async fn open(shared: &Shared, key: &str, what: &str) -> Result<Option<Opened>, Stage> {
    let began = shared.cache.now_ms();
    let opened = shared.cache.open_whole(key).await;
    let answered = shared.cache.now_ms().saturating_sub(began);
    shared.cache.prepare_step(Step::Size, answered);
    match opened {
        Ok(opened) => Ok(Some(opened)),
        Err(Error::NotFound(_)) => Ok(None),
        Err(why) => Err(Stage::Failed(format!("{what} was not read: {why}"))),
    }
}

/// The tree of the version 1 list in `bytes`, which must hash to `digest`.
fn built_v1(bytes: &[u8], digest: &TreeDigest, limits: &TreeLimits) -> Result<BuiltTree, Stage> {
    let list = parse_tree_list(bytes, digest).map_err(|why| Stage::Refused(why.to_string()))?;
    let entries = list
        .into_entries()
        .map_err(|why| Stage::Refused(why.to_string()))?;
    build_tree(None, entries, limits)
        .map_err(|why| Stage::Refused(format!("the tree is refused: {why}")))
}

/// The version 2 list in `bytes`, read at the ref for want of a sidecar, once it hashes to
/// `digest`, the tree id; a list that does not is refused, and nothing of it is walked or read.
/// The cache fails a read of `<prefix>l/` bytes that do not hash to their key before this sees
/// them, so this repeats that check here, where the tree is made, as `parse_tree_list` does.
pub(super) fn list_v2(bytes: Vec<u8>, digest: &TreeDigest) -> Result<Vec<u8>, Stage> {
    let actual = TreeDigest::of(&bytes);
    if actual != *digest {
        let why = TreeListError::DigestMismatch {
            expected: *digest,
            actual,
        };
        return Err(Stage::Refused(why.to_string()));
    }
    Ok(bytes)
}

/// The version 2 list in `bytes`, the projection of a sidecar checked against its tree id (or a
/// list read for want of one, checked the same way), opened as the tree it is, and its file written
/// ahead in `store` if it could be. The bytes are written on a thread of their own beside the walk.
/// A list the walk refuses (a tree over the store's limits) is the refusal. A file that could not
/// be written ahead is written by the create, which says why if it cannot either.
fn image_v2(
    store: &TreeStore,
    bytes: bytes::Bytes,
    limits: &TreeLimits,
) -> Result<(TreeImage, Option<StagedImage>), Stage> {
    let (walked, staged) = std::thread::scope(|scope| {
        let staging = scope.spawn(|| store.stage_image(bytes.clone()).ok());
        let walked = TreeImage::open(bytes.clone(), limits, |_| {});
        // A write that panicked is a write not made ahead: the create writes the image.
        let staged = staging.join().ok().flatten();
        (walked, staged)
    });
    let image = walked.map_err(|why| Stage::Refused(why.to_string()))?;
    Ok((image, staged))
}

/// The stage a refusal of the tree store leaves a source at: a tree this node cannot make now is
/// unmade, any other is a refusal of the ref.
fn stage_of(why: CreateError) -> Stage {
    match why {
        CreateError::Disabled
        | CreateError::ReadOnly
        | CreateError::TooMany(_)
        | CreateError::RecordsFull { .. }
        | CreateError::Io(_) => Stage::Unmade(format!("the tree was not made: {why}")),
        _ => Stage::Refused(format!("the tree is refused: {why}")),
    }
}

/// The key of the L2 sidecar of tree `digest`.
fn sidecar_key(shared: &Shared, digest: &TreeDigest) -> String {
    shared
        .cache
        .config()
        .content_addressed
        .cell_index_key(digest)
}

/// The bytes of the L2 sidecar of tree `digest`, read through the cache, or none if the store has
/// no such object: for the read path's resumption of a tree placed before (`serving.rs`), which is
/// no preparation and is not admitted.
pub(super) async fn read_sidecar(
    shared: &Shared,
    digest: &TreeDigest,
) -> Result<Option<Vec<u8>>, Stage> {
    let key = sidecar_key(shared, digest);
    read_object(shared, &key, &format!("the L2 sidecar {key}")).await
}

/// The bytes of the object `key`, which a refusal or a failure calls `what`, read through the
/// cache, or none if the store has no such object. The read has no bound of its own (module
/// docs): it goes on while the store answers within its client's `request_timeout`, and ends when
/// the store fails it or the source is released.
async fn read_object(shared: &Shared, key: &str, what: &str) -> Result<Option<Vec<u8>>, Stage> {
    match read_whole(shared, key).await {
        Err(Error::NotFound(_)) => Ok(None),
        Err(why) => Err(Stage::Failed(format!("{what} was not read: {why}"))),
        Ok(Some(bytes)) => Ok(Some(bytes)),
        Ok(None) => Err(Stage::Refused(format!(
            "{what} is over {} bytes",
            shared.settings.max_list_bytes
        ))),
    }
}

/// The object `key`, or none if it is over the largest tree list: none of it is read then. It is
/// opened as a whole object ([`LocalCache::open_whole`]): one GET of the store when the cache does
/// not hold it, whose bytes are given as they arrive and copied into the cache beside the read,
/// with no HEAD before or after it and no wait for the copy, and never through the large objects'
/// path (module docs).
async fn read_whole(shared: &Shared, key: &str) -> Result<Option<Vec<u8>>, Error> {
    let most = shared.settings.max_list_bytes;
    let opened = shared.cache.open_whole(key).await?;
    let size = usize::try_from(opened.served()).ok();
    let Some(size) = size.filter(|size| *size <= most) else {
        return Ok(None);
    };
    let mut body = opened.body;
    let mut bytes = Vec::with_capacity(size);
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk?);
    }
    Ok(Some(bytes))
}

/// Resolves once `stage` is released; never if its sender is gone without a release (a
/// preparation holds the sender while it runs).
pub(super) async fn gone(stage: &mut watch::Receiver<Stage>) {
    let released = stage
        .wait_for(|stage| *stage == Stage::Released)
        .await
        .is_ok();
    if !released {
        std::future::pending::<()>().await;
    }
}
