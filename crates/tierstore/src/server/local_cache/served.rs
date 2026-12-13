//! The trees the mount provider prepares from an L2 sidecar, served from the read path of a build
//! node over an S3 cold store (`[cache]`'s or its local cache's;
//! `docs/design/fetch-cache-serve.md`, 4.6, 5.3, 5.4, 5.6, 6 and 7): the tree's packs are opened
//! and held, Prepare asks for them through the planner, and the node's mount reads a file of such a
//! tree through the reader protocol of 5.1 with its post-read recheck. How the packs are held and
//! read depends on the front that serves the node's mount ([`Reads`]):
//!
//! - **Linux, the FUSE front: through the mount protocol.** One mount protocol server
//!   ([`MountServer`]) in this process, over the read path's entry store and engine, with the
//!   trees this module knows as its lists (`lists::Lists`). Nothing listens on a socket: a tree's
//!   client connects through a socket pair whose other end the server serves (`connect.rs`), since
//!   every tree is served by this process (one-service.md). A session is a mount client of its own
//!   (a holder of its own, with its own lifeline) and the [`Tree`] opened through it from the L2
//!   list the preparation read (every pack opened, so held: one hold on every pack of the tree,
//!   5.4 and 7); the node's mount reads it through `TreeReads` of `treefs/tree_fs.rs`, from
//!   `treefs/node_fs.rs`.
//! - **macOS, the NFS front: in this process** (5.6). The NFS server runs in this process, so
//!   nothing is passed: a session holds every pack's entry of the read path's in-process store
//!   under a holder of its own ([`InProcTree`], `in_process.rs`), and the NFS `read` handler reads a
//!   file with [`tierstore_entry::inproc::read`], which awaits the engine for cells that are not
//!   ready, as a parked FUSE read does (`treefs/nfs/fs.rs`).
//!
//! Then, whatever the reader:
//!
//! - **A tree's session.** The first source of a tree that is mounted opens a [`Session`]: the
//!   tree's packs held, as above; on the FUSE front the groups of cells it reads held in the store
//!   and charged as the cache's bytes in use, admitted with all the mount holds, and with the other
//!   trees of its job, as one request of the resource manager, waited for or refused with its
//!   numbers (`reserve.rs`, `jobs.rs`); in this process a reservation of the tree's bytes from the
//!   evictor's admission ([`Admission::reserve`], 7). Every other source of the tree shares the
//!   session, its holds and its reservation. The
//!   session goes with the last source of the tree that is released, unless a file of it is still
//!   being read, which holds it until it is done: then the holds go (the client's lifeline hangs
//!   up and the server drops them, or the in-process tree releases them).
//! - **Prepare** ([`ServedTrees::prepare`]): the planner ([`tierstore_plan::plan`]) over the list's
//!   ranges, and one [`Engine::ensure`] at class `prepare` per run it gives, shared packs first.
//!   It does not wait: a read that waits on a cell raises it to `demand`, which outranks Prepare.
//!   A pack whose planned cells the store holds ready is not ensured: no `LOCATE` (a `HEAD` of the
//!   cold store) is sent for a pack a job before this one left whole in the cache.
//!   With `trees.prepare_prefetch = "none"` the provider does not call it, and a session is
//!   opened only by the first `Mount` of the tree.
//! - **Lost** (4.6): a session watches its tree; once a wait of it is answered `lost`, every
//!   source that holds the tree is failed with the retriable cause [`TREE_LOST_CAUSE`], counted in
//!   `store_pack_lost_total{phase="mid_job"}`, and every read of the tree is `EIO`. A later
//!   preparation of the tree opens a new session.
//!
//! A read of a tree's file that waits for its cells while the tree's Prepare has not made them all
//! present is counted in `launch_before_ready_total` ([`Session::parked`]).
//!
//! **Recency** (7; the FUSE front): a session's [`Tree`] stamps every group a served read covered
//! with the trees' clock, through the read path's entry store, which owns the state pages' writable
//! mappings (the mount client maps them read-only): the touch epochs and last use the evictor
//! orders its groups and entries by. The reads in this process (the NFS front) stamp their own
//! (`tierstore_entry::inproc::read`).
//!
//! **First touches** (6.1, 17.3; the FUSE front): a session's [`Tree`] counts the first read of
//! each of its cells in `first_touch_total{ready}`, and samples `first_read_seconds` once, at its
//! first served read, from the provider's Prepare of the tree: the first Prepare of a source of it
//! that this module was told of ([`ServedTrees::known`]), or, for a session opened again after its
//! tree was lost, the Prepare that followed the loss. One sample per session: the jobs that share a
//! tree share its session, and with `trees.prepare_prefetch = "none"` the session opened at the
//! first `Mount` is still timed from the Prepare. The reads in this process (the NFS front) count
//! neither.

#[cfg(target_os = "linux")]
mod connect;
mod hand;
#[cfg(any(target_os = "macos", test))]
mod in_process;
#[cfg(target_os = "linux")]
mod jobs;
#[cfg(target_os = "linux")]
mod lists;
mod objects;
mod reserve;

use std::collections::{BTreeMap, BTreeSet, HashMap};
#[cfg(target_os = "linux")]
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(target_os = "linux")]
use rustix::fs::{MemfdFlags, SealFlags};
use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{Admission, ReserveError, Room};
use tierstore_fetch::timer::{Timer, TokioTimer as Waits};
use tierstore_fetch_api::TREE_LOST_CAUSE;
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::engine::{Engine, PackDigests, PackSpec};
use tierstore_fetch_api::entry::EntryStore;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::ids::TreeRef;
use tierstore_fetch_api::ids::{ByteRange, CellRun, Class, ClientId, HolderId, PackId};
use tierstore_fetch_api::list::ListL2;
#[cfg(any(target_os = "macos", test))]
use tierstore_fetch_api::list::NodeIndex;
use tierstore_fetch_api::upstream::Upstream;
use tierstore_journal::Committer;
use tierstore_list::TreeListL2;
use tierstore_metrics::Fetch;
#[cfg(target_os = "linux")]
use tierstore_metrics::FirstTouch;
use tierstore_metrics::labels::PackLostPhase;
#[cfg(target_os = "linux")]
use tierstore_mount_client::{Config as ClientConfig, PackClient, TokioTimer};
#[cfg(target_os = "linux")]
use tierstore_mount_server::{Config as ServerConfig, MountServer, Parts, random_epoch};
use tierstore_plan::config::PlanConfig;
use tierstore_plan::plan::{Backlog, Needed, PlanInput, plan};
#[cfg(target_os = "linux")]
use tierstore_tree::{Image, ImageOptions, Recency, TouchMetrics, Tree, TreeConfig, TreeError};

use crate::TreeDigest;

#[cfg(any(target_os = "macos", test))]
pub(in crate::server) use in_process::{InProcTree, ReadFailure};
pub(in crate::server) use objects::{ObjectError, ObjectFile, ObjectSession};

/// The first holder id of a tree's session: above the S3 front's (`large/stack.rs`), and
/// counted up from here.
const FIRST_HOLDER: u64 = 1 << 32;

/// The bit of the client id of a tree's session: apart from the S3 front's clients (bit 63).
const TREE_CLIENT: u64 = 1 << 62;

/// What the trees are served from: the read path's entry store and engine, the evictor's
/// admission, the fetch and first-touch metrics, and the clock.
pub(in crate::server) struct ServedParts {
    /// The entry store of the read path, as the engine and the evictor see it.
    pub entries: Arc<dyn EntryStore>,
    /// The same store, whose entries the reads in this process read ([`InProcTree`]), and which
    /// lets go of the entries nothing uses once the trees are handed over
    /// ([`ServedTrees::hand_over`]).
    pub store: Arc<InProcStore>,
    /// The committer of the store's published cells, whose pending cells are committed before
    /// the store lets its entries go.
    pub committer: Arc<Committer>,
    /// The fetch engine of the read path.
    pub engine: Arc<dyn Engine>,
    /// The cold store the engine reads: what the objects of a tree of folder records are located
    /// in ([`ServedTrees::objects`]).
    pub upstream: Arc<dyn Upstream>,
    /// The admission of the read path's evictor, which a session reserves its bytes from.
    pub admission: Admission,
    /// The fetch families of `/metricz`.
    pub fetch: Arc<Fetch>,
    /// The first-touch families of `/metricz`, which the trees of the FUSE front count into.
    #[cfg(target_os = "linux")]
    pub touches: Arc<FirstTouch>,
    /// The runtime the server and the sessions' watches run on.
    pub runtime: tokio::runtime::Handle,
    /// The evictor's clock: what a tree's Prepare and its first served read are stamped on, and
    /// what the reads in this process touch the groups they read at (7).
    pub clock: Arc<dyn Clock>,
}

/// Why a tree is not served.
#[derive(Debug, thiserror::Error)]
pub(in crate::server) enum ServeError {
    /// The provider read no L2 list of the tree (it was placed from its list, or released).
    #[error("the tree {0} has no L2 list here")]
    Unknown(TreeDigest),
    /// The evictor's admission refused the tree's bytes.
    #[error("the cache cannot hold the tree: {0}")]
    Refused(#[from] ReserveError),
    /// The mount protocol server could not be started.
    #[cfg(target_os = "linux")]
    #[error("the mount protocol server: {0}")]
    Server(String),
    /// The tree's list could not be put where its image is mapped from, or read or mapped there:
    /// a failure that may pass.
    #[cfg(target_os = "linux")]
    #[error("the image of the tree: {0}")]
    Image(String),
    /// The tree's list is not an image of the tree: its sidecar is read again.
    #[cfg(target_os = "linux")]
    #[error("the list of the tree is not its image: {0}")]
    List(String),
    /// The tree could not be opened: a pack could not be opened and held.
    #[error("the tree could not be opened: {0}")]
    Open(String),
    /// The resource manager did not admit the mount of the tree as a whole for want of a
    /// resource other than the tree's bytes (`reserve.rs`): the FUSE front's mount, or the open
    /// of a tree read in this process.
    #[error("the mount of the tree was not admitted: {0}")]
    Admit(tierstore_limits::Refusal),
    /// This instance handed its trees over to the one an update started
    /// ([`ServedTrees::hand_over`]): it opens none any more.
    #[error("the trees are handed over to the instance that took over this one")]
    Handed,
}

/// How the sessions hold and read their trees' packs: what the front of the node's mount needs.
enum Reads {
    /// Through the mount protocol server of this process: the FUSE front (Linux).
    #[cfg(target_os = "linux")]
    Mount(MountServer),
    /// From the entry store of this process: the NFS front (macOS, 5.6).
    #[cfg(any(target_os = "macos", test))]
    InProcess {
        /// The store whose entries the reads read.
        store: Arc<InProcStore>,
        /// The clock the reads touch the groups they read at.
        clock: Arc<dyn Clock>,
    },
}

/// The trees of the node that are served from the read path, by digest, and the sources (by the
/// path of each under the node's mount) that hold each.
pub(in crate::server) struct ServedTrees {
    reads: Reads,
    entries: Arc<dyn EntryStore>,
    store: Arc<InProcStore>,
    committer: Arc<Committer>,
    /// Set once the trees are handed over ([`ServedTrees::hand_over`]).
    handed: AtomicBool,
    /// Set from the hand-over until its first let-go of the store's entries has ended.
    letting_go: Arc<AtomicBool>,
    /// The counts of the entries left on the volume that the takes of the write role made
    /// ([`ServedTrees::took_over`]): how many have ended.
    counts: tokio::sync::watch::Sender<u64>,
    engine: Arc<dyn Engine>,
    upstream: Arc<dyn Upstream>,
    admission: Admission,
    fetch: Arc<Fetch>,
    #[cfg(target_os = "linux")]
    touches: Arc<FirstTouch>,
    clock: Arc<dyn Clock>,
    /// What a mount waits on for its turn (`reserve.rs`).
    timer: Arc<dyn Timer>,
    runtime: tokio::runtime::Handle,
    #[cfg(target_os = "linux")]
    lists: Arc<lists::Lists>,
    /// The jobs whose trees are admitted as one request (`jobs.rs`).
    #[cfg(target_os = "linux")]
    jobs: jobs::Jobs,
    plan: PlanConfig,
    state: Arc<Mutex<State>>,
    next: AtomicU64,
}

/// What the module knows, under one lock.
#[derive(Default)]
struct State {
    trees: HashMap<TreeDigest, Known>,
    /// The tree of each source, by the source's path.
    at: BTreeMap<String, TreeDigest>,
    /// The sources failed, by path, with the cause, until they are released.
    failed: BTreeMap<String, &'static str>,
}

/// A tree the provider read the L2 list of, and the sources that hold it.
struct Known {
    list: Arc<TreeListL2<Vec<u8>>>,
    paths: BTreeSet<String>,
    session: Option<Arc<Session>>,
    /// When the provider's Prepare of the tree was taken, on the clock: what a session's first
    /// served read is timed from.
    prepared_ms: u64,
    /// Held while a session of the tree is being opened, so two sources of the tree opening it
    /// at once open one session (one hold of each pack, one reservation).
    opening: Arc<tokio::sync::Mutex<()>>,
}

/// The lock of a mutex whose data stays consistent across a panic of its holder.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The reference a tree is opened under: its digest in hex.
#[cfg(target_os = "linux")]
fn tree_ref(digest: &TreeDigest) -> TreeRef {
    TreeRef(digest.to_string())
}

/// The spec of pack `pack` of `list`, as the server makes it for an `open-pack`, so Prepare's
/// ensures and the mount's waits name one fill.
fn spec_of(list: &Arc<TreeListL2<Vec<u8>>>, pack: u32) -> Option<PackSpec> {
    let record = list.pack_record(pack)?;
    let root = list.pack_root(pack)?;
    Some(PackSpec {
        id: PackId {
            key: record.key,
            root,
        },
        size: record.pack_size,
        digests: Some(PackDigests {
            list: list.clone() as Arc<dyn ListL2>,
            pack,
        }),
    })
}

/// The bytes `list` holds, in a sealed memfd: the file the tree's image is mapped from. Sealed
/// against writes, shrinking and growing, so its mapping never faults.
#[cfg(target_os = "linux")]
fn image_file(list: &TreeListL2<Vec<u8>>) -> std::io::Result<std::fs::File> {
    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    let fd = rustix::fs::memfd_create("tierstore-tree-list", flags)?;
    let mut file = std::fs::File::from(fd);
    file.write_all(list.bytes())?;
    let seals = SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL;
    rustix::fs::fcntl_add_seals(&file, seals)?;
    Ok(file)
}

/// Why the image of a tree's list could not be opened (`error`): the file could not be read or
/// mapped ([`ServeError::Image`], which may pass), or the list is not an image of the tree
/// ([`ServeError::List`]).
#[cfg(target_os = "linux")]
fn image_error(error: TreeError) -> ServeError {
    match error {
        TreeError::Io { .. } => ServeError::Image(error.to_string()),
        other => ServeError::List(other.to_string()),
    }
}

/// What a session reads its tree's packs through ([`Reads`]).
enum Reader {
    /// The tree opened through the session's mount client, which holds its packs.
    #[cfg(target_os = "linux")]
    Mount {
        tree: Arc<Tree>,
        _client: PackClient,
    },
    /// The tree whose packs' entries this process holds and reads.
    #[cfg(any(target_os = "macos", test))]
    InProcess(Arc<InProcTree>),
}

impl Reader {
    /// Whether the tree is lost (4.6).
    fn is_lost(&self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::Mount { tree, .. } => tree.is_lost(),
            #[cfg(any(target_os = "macos", test))]
            Self::InProcess(tree) => tree.is_lost(),
        }
    }

    /// What resolves once the tree is lost.
    fn lost(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Mount { tree, .. } => {
                let tree = tree.clone();
                Box::pin(async move { tree.lost().await })
            }
            // Not the tree: its holds go with the session, not with the watch's task.
            #[cfg(any(target_os = "macos", test))]
            Self::InProcess(tree) => Box::pin(tree.lost()),
        }
    }
}

/// The served session of one tree: its reader, its reservation and what Prepare asked.
pub(in crate::server) struct Session {
    reader: Reader,
    client: ClientId,
    entries: Arc<dyn EntryStore>,
    fetch: Arc<Fetch>,
    /// The runs Prepare ensured, by pack; empty until it has, and for a tree Prepare fetches
    /// nothing of.
    planned: Mutex<Vec<(PackId, Vec<CellRun>)>>,
    /// Set once every cell Prepare ensured was found present.
    prepared: AtomicBool,
    _reserved: reserve::Held,
    watch: tokio::task::AbortHandle,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.watch.abort();
    }
}

impl Session {
    /// The tree opened through the mount protocol, if the session reads through it (the FUSE
    /// front).
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn tree(&self) -> Option<&Arc<Tree>> {
        match &self.reader {
            Reader::Mount { tree, .. } => Some(tree),
            #[cfg(test)]
            Reader::InProcess(_) => None,
        }
    }

    /// Whether the tree is lost (4.6): every read of it is `EIO` until the session goes.
    pub(in crate::server) fn is_lost(&self) -> bool {
        self.reader.is_lost()
    }

    /// Reads at most `size` bytes at `offset` of the file `node` of the tree in this process
    /// ([`InProcTree::read`]): the read of the NFS front (5.6), which waits for the cells that are
    /// not ready, and is counted as parked ([`Session::parked`]) if it has to.
    ///
    /// # Errors
    /// What [`InProcTree::read`] gives; [`ReadFailure::Unreadable`] for a session that reads
    /// through the mount protocol.
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server) async fn read(
        &self,
        node: NodeIndex,
        offset: u64,
        size: u64,
    ) -> Result<Vec<u8>, ReadFailure> {
        match &self.reader {
            Reader::InProcess(tree) => tree.read(node, offset, size, || self.parked()).await,
            #[cfg(target_os = "linux")]
            Reader::Mount { .. } => Err(ReadFailure::Unreadable(node)),
        }
    }

    /// Whether every cell Prepare ensured is present: true for a tree Prepare asked nothing of.
    fn prepare_done(&self) -> bool {
        if self.prepared.load(Ordering::SeqCst) {
            return true;
        }
        let planned = lock(&self.planned);
        let done = planned.iter().all(|(pack, runs)| {
            self.entries.get(pack).is_some_and(|entry| {
                runs.iter().flat_map(|run| run.cells()).all(|cell| {
                    entry.state().load(cell).and_then(|byte| byte.state())
                        == Some(CellState::Present)
                })
            })
        });
        if done {
            self.prepared.store(true, Ordering::SeqCst);
        }
        done
    }

    /// A read of the tree parked for its cells: counted in `launch_before_ready_total` while
    /// Prepare has not made its cells present (the reader started before Prepare was done).
    pub(in crate::server) fn parked(&self) {
        if !self.prepare_done() {
            self.fetch.launch_before_ready_total.inc(());
        }
    }
}

/// Fails every source of `digest` with [`TREE_LOST_CAUSE`]: its tree is lost.
fn fail_tree(state: &Mutex<State>, digest: &TreeDigest, fetch: &Fetch) {
    let mut state = lock(state);
    let paths: Vec<String> = state
        .trees
        .get(digest)
        .map(|known| known.paths.iter().cloned().collect())
        .unwrap_or_default();
    for path in &paths {
        state.failed.insert(path.clone(), TREE_LOST_CAUSE);
    }
    drop(state);
    fetch.store_pack_lost_total.inc(PackLostPhase::MidJob);
    tracing::warn!(
        "tierstore: the tree {digest} is lost (no copy of a pack could be read): {} sources \
         failed with the cause {TREE_LOST_CAUSE}",
        paths.len()
    );
}

impl ServedTrees {
    /// The trees served over `parts` through the mount protocol (the FUSE front), with the
    /// server started on its runtime.
    ///
    /// # Errors
    /// [`ServeError::Server`] if the server's epoch could not be drawn.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn new(parts: ServedParts) -> Result<Self, ServeError> {
        let epoch = random_epoch().map_err(|error| ServeError::Server(error.to_string()))?;
        let lists = Arc::new(lists::Lists::default());
        let server = MountServer::new(
            Parts {
                store: parts.entries.clone(),
                engine: parts.engine.clone(),
                trees: lists.clone(),
                counters: Arc::new(connect::Mapper),
            },
            epoch,
            ServerConfig::default(),
        );
        Ok(Self {
            lists,
            ..Self::over(Reads::Mount(server), parts)
        })
    }

    /// The trees served over `parts` in this process (the NFS front, 5.6).
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server) fn in_process(parts: ServedParts) -> Self {
        let reads = Reads::InProcess {
            store: parts.store.clone(),
            clock: parts.clock.clone(),
        };
        Self::over(reads, parts)
    }

    /// The trees served over `parts`, read as `reads` says.
    fn over(reads: Reads, parts: ServedParts) -> Self {
        Self {
            reads,
            entries: parts.entries,
            store: parts.store,
            committer: parts.committer,
            handed: AtomicBool::new(false),
            letting_go: Arc::default(),
            counts: tokio::sync::watch::Sender::new(0),
            engine: parts.engine,
            upstream: parts.upstream,
            admission: parts.admission,
            fetch: parts.fetch,
            #[cfg(target_os = "linux")]
            touches: parts.touches,
            clock: parts.clock,
            timer: Arc::new(Waits::new()),
            runtime: parts.runtime,
            #[cfg(target_os = "linux")]
            lists: Arc::default(),
            #[cfg(target_os = "linux")]
            jobs: jobs::Jobs::default(),
            plan: PlanConfig::default(),
            state: Arc::new(Mutex::new(State::default())),
            next: AtomicU64::new(0),
        }
    }

    /// Records that the source at `path` holds the tree `digest`, whose L2 list is `list`, as the
    /// provider placed it: a failure of the source from before is forgotten. The Prepare is stamped
    /// on the clock for a tree not known yet, or one whose session was lost.
    pub(in crate::server) fn known(
        &self,
        digest: TreeDigest,
        path: &str,
        list: Arc<TreeListL2<Vec<u8>>>,
    ) {
        let mut state = lock(&self.state);
        state.failed.remove(path);
        if let Some(old) = state.at.insert(path.to_owned(), digest)
            && old != digest
        {
            self.forget(&mut state, &old, path);
        }
        let now = self.clock.now_ms();
        let known = state.trees.entry(digest).or_insert_with(|| Known {
            list: list.clone(),
            paths: BTreeSet::new(),
            session: None,
            prepared_ms: now,
            opening: Arc::default(),
        });
        if known.session.as_ref().is_some_and(|s| s.is_lost()) {
            known.prepared_ms = now;
        }
        known.paths.insert(path.to_owned());
        #[cfg(target_os = "linux")]
        self.lists.add(tree_ref(&digest), known.list.clone());
    }

    /// Records, as [`ServedTrees::known`] does, that the source at `path` holds the tree `digest`
    /// whose L2 list is `list`, unless the source is known already or `placed`, asked under the
    /// lock of the record, says the tree is no longer placed there: a tree the process before this
    /// one placed, found after a hand-over (`provider/serving.rs`), never replaces what a
    /// preparation of this process recorded meanwhile, and a release that forgets the source once
    /// its placement is gone leaves nothing of it. Whether it was recorded.
    pub(in crate::server) fn inherited(
        &self,
        (digest, path): (TreeDigest, &str),
        list: Arc<TreeListL2<Vec<u8>>>,
        placed: impl FnOnce() -> bool,
    ) -> bool {
        let mut state = lock(&self.state);
        if state.at.contains_key(path) || !placed() {
            return false;
        }
        state.at.insert(path.to_owned(), digest);
        // No Prepare of this process: a first served read is timed from now.
        let now = self.clock.now_ms();
        let known = state.trees.entry(digest).or_insert_with(|| Known {
            list,
            paths: BTreeSet::new(),
            session: None,
            prepared_ms: now,
            opening: Arc::default(),
        });
        known.paths.insert(path.to_owned());
        #[cfg(target_os = "linux")]
        self.lists.add(tree_ref(&digest), known.list.clone());
        true
    }

    /// Drops `path` from the holders of `digest`, and the tree once nobody holds it.
    fn forget(&self, state: &mut State, digest: &TreeDigest, path: &str) {
        let gone = state.trees.get_mut(digest).is_some_and(|known| {
            known.paths.remove(path);
            known.paths.is_empty()
        });
        if gone {
            state.trees.remove(digest);
            #[cfg(target_os = "linux")]
            self.lists.remove(&tree_ref(digest));
        }
    }

    /// Whether the provider read the L2 list of the tree of the source at `path`.
    pub(in crate::server) fn holds(&self, path: &str) -> bool {
        lock(&self.state).at.contains_key(path)
    }

    /// The tree of the source at `path`, if the provider read its L2 list.
    pub(in crate::server) fn tree_at(&self, path: &str) -> Option<TreeDigest> {
        lock(&self.state).at.get(path).copied()
    }

    /// Whether the source at `path` holds a tree the provider read the L2 list of whose session is
    /// not open, and the source is not failed: the first open of one of its files opens the
    /// session ([`ServedTrees::open`]). Never once the trees are handed over
    /// ([`ServedTrees::hand_over`]): no session is opened again, and the file is read through the
    /// cache, as a file of a tree the read path does not serve.
    pub(in crate::server) fn unopened(&self, path: &str) -> bool {
        let state = lock(&self.state);
        if self.is_handed() || state.failed.contains_key(path) {
            return false;
        }
        state
            .at
            .get(path)
            .and_then(|digest| state.trees.get(digest))
            .is_some_and(|known| known.session.is_none())
    }

    /// [`ServedTrees::open_for`] for a tree that is a job of its own.
    #[cfg(test)]
    pub(in crate::server) async fn open(
        &self,
        digest: &TreeDigest,
    ) -> Result<Arc<Session>, ServeError> {
        self.open_for(digest, None).await
    }

    /// The session of the tree `digest` for the source at `path` (none: a tree that is a job of
    /// its own): the one open, unless its tree is lost, or a new one, with every pack of the tree
    /// opened (held) and its bytes reserved; through the mount protocol, once its mount is
    /// admitted as a whole, with the other trees of its job on Linux (`reserve.rs`, `jobs.rs`). A
    /// mount waits for another mount of the tree, and for its admission, until its deadline at
    /// most.
    ///
    /// # Errors
    /// [`ServeError::Unknown`] for a tree no source holds; [`ServeError::Refused`] when the
    /// admission refuses the tree's bytes; `ServeError::Admit` when the resource manager refuses
    /// the mount; [`ServeError::Open`] when another mount of the tree was still opening it at the
    /// deadline; [`ServeError::Handed`] once the trees are handed over, with a session of this
    /// instance kept by none of them; what opening the tree gives.
    pub(in crate::server) async fn open_for(
        &self,
        digest: &TreeDigest,
        path: Option<&str>,
    ) -> Result<Arc<Session>, ServeError> {
        self.refuse_handed()?;
        let opening = {
            let state = lock(&self.state);
            let known = state
                .trees
                .get(digest)
                .ok_or(ServeError::Unknown(*digest))?;
            if let Some(session) = known.session.as_ref().filter(|s| !s.is_lost()) {
                return Ok(session.clone());
            }
            known.opening.clone()
        };
        // One opening of the tree at a time: one that waited finds the session made. A mount
        // waits for that and for room until its deadline at most (`reserve.rs`).
        let deadline = self.deadline();
        let _opening = self.opening(&opening, deadline).await?;
        let (list, prepared_ms) = {
            let state = lock(&self.state);
            let known = state
                .trees
                .get(digest)
                .ok_or(ServeError::Unknown(*digest))?;
            if let Some(session) = known.session.as_ref().filter(|s| !s.is_lost()) {
                return Ok(session.clone());
            }
            (known.list.clone(), known.prepared_ms)
        };
        let times = (prepared_ms, deadline);
        let session = Arc::new(self.session(digest, &list, times, path).await?);
        let mut state = lock(&self.state);
        // A hand-over while the session was opened found no session to end (it is set under this
        // lock): the session ends with this drop (its client hangs up), and the entries it opened
        // are let go by the next let-go.
        self.refuse_handed()?;
        let known = state
            .trees
            .get_mut(digest)
            .ok_or(ServeError::Unknown(*digest))?;
        // Another `open` of the tree may have made one meanwhile: the first one stays.
        match known.session.as_ref().filter(|s| !s.is_lost()) {
            Some(first) => Ok(first.clone()),
            None => {
                known.session = Some(session.clone());
                Ok(session)
            }
        }
    }

    /// A new session of a tree of folder records mounted lazily (`treefs/core/lazy.rs`), which has
    /// no L2 list: it reads the tree's records and files as whole objects (`served/objects.rs`),
    /// under a holder and a client of its own, as a tree's session does.
    ///
    /// # Errors
    /// [`ServeError::Handed`] once the trees are handed over: this instance opens no session.
    pub(in crate::server) fn objects(&self) -> Result<ObjectSession, ServeError> {
        self.refuse_handed()?;
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let parts = objects::ObjectParts {
            upstream: self.upstream.clone(),
            engine: self.engine.clone(),
            store: self.store.clone(),
            admission: self.admission.clone(),
            clock: self.clock.clone(),
        };
        Ok(ObjectSession::new(
            parts,
            HolderId(FIRST_HOLDER + n),
            ClientId(TREE_CLIENT | n),
        ))
    }

    /// A new session of `digest`, whose list is `list` and whose Prepare was taken at
    /// `prepared_ms` (the FUSE front's trees time their first served read from it), whose mount
    /// waits for its turn until `deadline` at most.
    async fn session(
        &self,
        digest: &TreeDigest,
        list: &Arc<TreeListL2<Vec<u8>>>,
        (prepared_ms, deadline): (u64, u64),
        path: Option<&str>,
    ) -> Result<Session, ServeError> {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let (holder, client) = (HolderId(FIRST_HOLDER + n), ClientId(TREE_CLIENT | n));
        let (reader, reserved) = match &self.reads {
            #[cfg(target_os = "linux")]
            Reads::Mount(server) => {
                let times = (prepared_ms, deadline);
                let job = path.map(jobs::job_of);
                self.mounted(server, digest, list, (holder, client), times, job)
                    .await?
            }
            #[cfg(any(target_os = "macos", test))]
            Reads::InProcess { store, clock } => {
                // The reads in this process count no first touches: nothing is timed from it.
                let _ = (prepared_ms, path);
                self.in_process_tree(list, (store, clock), (holder, client), deadline)
                    .await?
            }
        };
        let watch = {
            let (lost, state, fetch, digest) = (
                reader.lost(),
                self.state.clone(),
                self.fetch.clone(),
                *digest,
            );
            self.runtime.spawn(async move {
                lost.await;
                fail_tree(&state, &digest, &fetch);
            })
        };
        Ok(Session {
            reader,
            client,
            entries: self.entries.clone(),
            fetch: self.fetch.clone(),
            planned: Mutex::new(Vec::new()),
            prepared: AtomicBool::new(false),
            _reserved: reserved,
            watch: watch.abort_handle(),
        })
    }

    /// The tree `digest`, whose list is `list`, opened through the mount protocol by a client of
    /// `holder` for `client`, counting its first touches from the Prepare at `prepared_ms`, once
    /// its mount is admitted as a whole, waiting until `deadline` at most (`reserve.rs`).
    #[cfg(target_os = "linux")]
    async fn mounted(
        &self,
        server: &MountServer,
        digest: &TreeDigest,
        list: &Arc<TreeListL2<Vec<u8>>>,
        (holder, client): (HolderId, ClientId),
        (prepared_ms, deadline): (u64, u64),
        job: Option<&str>,
    ) -> Result<(Reader, reserve::Held), ServeError> {
        let file = image_file(list).map_err(|error| ServeError::Image(error.to_string()))?;
        let image =
            Image::open(file, list.tree_id(), ImageOptions::default()).map_err(image_error)?;
        let holds = reserve::holds_of(list);
        let (reserved, pool) = self.admit_mount(holds, holder, (deadline, job)).await?;
        let pack_client = PackClient::start(
            holder,
            Arc::new(connect::InProcess {
                runtime: self.runtime.clone(),
                server: server.clone(),
            }),
            Arc::new(TokioTimer),
            ClientConfig::default(),
        )
        .map_err(|error| ServeError::Open(error.to_string()))?;
        let config = TreeConfig {
            tree: tree_ref(digest),
            client,
        };
        let opened = Tree::open(image, &pack_client, config).await;
        // What the pool holds past the opens goes back to the budgets.
        drop(pool);
        let tree = opened
            .map_err(|error| ServeError::Open(error.to_string()))?
            .with_touch_metrics(TouchMetrics {
                families: self.touches.clone(),
                clock: self.clock.clone(),
                prepared_ms,
            })
            .with_recency(Recency {
                entries: self.entries.clone(),
                clock: self.clock.clone(),
            });
        let reader = Reader::Mount {
            tree: Arc::new(tree),
            _client: pack_client,
        };
        Ok((reader, reserved))
    }

    /// The tree of `list` with every pack's entry opened in the store and held by `holder`, read
    /// for `client` at `clock`, once it is admitted as a whole, waiting until `deadline` at most
    /// (`reserve.rs`): its bytes, and the descriptors and memory of every pack's entry, which its
    /// opens draw on. The entries are opened in the work lane of the blocking calls.
    #[cfg(any(target_os = "macos", test))]
    async fn in_process_tree(
        &self,
        list: &Arc<TreeListL2<Vec<u8>>>,
        (store, clock): (&Arc<InProcStore>, &Arc<dyn Clock>),
        (holder, client): (HolderId, ClientId),
        deadline: u64,
    ) -> Result<(Reader, reserve::Held), ServeError> {
        let sizes: Vec<u64> = (0..list.pack_count())
            .filter_map(|pack| list.pack_record(pack))
            .map(|record| record.pack_size)
            .collect();
        let (reserved, pool) = self.admit_tree(&sizes, (holder, 0), deadline).await?;
        let parts = in_process::TreeParts {
            list: list.clone(),
            store: store.clone(),
            engine: self.engine.clone(),
            clock: clock.clone(),
            holder,
            client,
        };
        let opened = crate::blocking::work(move || InProcTree::open(parts)).await;
        // What the pool holds past the opens goes back to the budgets.
        drop(pool);
        let tree = opened
            .map_err(|error| ServeError::Open(error.to_string()))?
            .map_err(ServeError::Open)?;
        Ok((Reader::InProcess(Arc::new(tree)), reserved))
    }

    /// Prepare of the tree `digest` through `session` (6): the planner over the list's ranges,
    /// then one ensure at class `prepare` per run it gives, in its order (shared packs first);
    /// how many ensures. It does not wait for the cells. A pack whose planned cells the store
    /// holds ready already is not ensured ([`ServedTrees::ready_here`]): its ensure would only
    /// `LOCATE` it in the cold store. A session Prepare already asked of (a second source of the
    /// tree) asks nothing again; one that found every planned cell ready asked nothing, and its
    /// session counts as prepared ([`Session::prepare_done`]).
    pub(in crate::server) fn prepare(&self, digest: &TreeDigest, session: &Session) -> usize {
        if session.prepared.load(Ordering::SeqCst) || !lock(&session.planned).is_empty() {
            return 0;
        }
        let Some(list) = lock(&self.state).trees.get(digest).map(|k| k.list.clone()) else {
            return 0;
        };
        let needed: Vec<Needed> = list
            .ranges()
            .map(|range| Needed {
                pack: range.pack,
                range: ByteRange {
                    offset: range.offset,
                    len: range.len,
                },
            })
            .collect();
        let media = BTreeMap::new();
        let input = PlanInput {
            list: &*list,
            needed: &needed,
            media: &media,
            backlog: Backlog::default(),
        };
        let planned = match plan(&input, &self.plan) {
            Ok(planned) => planned,
            Err(error) => {
                tracing::warn!("tierstore: Prepare of the tree {digest} planned nothing: {error}");
                return 0;
            }
        };
        let specs: Vec<(PackSpec, &tierstore_plan::plan::Ensure)> = planned
            .ensures
            .iter()
            .filter_map(|ensure| Some((spec_of(&list, ensure.pack)?, ensure)))
            .filter(|(spec, ensure)| !self.ready_here(spec, &ensure.runs))
            .collect();
        // What is asked is known before it is asked: a read that parks meanwhile counts.
        let mut asked: BTreeMap<u32, (PackId, Vec<CellRun>)> = BTreeMap::new();
        for (spec, ensure) in &specs {
            asked
                .entry(ensure.pack)
                .or_insert_with(|| (spec.id.clone(), Vec::new()))
                .1
                .extend_from_slice(&ensure.runs);
        }
        *lock(&session.planned) = asked.into_values().collect();
        for (spec, ensure) in &specs {
            self.engine.ensure(
                spec,
                &ensure.runs,
                Class::Prepare,
                session.client,
                ensure.rank,
            );
        }
        specs.len()
    }

    /// Whether the store's entry of the pack `spec` holds every cell of `runs` servable now. Such a
    /// pack needs nothing of the cold store for the job: its bytes are here and were verified
    /// against the list's cell digests when published, and the session holds its entry. A cell
    /// that is absent, `recheck`, being evicted or fetched makes the pack not ready, so its
    /// ensure fetches or settles it as before. A cell the evictor takes later is read on demand.
    fn ready_here(&self, spec: &PackSpec, runs: &[CellRun]) -> bool {
        self.entries.get(&spec.id).is_some_and(|entry| {
            let state = entry.state();
            runs.iter().all(|run| state.ready(*run))
        })
    }

    /// The session that serves the source at `path`, if its tree's is open.
    pub(in crate::server) fn at(&self, path: &str) -> Option<Arc<Session>> {
        let state = lock(&self.state);
        let digest = state.at.get(path)?;
        state.trees.get(digest)?.session.clone()
    }

    /// The cause the source at `path` was failed with, if it was.
    pub(in crate::server) fn failed(&self, path: &str) -> Option<&'static str> {
        lock(&self.state).failed.get(path).copied()
    }

    /// Releases the source at `path`: its failure is forgotten, and its tree, once no other
    /// source holds it, with its session (whose holds go once no read of it holds it either).
    /// Whether the source was known.
    pub(in crate::server) fn release(&self, path: &str) -> bool {
        let mut state = lock(&self.state);
        state.failed.remove(path);
        let Some(digest) = state.at.remove(path) else {
            return false;
        };
        self.forget(&mut state, &digest, path);
        true
    }

    /// Asks `room` before a tree is refused for `enospc` ([`Admission::share_room`]): once only,
    /// whether this call attached it.
    pub(in crate::server) fn share_room(&self, room: Room) -> bool {
        self.admission.share_room(room)
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "served/held_tests.rs"]
mod held_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "served/image_tests.rs"]
mod image_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "served/prepare_held_tests.rs"]
mod prepare_held_tests;
#[cfg(test)]
#[path = "served/prepare_tests.rs"]
mod prepare_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "served/recency_tests.rs"]
mod recency_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "served/reserve_tests.rs"]
mod reserve_tests;
#[cfg(test)]
pub(in crate::server) mod testing;
