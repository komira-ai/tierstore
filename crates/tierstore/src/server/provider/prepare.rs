//! The preparation of one source, on a task of its own: the tree's L2 sidecar read and checked,
//! the tree built from it and placed at the source's path, and the tree handed to the read path
//! that serves its files (module `serving`).
//!
//! The object of the tree read is its L2 sidecar, `<prefix>l2/<id>` under the node's folder of the
//! objects named by their hash (`[content_addressed] prefix`, `cas/` by default;
//! `docs/design/fetch-cache-serve.md`, 3.5). The sidecar is opened by the reader of
//! `tierstore-list` ([`TreeListL2::open_sidecar`]), which refuses it whole unless its header names
//! the tree and its version 2 projection (its entries, digests, keys, names and ranges) hashes to
//! the id, so every path, mode, size, file digest, pack key, offset and range placed is the one the
//! id names. A sidecar that is a list of another version or digest function is refused with the
//! distinct `ListVersionUnsupported` (`tree list not supported: <reason>`, the reason the `Mount`
//! answers with) and counted (`tierstore_list_refused_total{reason}`); so is a tree whose sidecar
//! is not there (the store answers it has no such object), with the reason `missing_sidecar`, and
//! nothing else of the tree is read: no list `<prefix>l/<id>` is placed. A sidecar that is there
//! and malformed is refused as such and never placed.
//!
//! The sidecar is opened through the cache as the S3 front opens an object
//! ([`Backend::open_read`]): held by the cache, it is read from the cache's file; else it is one
//! GET of the store, its bytes given as they arrive and copied into the cache beside the read, with
//! no HEAD before or after it and no wait for the copy to be kept. A read that finds a copy of the
//! object already being made, no fill permit free, or a cache that holds no lock, is the same one
//! GET with no copy kept.
//!
//! Each step is timed on the cache's clock as it ends (module `timings`), from the `Prepare` that
//! began the preparation: the wait for a turn, the read of the sidecar, the parse (the check of
//! what was read, the walk of it, and the wait for the blocking thread that does them), and the
//! place (the tree store's create, and the check that the source is still this preparation's). Each
//! is sampled in `tierstore_prepare_step_seconds{step}`, the whole of a tree placed in
//! `tierstore_prepare_seconds`, and the times of a tree placed are the answer's to the `Mount`s of
//! its source.
//!
//! The sidecar's projection, the version 2 list of the tree ([`TreeImage`]), is walked once on a
//! blocking thread while another writes it ahead in the tree store. The list is then the tree: it
//! is placed as it is ([`TreeStore::create_image`]), named by its own digest, the tree id, with no
//! directory record made or hashed. The files of the tree are read by the read path, not here: the
//! preparation hands it the sidecar's L2 list once the tree is placed, opens the tree's session
//! and asks the planner's ensures before the `Mount` is answered, unless `trees.prepare_prefetch`
//! is `none` ([`PreparePrefetch::None`]), where the first `Mount` opens the session and nothing is
//! ensured (module `serving`).
//!
//! A preparation holds its tree's sidecar whole (at most 256 MiB) while it reads it, and the list
//! while it makes the tree. So the reading and the making take a turn of the node's
//! (`trees.prepare_concurrency` at once, `local_cache/preparations.rs`) and give it back once the
//! tree is refused or placed. A preparation waits for its turn holding nothing of its list; a
//! release of its source ends the wait, or the read of the sidecar, at once, and a stop of the
//! process fails a preparation still waiting.
//!
//! [`TreeListL2::open_sidecar`]: tierstore_list::TreeListL2::open_sidecar
//! [`Backend::open_read`]: crate::Backend::open_read
//! [`TreeStore::create_image`]: crate::server::local_cache::trees::TreeStore::create_image

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures::StreamExt as _;
use tierstore_list::{OpenError, TreeListL2};
use tokio::sync::{SemaphorePermit, watch};

use super::names::SourceId;
use super::serving::{released as forget_served, serve};
use super::sources::{Owner, Shared, Stage};
use super::timings::{Kept, Laps, Timings, keep};
use crate::server::local_cache::served::ServedTrees;
use crate::server::local_cache::trees::{
    CreateError, Created, ImageRequest, PreparePrefetch, StagedImage, TreeStore,
};
use crate::server::local_cache::{LocalCache, PrepareStep as Step, Preparing};
use crate::{Backend as _, Error, TreeDigest, TreeImage, TreeLimits};

/// A preparation: the source, the tree list it names, and what it reports to.
pub(super) struct Job {
    pub id: SourceId,
    pub key: String,
    pub digest: TreeDigest,
    pub stage: Arc<watch::Sender<Stage>>,
    pub released: Arc<AtomicBool>,
    /// When the preparation began, on the cache's clock: when its `Prepare` began it.
    pub began_ms: u64,
    /// Where it leaves its times once it placed its tree, for the answer to `Mount`.
    pub timings: Kept,
    /// The read path the tree is served from (module `serving`).
    pub served: Arc<ServedTrees>,
}

/// The tree a preparation placed, how long it took, and the node's turn it still holds: given back
/// once the tree is reported placed, so that the sidecars of no more than
/// `trees.prepare_concurrency` trees are held at once.
struct Made<'a> {
    timings: Timings,
    _turn: (SemaphorePermit<'a>, Preparing),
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

/// Prepares the source of `job`, reporting the stage it reaches: the tree placed and served (module
/// docs), or why not.
pub(super) async fn run(shared: Arc<Shared>, job: Job) {
    let made = match place(&shared, &job).await {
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
}

/// What the blocking thread made: the tree created in the store, when the parse ended on the
/// cache's clock, and the L2 list of the tree the read path serves.
type Placed = (Created, u64, Arc<TreeListL2<Vec<u8>>>);

/// Reads the tree's L2 sidecar and checks it, builds its tree and places it at the source's path on
/// a blocking thread, and serves it from the read path. A refusal or a failure is the stage it
/// leaves the source at. If the source is no longer this preparation's when the tree is placed, the
/// placement is left to the preparation that holds the source now, or, if none does, removed here,
/// since the release may have looked for it before it was made. Each step is timed as it ends
/// (module `timings`), and a tree placed with the times of all.
async fn place<'a>(shared: &'a Shared, job: &Job) -> Result<Made<'a>, Stage> {
    let mut stage = job.stage.subscribe();
    let mut laps = Laps::new(&shared.cache, job.began_ms);
    // Held until the tree is refused or placed (`run`): the sidecar is dropped by then.
    let turn = turn(shared, &mut stage, &mut laps).await?;
    // A release ends the read of the sidecar at once, and gives the turn back.
    let read = tokio::select! {
        biased;
        () = gone(&mut stage) => return Err(Stage::Released),
        read = read_sidecar(shared, &job.digest) => read,
    };
    laps.lap(Step::Sidecar);
    let fetched = read?;
    let (digest, at) = (job.digest, job.id.location());
    let (ttl, store, cache) = (
        shared.settings.ttl,
        shared.store.clone(),
        shared.cache.clone(),
    );
    let made = crate::blocking::work(move || -> Result<Placed, Stage> {
        let limits = store.config().limits();
        let (list, l2) = projection(&cache, fetched, &digest)?;
        let (image, staged) = image_v2(&store, list.into(), &limits)?;
        let parsed = cache.now_ms();
        let request = ImageRequest {
            image: Arc::new(image),
            digest,
            at: vec![at],
            ttl: Some(ttl),
            staged,
        };
        let created = store.create_image(request).map_err(stage_of)?;
        Ok((created, parsed, Arc::new(l2)))
    });
    let (created, parsed, list) = made
        .await
        .map_err(|why| Stage::Unmade(format!("the tree was not made: {why}")))??;
    laps.lap_at(Step::Parse, parsed);
    match shared.owner(&job.id, &job.released) {
        Owner::Ours => {
            laps.lap(Step::Place);
            // A tree is opened (and Prepare's ensures asked) before the `Mount` is answered
            // (`serving.rs`); one the read path cannot serve is not left placed.
            let lazy = shared.store.config().prepare_prefetch == PreparePrefetch::None;
            if let Err(stage) = serve(job, list, lazy).await {
                let _ = shared.store.release_now(&created.placement);
                return Err(stage);
            }
            // A release while the tree was being opened found nothing of it to forget yet; a
            // preparation begun again meanwhile has the source, and its placement, now.
            match shared.owner(&job.id, &job.released) {
                Owner::Ours => {}
                Owner::Newer => return Err(Stage::Released),
                Owner::Gone => {
                    forget_served(shared, &job.id);
                    let _ = shared.store.release_now(&created.placement);
                    return Err(Stage::Released);
                }
            }
            Ok(Made {
                timings: laps.placed(),
                _turn: turn,
            })
        }
        Owner::Newer => Err(Stage::Released),
        Owner::Gone => {
            let _ = shared.store.release_now(&created.placement);
            Err(Stage::Released)
        }
    }
}

/// A turn of the node's to read and make a tree (module docs), counted while it is held, and the
/// wait for it timed in `laps` before it is counted. A release of the source, whose `stage` this
/// is, while it waits ends the wait, as released; a stop of the process fails it.
async fn turn<'a>(
    shared: &'a Shared,
    stage: &mut watch::Receiver<Stage>,
    laps: &mut Laps,
) -> Result<(SemaphorePermit<'a>, Preparing), Stage> {
    let turn = tokio::select! {
        biased;
        () = gone(stage) => return Err(Stage::Released),
        turn = shared.turns.acquire() => turn,
    };
    let turn = turn.map_err(|_| Stage::Failed("the provider is stopping".to_owned()))?;
    laps.lap(Step::Turn);
    Ok((turn, shared.counts.enter()))
}

/// The version 2 list of tree `digest` that its L2 sidecar `fetched` (none if the store has
/// none) holds, and the L2 list itself, once the sidecar is checked whole and its projection
/// hashes to the tree id. A sidecar that is not there, or is refused as a list this release does
/// not read, is counted in `cache` under its reason, and is the refusal `ListVersionUnsupported`
/// says, word for word; any other is refused as the sidecar of the tree.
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

/// The version 2 list in `bytes`, the projection of a sidecar checked against its tree id, opened
/// as the tree it is, and its file written ahead in `store` if it could be. The bytes are written
/// on a thread of their own beside the walk. A list the walk refuses (a tree over the store's
/// limits) is the refusal. A file that could not be written ahead is written by the create, which
/// says why if it cannot either.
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
        | CreateError::Io(_) => Stage::Unmade(format!("the tree was not made: {why}")),
        _ => Stage::Refused(format!("the tree is refused: {why}")),
    }
}

/// The bytes of the L2 sidecar of tree `digest`, read through the cache within the list's bound,
/// or none if the store has no such object.
async fn read_sidecar(shared: &Shared, digest: &TreeDigest) -> Result<Option<Vec<u8>>, Stage> {
    let key = shared
        .cache
        .config()
        .content_addressed
        .cell_index_key(digest);
    let what = format!("the L2 sidecar {key}");
    let bound = shared.settings.list_timeout;
    match tokio::time::timeout(bound, read_whole(shared, &key)).await {
        Err(_) => Err(Stage::Failed(format!(
            "{what} was not read within {bound:?}"
        ))),
        Ok(Err(Error::NotFound(_))) => Ok(None),
        Ok(Err(why)) => Err(Stage::Failed(format!("{what} was not read: {why}"))),
        Ok(Ok(Some(bytes))) => Ok(Some(bytes)),
        Ok(Ok(None)) => Err(Stage::Refused(format!(
            "{what} is over {} bytes",
            shared.settings.max_list_bytes
        ))),
    }
}

/// The object `key`, or none if it is over the largest tree list: none of it is read then. It is
/// opened as the S3 front opens an object ([`Backend::open_read`](crate::Backend::open_read)):
/// one GET of the store when the cache does not hold it, whose bytes are given as they arrive and
/// copied into the cache beside the read, with no HEAD before or after it and no wait for the copy.
async fn read_whole(shared: &Shared, key: &str) -> Result<Option<Vec<u8>>, Error> {
    let most = shared.settings.max_list_bytes;
    let opened = shared.cache.open_read(key, None).await?;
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
