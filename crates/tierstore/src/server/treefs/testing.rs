//! Fixtures of the tests of the file system: trees written as manifests and a pack, an upstream
//! that holds them, the node's cache over that upstream, and a core that calls the cache in the
//! process, as the `fs` interface's does.
//!
//! The core's fills reach the [`Upstream`] as the cache's reads of it: a fill of a manifest is the
//! cache's HEAD of `cas/l/<sha256>` (then its GET), and a fill of a blob the cache's GET of the
//! blob's bytes in the pack (or of `cas/l/<sha256>`, for a file that is not packed). The upstream
//! keeps each in the words the core asks it with ([`Upstream::asked`]), paces them where a test
//! asks it to, and fails those a test names. What the core asks of the cache alone (pins,
//! placements, reports) is the cache's, and a test looks at the cache ([`Rig::node`]).

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::io::IoSliceMut;
use std::io::Write as _;
#[cfg(target_os = "linux")]
use std::mem::MaybeUninit;
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt as _;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_os = "linux")]
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
use sha2::{Digest as _, Sha256};
use tierstore_testkit::dir::TestDir;
use tokio::runtime::{Handle, Runtime};

use crate::{
    Backend, ByteRange, Clock, Error, Mono, TestClock, TreeDigest, flatten, is_tree_list_v2,
};

use super::config::FsSettings;
use super::core::{Core, Errno, Settings, Unread};
use super::fills::Calls;
use super::in_process::InProcess;
use super::locked;
use super::table::TreeTable;
use super::tree::Tree;
use crate::server::local_cache::testing::FakeDisk;
use crate::server::local_cache::tree_testing::blob_path;
use crate::server::local_cache::{CacheConfig, LocalCache};

pub(in crate::server::treefs) use super::testing_image::{image_bytes, image_named};
pub(in crate::server) use super::testing_upstream::Upstream;

/// The digest of `bytes` as hex.
pub(in crate::server) fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The key of the pack the packed files of a [`Built`] are in.
pub(in crate::server) const PACK: &str = "packs/one";

/// Where the first file of the pack begins: what comes before it is no file's.
pub(in crate::server) const PACK_START: u64 = 4096;

/// A tree to write.
#[derive(Clone)]
pub(in crate::server) enum Node {
    /// A file; `packed` gives it a source inside the pack [`PACK`], else it is the object
    /// `cas/l/<sha256>`.
    File {
        content: Vec<u8>,
        exec: bool,
        packed: bool,
    },
    Dir(Vec<(String, Node)>),
    Link(String),
}

/// A file of `content`, not executable, packed.
pub(in crate::server) fn file(content: &[u8]) -> Node {
    Node::File {
        content: content.to_vec(),
        exec: false,
        packed: true,
    }
}

/// A directory of `children`.
pub(in crate::server) fn dir(children: Vec<(&str, Node)>) -> Node {
    Node::Dir(
        children
            .into_iter()
            .map(|(n, c)| (n.to_owned(), c))
            .collect(),
    )
}

/// The manifests, blobs and pack a tree is made of.
#[derive(Default)]
pub(in crate::server) struct Built {
    /// The digest of the root manifest.
    pub root: String,
    pub manifests: HashMap<String, Vec<u8>>,
    pub blobs: HashMap<String, Vec<u8>>,
    /// The bytes of the pack [`PACK`]: [`PACK_START`] bytes of no file, then each packed blob
    /// once, in the order they were first written.
    pub pack: Vec<u8>,
    /// Where each packed blob begins in the pack, by digest.
    pub offsets: HashMap<String, u64>,
}

impl Built {
    /// Writes the tree whose root holds `children`.
    pub(in crate::server) fn of(children: Vec<(&str, Node)>) -> Self {
        let mut built = Self::default();
        let children: Vec<(String, Node)> = children
            .into_iter()
            .map(|(n, c)| (n.to_owned(), c))
            .collect();
        built.root = built.manifest(&children);
        built
    }

    /// Adds the tree whose root holds `children` beside the others; the digest of its root.
    pub(in crate::server) fn add_tree(&mut self, children: Vec<(&str, Node)>) -> String {
        let children: Vec<(String, Node)> = children
            .into_iter()
            .map(|(n, c)| (n.to_owned(), c))
            .collect();
        self.manifest(&children)
    }

    /// Where the blob `content`, of the digest `digest`, is in the pack: put at its end the first
    /// time.
    fn packed(&mut self, digest: &str, content: &[u8]) -> u64 {
        if let Some(offset) = self.offsets.get(digest) {
            return *offset;
        }
        if self.pack.is_empty() {
            self.pack = vec![0; usize::try_from(PACK_START).unwrap()];
        }
        let offset = self.pack.len() as u64;
        self.pack.extend_from_slice(content);
        let _ = self.offsets.insert(digest.to_owned(), offset);
        offset
    }

    fn manifest(&mut self, children: &[(String, Node)]) -> String {
        let mut sorted = children.to_vec();
        sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let mut items = Vec::new();
        for (name, child) in &sorted {
            let item = match child {
                Node::Dir(grandchildren) => {
                    let digest = self.manifest(grandchildren);
                    let size = self.manifests[&digest].len();
                    serde_json::json!({"name": name, "kind": "dir", "sha256": digest, "size": size})
                }
                Node::File {
                    content,
                    exec,
                    packed,
                } => {
                    let digest = sha(content);
                    let _ = self.blobs.insert(digest.clone(), content.clone());
                    let mut item = serde_json::json!({
                        "name": name, "kind": "file", "sha256": digest, "size": content.len(),
                        "exec": exec,
                    });
                    if *packed && !content.is_empty() {
                        let offset = self.packed(&digest, content);
                        item["source"] = serde_json::json!({"key": PACK, "offset": offset});
                    }
                    item
                }
                Node::Link(target) => {
                    serde_json::json!({"name": name, "kind": "symlink", "target": target})
                }
            };
            items.push(item);
        }
        let bytes = serde_json::to_vec(&serde_json::json!({"v": 1, "children": items})).unwrap();
        let digest = sha(&bytes);
        let _ = self.manifests.insert(digest.clone(), bytes);
        digest
    }

    /// The objects the upstream holds for these: each manifest and each file as
    /// `cas/l/<sha256>`, and the pack.
    pub(in crate::server::treefs) fn objects(&self) -> Vec<(String, &[u8])> {
        let mut objects: Vec<(String, &[u8])> = Vec::new();
        for (digest, bytes) in self.manifests.iter().chain(&self.blobs) {
            objects.push((format!("cas/l/{digest}"), bytes.as_slice()));
        }
        if !self.pack.is_empty() {
            objects.push((PACK.to_owned(), self.pack.as_slice()));
        }
        objects
    }
}

/// A runtime the cache's work runs on, shut down without waiting when dropped, so that a rig made
/// in a test that is itself async may be dropped there.
pub(in crate::server) struct Work(Option<Runtime>);

impl Work {
    fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        Self(Some(runtime))
    }

    /// The handle of the runtime.
    pub(in crate::server) fn handle(&self) -> tokio::runtime::Handle {
        self.0.as_ref().unwrap().handle().clone()
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.0
            .take()
            .into_iter()
            .for_each(tokio::runtime::Runtime::shutdown_background);
    }
}

/// The node's cache, over an [`Upstream`], in the directory `cache` of `dir`, opened on `work`.
fn node_cache(cache: &Path, upstream: &Arc<Upstream>, work: &Work) -> LocalCache {
    let mut config = CacheConfig::new(cache, 1 << 30, vec![("cas/".to_owned(), true)]);
    crate::server::local_cache::testing::never_expires(&mut config);
    let backend: Arc<dyn Backend> = upstream.clone();
    let handle = work.handle();
    let _entered = handle.enter();
    LocalCache::open(
        config,
        backend,
        Arc::new(FakeDisk::new()),
        Arc::new(TestClock::new()),
    )
    .unwrap()
}

/// A core over the node's cache, called in the process, in scratch directories.
pub(in crate::server) struct Rig {
    pub core: Arc<Core>,
    pub upstream: Arc<Upstream>,
    /// The node's cache, which the core calls.
    pub node: LocalCache,
    /// The clock of the core, which only the test moves.
    pub clock: Arc<Mono>,
    pub cache: PathBuf,
    pub runtime: PathBuf,
    pub mountpoint: PathBuf,
    /// The runtime the work of the cache runs on.
    pub work: Work,
    /// Last: the directories go after everything that is in them.
    pub dir: TestDir,
}

impl Rig {
    /// Settings of the file system over the scratch directories of the rig: the mount point, the
    /// runtime directory, the sockets and the cache.
    pub(in crate::server::treefs) fn settings(&self) -> FsSettings {
        FsSettings {
            mountpoint: self.mountpoint.clone(),
            runtime_dir: self.runtime.clone(),
            control_socket: self.dir.path().join("control.sock"),
            client_group: std::fs::metadata(&self.runtime).unwrap().gid(),
            owner: (
                rustix::process::geteuid().as_raw(),
                rustix::process::getegid().as_raw(),
            ),
            cache_path: self.cache.clone(),
            fetch_timeout: Duration::from_secs(5),
            threads: 4,
            handoff_wait: Duration::from_secs(30),
            recover_wait: Duration::from_secs(30),
            tree_idle: TREE_IDLE,
            tree_list_ram_bytes: TREE_LIST_RAM,
            allow_other: false,
            nfs: crate::server::treefs::nfs::config::NfsSettings::default(),
            put: None,
        }
    }

    /// The node's cache, and no tree store, as a start of the file system calls them.
    pub(in crate::server::treefs) fn calls(&self) -> Calls {
        Calls {
            cache: self.node.clone(),
            trees: None,
            runtime: self.work.handle(),
        }
    }

    /// What a core of the rig calls: the node's cache, each request waiting at most 30 seconds,
    /// with no pause between the core's tries.
    pub(in crate::server::treefs) fn asks(&self) -> Arc<InProcess> {
        self.asks_pausing(Arc::new(|_| {}))
    }

    /// [`Rig::asks`], with the pauses between the core's tries taken by `pause`.
    pub(in crate::server::treefs) fn asks_pausing(
        &self,
        pause: Arc<dyn Fn(Duration) + Send + Sync>,
    ) -> Arc<InProcess> {
        Arc::new(InProcess::new(
            (self.node.clone(), None),
            self.work.handle(),
            Duration::from_secs(30),
            pause,
        ))
    }

    /// The core of the process that takes over from the one of this rig: the generation after
    /// it, over the same table, runtime directory and cache.
    pub(in crate::server::treefs) fn successor(&self) -> Arc<Core> {
        let mut settings = self.core.settings().clone();
        settings.generation += 1;
        let core = Core::new(
            settings,
            self.asks(),
            TreeTable::open(&self.runtime).unwrap(),
        );
        self.reads(&core);
        Arc::new(core)
    }
}

/// Tests that send signals to the process go one at a time: a signal is for every handler.
pub(in crate::server::treefs) static SIGNALS: Mutex<()> = Mutex::new(());

/// How long a tree a lookup attached stays attached with no use, in the rigs.
pub(in crate::server) const TREE_IDLE: Duration = Duration::from_secs(60);

/// The bytes of tree lists a rig keeps mapped, but where a test sets its own (`Rig::capped`).
pub(in crate::server) const TREE_LIST_RAM: u64 = 512 << 20;

/// The owner every entry of the rigs reports.
pub(in crate::server) const OWNER: (u32, u32) = (1234, 5678);

impl Rig {
    /// A rig whose upstream holds `built`.
    pub(in crate::server) fn new(name: &str, built: Built) -> Self {
        Self::owned(name, built, OWNER)
    }

    /// A rig whose entries report `owner`.
    pub(in crate::server) fn owned(name: &str, built: Built, owner: (u32, u32)) -> Self {
        Self::made(name, built, (owner, TREE_LIST_RAM), true)
    }

    /// A rig whose core keeps at most `cap` bytes of tree lists mapped (`fs.tree_list_ram_bytes`).
    pub(in crate::server) fn capped(name: &str, built: Built, cap: u64) -> Self {
        Self::made(name, built, (OWNER, cap), true)
    }

    /// A rig whose core does not count lookups: a frontend with no forget.
    pub(in crate::server) fn uncounted(name: &str, built: Built) -> Self {
        Self::made(name, built, (OWNER, TREE_LIST_RAM), false)
    }

    /// A second core over the same cache, with a table of tree numbers and a runtime directory of
    /// its own: what a restart makes, before it attaches anything.
    pub(in crate::server) fn second_core(&self) -> Arc<Core> {
        let runtime = self.dir.path().join("run2");
        std::fs::create_dir_all(&runtime).unwrap();
        let core = Core::new(
            Settings {
                owner: OWNER,
                cache_path: self.cache.clone(),
                mount_id: "mount-2".to_owned(),
                generation: 1,
                count_lookups: false,
                tree_idle: TREE_IDLE,
                tree_list_ram_bytes: TREE_LIST_RAM,
                clock: Arc::clone(&self.clock) as Arc<dyn Clock>,
            },
            self.asks(),
            TreeTable::create(&runtime).unwrap(),
        );
        self.reads(&core);
        Arc::new(core)
    }

    fn made(
        name: &str,
        built: Built,
        (owner, cap): ((u32, u32), u64),
        count_lookups: bool,
    ) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let cache = dir.path().join("cache");
        let runtime = dir.path().join("run");
        let mountpoint = dir.path().join("mnt");
        for path in [&cache, &runtime, &mountpoint] {
            std::fs::create_dir_all(path).unwrap();
        }
        let upstream = Arc::new(Upstream::new(built));
        let work = Work::new();
        let node = node_cache(&cache, &upstream, &work);
        let clock = Arc::new(Mono::new());
        let asks = Arc::new(InProcess::new(
            (node.clone(), None),
            work.handle(),
            Duration::from_secs(30),
            Arc::new(|_| {}),
        ));
        let core = Arc::new(Core::new(
            Settings {
                owner,
                cache_path: cache.clone(),
                mount_id: "mount-1".to_owned(),
                generation: 1,
                count_lookups,
                tree_idle: TREE_IDLE,
                tree_list_ram_bytes: cap,
                clock: Arc::clone(&clock) as Arc<dyn Clock>,
            },
            asks,
            TreeTable::create(&runtime).unwrap(),
        ));
        read_manifests(&core, &upstream, work.handle());
        Self {
            core,
            upstream,
            node,
            clock,
            cache,
            runtime,
            mountpoint,
            work,
            dir,
        }
    }
}

/// An open of `ino` on `core`: its handle.
pub(in crate::server::treefs) fn open_cached(
    core: &Core,
    ino: u64,
    writing: bool,
) -> Result<u64, Errno> {
    core.open(ino, writing)
}

/// Has `core` read the trees that are no placement's through `upstream`: no tree is attached by
/// its digest, so these are the tests' trees with no location, whose files are the blobs a fill
/// puts in the cache. As the cache's fill of a tree's root manifest was, the read asks the
/// upstream (on `runtime`) for the root, which a test may gate or fail ([`Upstream::asked`]); it
/// then makes the tree of the manifests the upstream's [`Built`] holds. A root the upstream has no
/// manifest of is gone (`ENOENT`), any other failure of the upstream a failure to read (`EIO`).
pub(in crate::server::treefs) fn read_manifests(
    core: &Core,
    upstream: &Arc<Upstream>,
    runtime: Handle,
) {
    let upstream = Arc::clone(upstream);
    let read = move |core: &Core, digest: &TreeDigest| {
        let key = format!("cas/l/{digest}");
        // The cache's fill of an object: a HEAD, then the bytes by range.
        let fetched = {
            let upstream = Arc::clone(&upstream);
            // The caller may be a thread of a runtime of its own (a test of the core under
            // `#[tokio::test]`), which `Handle::block_on` refuses: the fill runs on `runtime` and
            // the calling thread waits on a plain channel.
            let (sent, received) = std::sync::mpsc::channel();
            runtime.spawn(async move {
                let fetched = async {
                    let meta = upstream.head(&key).await?;
                    upstream.get(&key, Some(ByteRange::new(0, meta.size))).await
                };
                let _ = sent.send(fetched.await);
            });
            received.recv().unwrap()
        };
        let cannot = |why: &str| format!("cannot fetch manifest {digest}: {why}");
        match fetched {
            Ok(bytes) if TreeDigest::of(&bytes) == *digest => {}
            Ok(_) => return Err(Unread::Failed(cannot("mismatch"))),
            Err(Error::NotFound(_)) => return Err(Unread::Gone(cannot("upstream 404"))),
            Err(Error::Unavailable(_)) => return Err(Unread::Failed(cannot("upstream 503"))),
            Err(other) => return Err(Unread::Failed(cannot(&other.to_string()))),
        }
        let built = upstream.built.lock().unwrap();
        let root = built.manifests.get(&digest.to_string());
        // A root that is a version 2 tree list is the whole tree, read as a list from the file the
        // cache would hold it in.
        if let Some(bytes) = root.filter(|bytes| is_tree_list_v2(bytes)) {
            let file = blob_path(&core.settings().cache_path, &digest.to_string());
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, bytes).unwrap();
            return core.list_tree(digest, &file);
        }
        let fetch = |wanted: &TreeDigest| {
            built
                .manifests
                .get(&wanted.to_string())
                .cloned()
                .ok_or("no such manifest")
        };
        match flatten(digest, fetch) {
            Ok(entries) => Ok(Tree::new(entries)),
            Err(why) => Err(Unread::Failed(why.to_string())),
        }
    };
    *locked(&core.hooks.read) = Some(Box::new(read));
}

impl Rig {
    /// Has `core` read the trees that are no placement's through the rig's upstream
    /// ([`read_manifests`]).
    pub(in crate::server::treefs) fn reads(&self, core: &Core) {
        read_manifests(core, &self.upstream, self.work.handle());
    }

    /// Attaches the tree whose root manifest is `root` to the core of the rig with no run, as a
    /// lookup of its digest once attached a tree ([`Core::resolve_digest`]); its number.
    pub(in crate::server::treefs) fn attach(&self, root: &str) -> u64 {
        attach_tree(&self.core, root)
    }
}

/// [`Rig::attach`] on `core`, which reads the rig's manifests ([`Rig::reads`]).
pub(in crate::server::treefs) fn attach_tree(core: &Core, root: &str) -> u64 {
    let digest = TreeDigest::from_hex(root).unwrap();
    core.resolve_digest(digest).unwrap()
}

/// A message the fake service manager got: its text, and the descriptors that came with it.
#[cfg(target_os = "linux")]
pub(in crate::server::treefs) struct Message {
    pub text: String,
    pub fds: Vec<OwnedFd>,
}

/// A stand-in for the service manager: a datagram socket that keeps what it is sent, descriptors
/// included, and closes the pipe of a `BARRIER=1` as the manager does when it gets there.
#[cfg(target_os = "linux")]
pub(in crate::server::treefs) struct FakeManager {
    path: PathBuf,
    messages: Arc<Mutex<Vec<Message>>>,
    /// Notified by the receiving thread after each message it keeps.
    arrived: Arc<Condvar>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The room for the ancillary data of a message to the fake manager.
#[cfg(target_os = "linux")]
const ANCILLARY: usize = rustix::cmsg_space!(ScmRights(8), ScmCredentials(1));

/// The text a [`FakeManager`] is sent to end its thread.
#[cfg(target_os = "linux")]
const STOP: &str = "stop the fake manager";

#[cfg(target_os = "linux")]
impl FakeManager {
    /// A manager that listens at `path`.
    pub(in crate::server::treefs) fn start(path: &Path) -> Self {
        let socket = UnixDatagram::bind(path).unwrap();
        // Every message then carries the sender's credentials beside any descriptors, as a real
        // manager's does not, so that the loop below sees an ancillary message it passes over.
        rustix::net::sockopt::set_socket_passcred(&socket, true).unwrap();
        let messages = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&messages);
        let arrived = Arc::new(Condvar::new());
        let announce = Arc::clone(&arrived);
        let thread = std::thread::spawn(move || {
            loop {
                let mut buffer = [0u8; 1024];
                let mut space = [MaybeUninit::uninit(); ANCILLARY];
                let mut control = RecvAncillaryBuffer::new(&mut space);
                let mut iov = [IoSliceMut::new(&mut buffer)];
                let got = recvmsg(&socket, &mut iov, &mut control, RecvFlags::empty()).unwrap();
                let mut fds = Vec::new();
                for message in control.drain() {
                    if let RecvAncillaryMessage::ScmRights(rights) = message {
                        fds.extend(rights);
                    }
                }
                let text = String::from_utf8_lossy(&buffer[..got.bytes]).into_owned();
                if text == STOP {
                    return;
                }
                if text == "BARRIER=1" {
                    // The manager has handled everything sent before: it lets go of the pipe.
                    locked(&kept).push(Message {
                        text,
                        fds: Vec::new(),
                    });
                    drop(fds);
                } else {
                    locked(&kept).push(Message { text, fds });
                }
                announce.notify_all();
            }
        });
        Self {
            path: path.to_owned(),
            messages,
            arrived,
            thread: Some(thread),
        }
    }

    /// The socket's path, as `NOTIFY_SOCKET` holds it.
    pub(in crate::server::treefs) fn socket(&self) -> &Path {
        &self.path
    }

    /// The texts received so far, in order.
    pub(in crate::server::treefs) fn texts(&self) -> Vec<String> {
        locked(&self.messages)
            .iter()
            .map(|message| message.text.clone())
            .collect()
    }

    /// Waits until a message whose text is `text` has been received. The wait ends on the
    /// receiving thread's notice of a message; the limit of 120 s, a hang guard as `within`'s is,
    /// only turns a message that never comes into a failure that names it instead of a hang.
    pub(in crate::server::treefs) fn wait_for_text(&self, text: &str) {
        let (messages, result) = self
            .arrived
            .wait_timeout_while(
                locked(&self.messages),
                Duration::from_secs(120),
                |messages| !messages.iter().any(|message| message.text == text),
            )
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!result.timed_out(), "{text:?} never reached the manager");
        drop(messages);
    }

    /// Takes the descriptors that came with the first message whose text is `text`.
    pub(in crate::server::treefs) fn take_fds(&self, text: &str) -> Vec<OwnedFd> {
        locked(&self.messages)
            .iter_mut()
            .find(|message| message.text == text)
            .map(|message| std::mem::take(&mut message.fds))
            .unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
impl Drop for FakeManager {
    fn drop(&mut self) {
        let told =
            UnixDatagram::unbound().and_then(|socket| socket.send_to(STOP.as_bytes(), &self.path));
        // A manager whose socket is gone (its directory was removed before it) cannot be told to
        // stop: its thread is left to the end of the process rather than waited for forever.
        if told.is_ok() {
            let _ = self.thread.take().map(std::thread::JoinHandle::join);
        }
    }
}

/// The sample tree most tests use:
///
/// ```text
/// big.bin      packed, 300000 bytes
/// bin/cc       packed, executable, 3000 bytes
/// bin/tool     not packed (the object cas/l/<sha256>), 10 bytes
/// empty.h      no bytes
/// include/a.h  packed, 6 bytes
/// lib          a link to bin
/// ```
pub(in crate::server) fn sample() -> Built {
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let cc: Vec<u8> = (0..3000u32).map(|i| (i % 241) as u8).collect();
    Built::of(vec![
        ("big.bin", file(&big)),
        (
            "bin",
            dir(vec![
                (
                    "cc",
                    Node::File {
                        content: cc,
                        exec: true,
                        packed: true,
                    },
                ),
                (
                    "tool",
                    Node::File {
                        content: b"tool bytes".to_vec(),
                        exec: false,
                        packed: false,
                    },
                ),
            ]),
        ),
        ("empty.h", file(b"")),
        ("include", dir(vec![("a.h", file(b"int a;"))])),
        ("lib", Node::Link("bin".to_owned())),
    ])
}

/// Why a FUSE mount cannot be made, given whether `/dev/fuse` can be opened for reading and
/// writing and `fusermount3` is installed.
pub(in crate::server) fn reasons(device: bool, helper: bool) -> Option<&'static str> {
    [
        (device, "/dev/fuse cannot be opened for reading and writing"),
        (helper, "fusermount3 is not installed"),
    ]
    .into_iter()
    .find_map(|(ok, why)| (!ok).then_some(why))
}

/// Whether this machine can make a FUSE mount as the user of the tests; if not, why.
pub(in crate::server) fn unavailable() -> Option<&'static str> {
    let device = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fuse")
        .is_ok();
    // The mount runs the helper by its name, so the test finds it the same way.
    let helper = std::process::Command::new("fusermount3")
        .arg("--version")
        .output()
        .is_ok();
    reasons(device, helper)
}

/// Says on stderr why a test does not run.
pub(in crate::server) fn skipped(why: &str) {
    let _ = writeln!(std::io::stderr(), "skipped: {why}");
}

/// Runs `test` where a FUSE mount can be made, and says why it does not run where it cannot.
pub(in crate::server) fn with_fuse(test: impl FnOnce()) {
    unavailable().map_or_else(test, skipped);
}

/// The lines this crate logs on a thread while a test holds the guard of [`logged`]: the
/// operator's stderr, as the process writes it.
#[derive(Clone, Default)]
pub(in crate::server) struct Logged(Arc<Mutex<Vec<u8>>>);

impl Logged {
    /// The lines written so far.
    pub(in crate::server) fn text(&self) -> String {
        String::from_utf8_lossy(&locked(&self.0)).into_owned()
    }
}

impl std::io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        locked(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Logs what this thread says at `level` and above to the [`Logged`] given, until the guard
/// drops.
pub(in crate::server) fn logged(
    log: &Logged,
    level: tracing::Level,
) -> tracing::dispatcher::DefaultGuard {
    let line_log = crate::server::build_info::stderr_log::LineLog::new(log.clone(), level);
    tracing::subscriber::set_default(line_log)
}

/// Looks at `condition` again and again, yielding between looks, until it holds: for an event that
/// another thread brings, with no clock in it. The test fails if the event never comes.
pub(in crate::server) fn until(mut condition: impl FnMut() -> bool) {
    let looks = (0..50_000_000u32).find(|_| {
        std::thread::yield_now();
        condition()
    });
    let _ = looks.expect("the event never came");
}

#[cfg(test)]
#[path = "testing_tests.rs"]
mod tests;
