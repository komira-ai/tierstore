//! What the tests of the provider share: the tree store's bench (a cache over an upstream with a
//! pack of three blobs, and a tree store over it), a read path that serves the trees (over the
//! fake engine, in this process), a tree of the pack's files put in the upstream as a CAS service
//! writes one (its version 2 list at `cas/l/<id>` and its L2 sidecar at `cas/l2/<id>`), the
//! provider over them, and a gRPC client of the provider's socket.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http2::{self, SendRequest};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message;
use tierstore_list::{PackCells, PackInfo, sidecar_from_v2, sidecar_key};
use tierstore_trees_api::provider::v1::{MountMode, Source};
use tokio::net::UnixStream;
use tonic::Status;

use super::sources::Settings;
use super::{Provider, ProviderError};
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::testing::Bench;
use crate::server::local_cache::trees::{TreeStore, TreesConfig};
use crate::{
    BlobSource, ContentAddressed, ListEntry, ListKind, Mode, TreeDigest, TreeList,
    tree_list_digest, tree_list_key,
};

/// The agent of the tests.
pub(super) const AGENT: &str = "agent-1";

/// The mount of the tests' provider.
pub(super) const MOUNT: &str = "/run/tierstore/fs";

/// Bounds no test reaches.
pub(super) fn settings() -> Settings {
    let long = Duration::from_secs(3600);
    Settings {
        mountpoint: PathBuf::from(MOUNT),
        served: true,
        list_timeout: long,
        mount_wait: long,
        ttl: long,
        max_list_bytes: crate::MAX_TREE_LIST_BYTES,
    }
}

/// Attaches to `cache` a read path that serves its trees in this process, over the fake engine,
/// with room for every tree (the NFS front's, which every platform of the tests has): what a
/// provider needs of its cache to answer a `Prepare` or a `Mount`. The read path is dropped with
/// what is returned.
pub(in crate::server) fn read_path(cache: &LocalCache, name: &str) -> Arc<Served> {
    let served = Arc::new(Served::in_process(name, 1 << 30, 1 << 40));
    assert!(cache.serve_trees(served.trees.clone()));
    served
}

/// The source `index` of the run `run` of [`AGENT`], naming no attempt.
pub(in crate::server) fn source(run: &str, index: u32) -> Option<Source> {
    attempt_of(run, index, 0)
}

/// The source `index` of the attempt `attempt` of the run `run` of [`AGENT`].
pub(in crate::server) fn attempt_of(run: &str, index: u32, attempt: u64) -> Option<Source> {
    Some(Source {
        agent: AGENT.to_owned(),
        run: run.to_owned(),
        index,
        attempt,
    })
}

/// The mode a job's layer asks for.
pub(in crate::server) const READ_ONLY: i32 = MountMode::ReadOnly as i32;

/// The file `path` of the list, whose bytes are the blob `blob` of `pack`.
pub(super) fn member(pack: &Pack, path: &str, blob: usize, mode: u16) -> ListEntry {
    let (sha256, offset, size) = &pack.blobs[blob];
    ListEntry {
        path: path.to_owned(),
        kind: ListKind::File {
            mode: Mode::new(mode).expect("a mode"),
            size: *size,
            source: Some(BlobSource {
                key: Arc::from(pack.key.as_str()),
                offset: *offset,
            }),
            sha256: Some(TreeDigest::from_hex(sha256).expect("a digest")),
        },
    }
}

/// The tree of the pack's three blobs, an empty directory, a link and an empty file.
pub(in crate::server) fn list_of(pack: &Pack) -> TreeList {
    TreeList {
        entries: vec![
            member(pack, "bin/other", 1, 0o644),
            member(pack, "bin/tool", 0, 0o755),
            ListEntry {
                path: "empty".to_owned(),
                kind: ListKind::Dir {
                    mode: Mode::new(0o1777).expect("a mode"),
                },
            },
            member(pack, "lib/deep/data", 2, 0o644),
            ListEntry {
                path: "link".to_owned(),
                kind: ListKind::Symlink {
                    target: "bin/tool".to_owned(),
                },
            },
            ListEntry {
                path: "zero".to_owned(),
                kind: ListKind::File {
                    mode: Mode::new(0o644).expect("a mode"),
                    size: 0,
                    source: None,
                    sha256: None,
                },
            },
        ],
    }
}

impl Provider {
    /// The provider over `store` and `cache`, serving from the read path attached to the cache
    /// (see [`read_path`]).
    pub(super) fn over(store: TreeStore, cache: LocalCache, settings: Settings) -> Self {
        let served = cache.served().cloned().expect("a cache with a read path");
        Self::with(store, (cache, served), settings)
    }
}

/// A provider over the tree store's bench, with the pack's tree in the upstream: the version 2 list
/// of [`list_of`] and its L2 sidecar; and a read path that serves the trees (over the fake engine,
/// in this process, or the one the test gave).
pub(in crate::server) struct Rig {
    pub bench: Bench,
    /// The key of the version 2 list of [`list_of`].
    pub key: String,
    pub provider: Provider,
    /// The trees served from the read path of the bench's cache.
    pub served: Arc<Served>,
}

impl Rig {
    pub(in crate::server) async fn new(name: &str) -> Self {
        Self::with(name, TreesConfig::default(), |_| {}).await
    }

    /// The same, over a tree store of `config`, with the settings changed by `change`.
    pub(super) async fn with(
        name: &str,
        config: TreesConfig,
        change: impl FnOnce(&mut Settings),
    ) -> Self {
        let bench = Bench::with(name, config).await;
        let served = read_path(&bench.rig.cache, &format!("{name}-served"));
        Self::over(bench, served, change).await
    }

    /// The same, over a tree store of `config`, whose cache serves its trees from `served`, the
    /// test's own read path (attached to the cache by the test: `LocalCache::serve_trees`).
    pub(super) async fn served_by(
        name: &str,
        config: TreesConfig,
        served: impl FnOnce(&LocalCache) -> Arc<Served>,
    ) -> Self {
        let bench = Bench::with(name, config).await;
        let served = served(&bench.rig.cache);
        Self::over(bench, served, |_| {}).await
    }

    /// The provider over `bench` and its `served` read path, with the settings changed by `change`.
    async fn over(bench: Bench, served: Arc<Served>, change: impl FnOnce(&mut Settings)) -> Self {
        let mut settings = settings();
        change(&mut settings);
        let trees = served.trees.clone();
        let provider = Provider::with(
            bench.store.clone(),
            (bench.rig.cache.clone(), trees),
            settings,
        );
        let key = put_pack_list(&bench).await;
        Self {
            bench,
            key,
            provider,
            served,
        }
    }

    /// The same, over a tree store of `config`, with a `Mount` that waits at most `mount_wait` for
    /// its tree.
    pub(in crate::server) async fn bounded(
        name: &str,
        config: TreesConfig,
        mount_wait: Duration,
    ) -> Self {
        Self::with(name, config, |settings| {
            settings.mount_wait = mount_wait;
        })
        .await
    }

    /// The same, with the provider's mount at `mountpoint`, over a cache whose folder of the
    /// objects named by their hash is `content`, which it keeps.
    pub(in crate::server) async fn mounted_under(
        name: &str,
        mountpoint: &Path,
        content: &ContentAddressed,
    ) -> Self {
        let bench = Bench::with_cache(name, TreesConfig::default(), |cache| {
            cache.content_addressed = content.clone();
            cache.policies.push((content.prefix().to_owned(), true));
        })
        .await;
        let served = read_path(&bench.rig.cache, &format!("{name}-served"));
        Self::over(bench, served, |settings| {
            settings.mountpoint = mountpoint.to_path_buf();
        })
        .await
    }

    /// Puts the version 2 bytes of `list` in the upstream under its key, and its L2 sidecar
    /// beside it; the key.
    pub(super) async fn put_list_v2(&self, list: &TreeList) -> String {
        put_tree(&self.bench, &list.encode_v2().expect("a list to encode")).await
    }

    /// Puts the version 2 list `bytes` in the upstream under their own tree list key, and no
    /// sidecar; the key.
    pub(super) async fn put_bytes(&self, bytes: &[u8]) -> String {
        put(&self.bench, bytes).await
    }

    /// Puts the version 2 list `bytes` in the upstream under its key, and the L2 sidecar
    /// [`sidecar_of`] makes of them beside it; the key.
    pub(super) async fn put_tree_bytes(&self, bytes: &[u8]) -> String {
        put_tree(&self.bench, bytes).await
    }

    /// Puts `bytes` in the upstream as the L2 sidecar of the tree list `key`.
    pub(super) async fn put_sidecar(&self, key: &str, bytes: &[u8]) {
        self.bench.rig.put(&sidecar_key_of(key), bytes).await;
    }

    /// The directory the provider answers for the source `index` of `run`.
    pub(super) fn path_of(run: &str, index: u32) -> PathBuf {
        Path::new(MOUNT).join(Self::place_of(run, index))
    }

    /// The path of that source under the mount, as the tree store places it.
    pub(in crate::server) fn place_of(run: &str, index: u32) -> String {
        format!(
            "mount-provider/{}/{}/{index}",
            hex::encode(AGENT),
            hex::encode(run)
        )
    }

    /// The path under the mount of the source `index` of the attempt `attempt` (1 or more) of
    /// `run`, as the tree store places it.
    pub(super) fn attempt_place_of(run: &str, index: u32, attempt: u64) -> String {
        format!(
            "mount-provider/{}/{}/a{attempt}/{index}",
            hex::encode(AGENT),
            hex::encode(run)
        )
    }

    /// Prepares the source `index` of `run` with the pack's list, and does not wait for it.
    pub(in crate::server) fn prepared(&self, run: &str, index: u32) {
        self.provider
            .prepare(source(run, index), &self.key, READ_ONLY)
            .expect("prepared");
    }

    /// Prepares the source `index` of `run` with the pack's list, and mounts it.
    pub(in crate::server) async fn mounted(&self, run: &str, index: u32) -> PathBuf {
        self.mounted_attempt(run, index, 0).await
    }

    /// Prepares the source `index` of the attempt `attempt` of `run` with the pack's list, and
    /// mounts it.
    pub(super) async fn mounted_attempt(&self, run: &str, index: u32, attempt: u64) -> PathBuf {
        self.provider
            .prepare(attempt_of(run, index, attempt), &self.key, READ_ONLY)
            .expect("prepared");
        self.provider
            .mount(attempt_of(run, index, attempt))
            .await
            .expect("mounted")
    }
}

/// Puts the tree of [`list_of`] of `bench`'s pack in its upstream, its version 2 list under its
/// key and its L2 sidecar beside it; the key.
pub(super) async fn put_pack_list(bench: &Bench) -> String {
    put_tree(
        bench,
        &list_of(&bench.pack).encode_v2().expect("a list to encode"),
    )
    .await
}

/// Puts `bytes` under their tree list key; the key.
async fn put(bench: &Bench, bytes: &[u8]) -> String {
    let key = tree_list_key(bytes);
    bench.rig.put(&key, bytes).await;
    key
}

/// Puts the version 2 list `v2` under its key and its L2 sidecar beside it; the key.
async fn put_tree(bench: &Bench, v2: &[u8]) -> String {
    let key = put(bench, v2).await;
    bench
        .rig
        .put(&sidecar_key_of(&key), &sidecar_of(&bench.pack, v2))
        .await;
    key
}

/// The key of the L2 sidecar of the tree list `key`: `cas/l2/` and the same id.
pub(in crate::server) fn sidecar_key_of(key: &str) -> String {
    let digest = tree_list_digest(key).expect("a tree list key");
    sidecar_key(digest.as_bytes())
}

/// The L2 sidecar of the version 2 list `v2`, as a CAS service writes it: the cells of `pack` for
/// its key, and for any other key the list names (a pack the tests leave out of the upstream) the
/// cells of 1 MiB of zeros, which hold every file the tests put in one.
pub(in crate::server) fn sidecar_of(pack: &Pack, v2: &[u8]) -> Vec<u8> {
    let zeros = PackCells::of(&vec![0u8; 1 << 20]);
    sidecar_from_v2(v2, |key| {
        let cells = if key == pack.key {
            PackCells::of(pack.bytes())
        } else {
            zeros.clone()
        };
        Some(PackInfo {
            cells,
            ..PackInfo::default()
        })
    })
    .expect("a sidecar")
}

/// The objects of the tree of [`list_of`] of `pack`, as a CAS service stores them: its version 2
/// list under its key, first, then its L2 sidecar under the sidecar's key.
pub(in crate::server) fn tree_objects(pack: &Pack) -> [(String, Vec<u8>); 2] {
    let v2 = list_of(pack).encode_v2().expect("a list to encode");
    let key = tree_list_key(&v2);
    let sidecar = (sidecar_key_of(&key), sidecar_of(pack, &v2));
    [(key, v2), sidecar]
}

/// The refusal `error` is, as text.
pub(super) fn refused(error: ProviderError) -> String {
    match error {
        ProviderError::Refused(why) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// The unavailable answer `error` is, as text.
pub(super) fn unavailable(error: ProviderError) -> String {
    match error {
        ProviderError::Unavailable(why) => why,
        other => panic!("expected unavailable, got {other:?}"),
    }
}

/// Waits until the socket at `path` takes a connection. The file is there from the moment the
/// socket is bound, a moment before it listens, and a call made in that moment finds the socket
/// closed.
pub(in crate::server) async fn listening(path: &Path) {
    until("the socket takes a connection", || {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    })
    .await;
}

/// A gRPC client of the provider's socket.
pub(in crate::server) struct Client {
    sender: SendRequest<Full<Bytes>>,
}

impl Client {
    /// Connects to the socket at `path`, waiting for it to be bound.
    pub(super) async fn connect(path: &Path) -> Self {
        listening(path).await;
        let stream = UnixStream::connect(path).await.expect("a connection");
        let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .expect("an HTTP/2 handshake");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Self { sender }
    }

    /// Connects to the socket at `path` as soon as one listens on it. A socket file is there
    /// from `bind(2)`, before `listen(2)`, so the file alone does not say a connect is taken; a
    /// connect that succeeds is queued until the server accepts it, and the first call waits for
    /// that. Bound it with `within`.
    pub(in crate::server) async fn connected(path: &Path) -> Self {
        loop {
            if let Some(client) = Self::try_connect(path).await {
                return client;
            }
            tokio::task::yield_now().await;
        }
    }

    /// Connects to the socket at `path` once: none when no socket is there or none listens on it
    /// (between two instances of a hand-over, the file of the one that went is still there).
    pub(in crate::server) async fn try_connect(path: &Path) -> Option<Self> {
        let stream = UnixStream::connect(path).await.ok()?;
        let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .ok()?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Some(Self { sender })
    }

    /// Calls `method` with `message`: the answer, or the status of a refusal.
    pub(super) async fn call<A: Message + Default>(
        &mut self,
        method: &str,
        message: &impl Message,
    ) -> Result<A, Status> {
        self.try_call(method, message).await.expect("an answer")
    }

    /// [`call`](Self::call), or none when the connection ends before the answer: the instance
    /// that served it closed its socket.
    pub(in crate::server) async fn try_call<A: Message + Default>(
        &mut self,
        method: &str,
        message: &impl Message,
    ) -> Option<Result<A, Status>> {
        let path = tierstore_trees_api::provider::path(method);
        self.try_call_at(&path, message).await
    }

    /// [`call`](Self::call) of the call whose path on the wire is `path`, as
    /// [`try_call_at`](Self::try_call_at) sends it.
    pub(super) async fn call_at<A: Message + Default>(
        &mut self,
        path: &str,
        message: &impl Message,
    ) -> Result<A, Status> {
        self.try_call_at(path, message).await.expect("an answer")
    }

    /// [`try_call`](Self::try_call) of the call whose path on the wire is `path`
    /// (`/<package>.<service>/<method>`), as a client that names the service by any package
    /// sends it.
    pub(in crate::server) async fn try_call_at<A: Message + Default>(
        &mut self,
        path: &str,
        message: &impl Message,
    ) -> Option<Result<A, Status>> {
        let bytes = message.encode_to_vec();
        let mut frame = vec![0];
        frame.extend_from_slice(&u32::try_from(bytes.len()).expect("small").to_be_bytes());
        frame.extend_from_slice(&bytes);
        let request = hyper::Request::post(format!("http://provider{path}"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(Full::new(Bytes::from(frame)))
            .expect("a request");
        let response = self.sender.send_request(request).await.ok()?;
        let (parts, body) = response.into_parts();
        let collected = body.collect().await.ok()?;
        let trailers = collected.trailers().cloned();
        let status = Status::from_header_map(&parts.headers)
            .or_else(|| trailers.as_ref().and_then(Status::from_header_map))
            .expect("a grpc-status");
        if status.code() != tonic::Code::Ok {
            return Some(Err(status));
        }
        let data = collected.to_bytes();
        Some(Ok(A::decode(&data[5..]).expect("an answer message")))
    }
}
