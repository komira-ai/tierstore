//! The start of a build node: what it serves, and the refusals of its start.

use std::fs::Permissions;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store};
use objstore_s3::{ByteRange, Capabilities, ObjectKey, ObjectStore};
use tierstore_testkit::dir::TestDir;
use tokio::sync::oneshot;

use super::Drained;
use super::cache_cli::{
    bind_cache_s3, run_cache, serve_cache, size_of_file_system, unjudged_warning,
};
use super::cli::Error;
use super::cli::{checked, exit_status};
use super::config::{PerRun, Settings, settings_from_text};
use super::config_cache::CacheSettings;
use super::config_testing::oci_interface;
use super::listen::LoopbackBind;
use super::local_cache::testing::{FakeDisk, Quirk, TURNS, digest, pattern};
use super::local_cache::{CacheConfig, Disk, SystemDisk};
use super::testing::{beside_loopback, established_unaccepted};
use crate::{
    Backend, ByteRange as TierRange, Error as BackendError, FaultyBackend, Listed, MemoryBackend,
    Meta, Op,
};

const KEY_ID: &str = "AKIDCACHE";
const SECRET: &str = "cache-secret-0123456789";

/// The knobs of a run whose drain does not wait.
pub(super) const QUICK: PerRun = PerRun {
    drain_lb_wait: Some(Duration::from_millis(50)),
    drain_deadline: Some(Duration::from_secs(60)),
    state_dir: None,
    host: crate::server::config::Host::SYSTEM,
};

/// A scratch directory with a key file in it.
pub(super) struct Node {
    dir: TestDir,
    key: PathBuf,
    /// The key file of the cold store (`[cold_store] credentials_file`).
    credentials: PathBuf,
    /// The endpoint of the cold store: an address no one answers at, for a test that hands the
    /// node its upstream, or the endpoint of a fake S3, for one that makes the node open it.
    endpoint: String,
}

impl Node {
    pub(super) fn new(name: &str) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let key = dir.path().join("key");
        std::fs::write(&key, format!("{KEY_ID}\n{SECRET}\n")).unwrap();
        std::fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
        let credentials = dir.path().join("cold.credentials");
        std::fs::write(&credentials, "fake-key\nfake-secret\n").unwrap();
        std::fs::set_permissions(&credentials, Permissions::from_mode(0o600)).unwrap();
        let endpoint = "http://192.0.2.1:9000".to_owned();
        Self {
            dir,
            key,
            credentials,
            endpoint,
        }
    }

    /// This node with its cold store at `endpoint`, the address of a fake S3.
    pub(super) fn over(mut self, endpoint: &str) -> Self {
        endpoint.clone_into(&mut self.endpoint);
        self
    }

    pub(super) fn cache_dir(&self) -> PathBuf {
        self.dir.path().join("cache")
    }

    /// The file of a build node with this extra text in `[server]`, and `local` in `[local_cache]`.
    pub(super) fn text(&self, server: &str, local: &str) -> String {
        format!(
            r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "{key}"
{server}

[local_cache]
path   = "{cache}"
budget = "1MiB"
{local}

[cold_store]
kind             = "s3"
bucket           = "tier-cold"
endpoint         = "{endpoint}"
credentials_file = "{credentials}"

[[policy]]
prefix = "cas/"
cache  = true
"#,
            key = self.key.display(),
            cache = self.cache_dir().display(),
            endpoint = self.endpoint,
            credentials = self.credentials.display(),
        )
    }

    pub(super) fn settings(&self, server: &str, local: &str) -> CacheSettings {
        let text = self.text(server, local);
        settings_from_text(&text, QUICK)
            .unwrap()
            .into_cache()
            .unwrap()
    }
}

/// An `S3Store` client for the server at `addr`.
pub(super) fn client(addr: SocketAddr) -> S3Store {
    let config = S3Config {
        endpoint: format!("http://{addr}"),
        region: "us-east-1".to_owned(),
        bucket: "tier-bucket".to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new(KEY_ID, SECRET),
        capabilities: Capabilities {
            conditional_put: true,
            object_lock: false,
        },
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        min_body_rate: None,
    };
    S3Store::new(config).unwrap()
}

/// The text an unsigned GET of `path` is answered with, and its status.
pub(super) async fn probe(addr: SocketAddr, path: &str) -> (u16, String) {
    let reply = tierstore_testkit::http::client()
        .get(format!("http://{addr}{path}"))
        .send()
        .await
        .unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

/// Waits until the node at `addr` says on `/metricz` that it has kept `fills` objects: the copy of
/// a read of the S3 front is kept after its last byte, off the reader's way, so a read that comes
/// before it is a miss of its own. The event is the page's answer; the wait is a count of turns of
/// the scheduler, not a time.
pub(super) async fn kept(addr: SocketAddr, fills: u64) {
    let line = format!("tierstore_cache_fills_total {fills}\n");
    for _ in 0..TURNS {
        let (status, text) = probe(addr, "/metricz").await;
        assert_eq!(status, 200, "{text}");
        if text.contains(&line) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("after {TURNS} turns of the scheduler, the node never kept {fills} objects");
}

/// Runs `serve_cache` over this upstream and disk, calls `work` with the address, then stops it.
pub(super) async fn serving<F, Fut>(
    settings: &CacheSettings,
    upstream: Arc<dyn Backend>,
    disk: Arc<dyn Disk>,
    work: F,
) -> Result<Drained, Error>
where
    F: FnOnce(SocketAddr) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, addr) = oneshot::channel::<SocketAddr>();
    let running = serve_cache(
        settings,
        upstream,
        disk,
        async move {
            let _ = stopped.await;
        },
        move |bound| {
            let _ = told.send(bound.s3);
        },
    );
    let driving = async {
        // A start that fails never tells its address.
        if let Ok(bound) = addr.await {
            work(bound).await;
        }
        let _ = stop.send(());
    };
    let (drained, ()) = tokio::join!(running, driving);
    drained
}

/// The bucket of `fake` as a backend: the cold store a build node's file names. The read path of a
/// build node over it locates a key it does not hold there (`local_cache::large`), so a test that
/// gives the node an upstream of its own puts the objects the upstream holds in this bucket too,
/// or makes this bucket the upstream.
pub(super) fn cold_bucket(fake: &FakeS3) -> crate::S3Backend {
    let config = fake.config(Capabilities {
        conditional_put: true,
        object_lock: false,
    });
    crate::S3Backend::new(config).unwrap()
}

/// Puts `body` at `key` in the bucket of `fake` (see [`cold_bucket`]).
pub(super) async fn cold_put(fake: &FakeS3, key: &str, body: &[u8]) {
    let body = Bytes::copy_from_slice(body);
    cold_bucket(fake).put(key, body).await.unwrap();
}

/// A fake S3 on a runtime of its own: the cold store of a build node in a test that counts the
/// tasks of its own runtime, which the fake's server is none of.
pub(super) struct ColdFake {
    runtime: Option<tokio::runtime::Runtime>,
    fake: Arc<FakeS3>,
}

impl ColdFake {
    /// A fake S3 serving on loopback.
    pub(super) fn start() -> Self {
        // Made on a thread of its own: the caller may run on a runtime, which `block_on` refuses.
        let (runtime, fake) = std::thread::spawn(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let fake = runtime.block_on(FakeS3::start());
            (runtime, fake)
        })
        .join()
        .unwrap();
        Self {
            runtime: Some(runtime),
            fake: Arc::new(fake),
        }
    }

    /// The address of the fake: what a node's `[cold_store]` names.
    pub(super) fn endpoint(&self) -> &str {
        self.fake.endpoint()
    }

    /// Puts `body` at `key` in the bucket of the fake (see [`cold_bucket`]).
    pub(super) async fn put(&self, key: &str, body: &[u8]) {
        let (fake, key, body) = (Arc::clone(&self.fake), key.to_owned(), body.to_vec());
        let runtime = self.runtime.as_ref().unwrap();
        let put = runtime.spawn(async move { cold_put(&fake, &key, &body).await });
        put.await.unwrap();
    }
}

impl Drop for ColdFake {
    /// Ends the runtime without waiting for it, which a drop on a runtime's thread may not do.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Asserts that a build node serves what its upstream holds and reads it from the upstream once;
/// refuses a write with the upstream untouched; shows its counters on `/metricz`, and `/readyz`;
/// keeps the object in its directory; and drains with nothing cut.
#[tokio::test]
async fn a_build_node_serves_the_upstream_through_its_cache() {
    let fake = FakeS3::start().await;
    let node = Node::new("tscache-cli-serve").over(fake.endpoint());
    let settings = node.settings("", "scrub_rate = \"1MiB/s\"");
    let memory = Arc::new(MemoryBackend::new());
    let body = pattern(1000);
    memory
        .put("cas/obj", Bytes::from(body.clone()))
        .await
        .unwrap();
    cold_put(&fake, "cas/obj", &body).await;
    let upstream = Arc::new(FaultyBackend::new(memory.clone()));
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let seen = Arc::clone(&upstream);
    let work = |addr: SocketAddr| async move {
        let store = client(addr);
        let key = ObjectKey::new("cas/obj").unwrap();
        let all = ByteRange::new(0, 1000).unwrap();
        assert_eq!(store.get_range(&key, all).await.unwrap(), body);
        assert_eq!(seen.calls(crate::Op::Get), 1);
        kept(addr, 1).await;
        assert_eq!(store.get_range(&key, all).await.unwrap(), body);
        assert_eq!(seen.calls(crate::Op::Get), 1);
        let new = ObjectKey::new("cas/new").unwrap();
        assert!(
            store
                .put_new(&new, Bytes::from_static(b"x"), None)
                .await
                .is_err()
        );
        assert_eq!(seen.calls(crate::Op::Put), 0);
        let (status, text) = probe(addr, "/readyz").await;
        assert_eq!((status, text.as_str()), (200, "ready read-write"));
        let (status, text) = probe(addr, "/metricz").await;
        assert_eq!(status, 200);
        let gauge = "tierstore_cache_mode{mode=\"read_write\"} 1\n";
        assert!(text.contains(gauge), "{text}");
        let other = "tierstore_cache_mode{mode=\"read_only\"} 0\n";
        assert!(text.contains(other), "{text}");
        assert!(text.contains("tierstore_cache_hits_total 1\n"), "{text}");
        assert!(text.contains("tierstore_cache_fills_total 1\n"), "{text}");
    };
    let drained = serving(&settings, upstream, disk, work).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
    let name = digest(b"cas/obj");
    let file = node
        .cache_dir()
        .join("obj")
        .join(&name[..2])
        .join(&name[2..4])
        .join(&name);
    assert_eq!(std::fs::read(file).unwrap(), pattern(1000));
}

/// Asserts that `run_cache` makes the upstream of the file (an S3 bucket on a loopback fake,
/// empty) and serves it: a key that is not there is not found, and the start line is the cache's.
#[tokio::test]
async fn run_cache_opens_the_upstream_the_file_names() {
    let fake = FakeS3::start().await;
    let node = Node::new("tscache-cli-run").over(fake.endpoint());
    let settings = node.settings("", "");
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, addr) = oneshot::channel::<SocketAddr>();
    let running = run_cache(
        &settings,
        async move {
            let _ = stopped.await;
        },
        move |bound| {
            let _ = told.send(bound.s3);
        },
    );
    let driving = async {
        let store = client(addr.await.unwrap());
        let key = ObjectKey::new("cas/none").unwrap();
        let first = ByteRange::new(0, 1).unwrap();
        assert!(store.get_range(&key, first).await.is_err());
        stop.send(()).unwrap();
    };
    let (drained, ()) = tokio::join!(running, driving);
    assert_eq!(drained.unwrap(), Drained { abandoned: 0 });
}

/// Asserts the refusals of a start, each with the exit status of its reason: a request timeout of
/// zero (2, as `--check-config` gives: no restart mends it), a bucket that is a probe path, an
/// address that is taken and a key file for the upstream that is not there (1 each), a cache directory that cannot be opened (1), and a file system
/// that fails the check of the layout (3). An upstream that does not answer is no refusal of the
/// start: it is the error of the first request that meets it.
#[tokio::test]
async fn a_build_node_that_cannot_start_exits_with_the_status_of_the_reason() {
    let node = Node::new("tscache-cli-refused");
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let nothing = |_addr: SocketAddr| async {};

    let zero = node.settings("s3_request_timeout = \"0s\"", "");
    let why = run_cache(&zero, std::future::ready(()), |_| {})
        .await
        .unwrap_err();
    assert!(why.to_string().contains("--s3-request-timeout"), "{why}");
    assert_eq!(exit_status(&why), 2);

    for name in ["healthz", "readyz", "usagez", "metricz"] {
        let text = node.text("", "").replace("tier-bucket", name);
        let settings = settings_from_text(&text, QUICK)
            .unwrap()
            .into_cache()
            .unwrap();
        let why = serving(&settings, upstream.clone(), disk.clone(), nothing)
            .await
            .unwrap_err();
        assert!(why.to_string().contains("probe path"), "{name}: {why}");
        assert_eq!(exit_status(&why), 1);
    }

    let settings = node.settings("", "");
    let in_the_way = node.dir.path().join("in-the-way");
    std::fs::write(&in_the_way, b"a file").unwrap();
    let text = node.text("", "").replace(
        &node.cache_dir().display().to_string(),
        &in_the_way.display().to_string(),
    );
    let blocked = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let why = serving(&blocked, upstream.clone(), disk.clone(), nothing)
        .await
        .unwrap_err();
    assert!(why.to_string().contains("opening the local cache"), "{why}");
    assert_eq!(exit_status(&why), 1);

    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap().to_string();
    let text = node.text("", "").replace("127.0.0.1:0", &address);
    let busy = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let why = serving(&busy, upstream.clone(), disk.clone(), nothing)
        .await
        .unwrap_err();
    assert!(
        why.to_string().starts_with(&format!("binding {address}")),
        "{why}"
    );
    assert_eq!(exit_status(&why), 1);

    let missing = node.dir.path().join("no-such-credentials");
    let text = node.text("", "").replace(
        &node.credentials.display().to_string(),
        &missing.display().to_string(),
    );
    let remote = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let why = run_cache(&remote, std::future::ready(()), |_| {})
        .await
        .unwrap_err();
    assert!(why.to_string().contains("credentials"), "{why}");
    assert_eq!(exit_status(&why), 1);

    let flawed = Arc::new(FakeDisk::new());
    flawed.set(Quirk::OneLink);
    let disk: Arc<dyn Disk> = flawed;
    let why = serving(&settings, upstream, disk, nothing)
        .await
        .unwrap_err();
    assert!(
        why.to_string().contains("failed the st_nlink check"),
        "{why}"
    );
    assert_eq!(exit_status(&why), 3);
}

/// Asserts that a budget above the size of the file system less its free-space floor is refused
/// at start with exit status 2 and a message that names the key, and that a budget exactly that
/// size starts. The sizes come from an injected file system (a budget of 1 MiB, a floor of 10
/// percent: 1165084 bytes leave exactly the budget, 1165083 one byte less).
#[tokio::test]
async fn a_budget_larger_than_the_file_system_less_the_floor_is_refused_with_status_2() {
    let node = Node::new("tscache-cli-room");
    let settings = node.settings("", "");
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let nothing = |_addr: SocketAddr| async {};

    let small = Arc::new(FakeDisk::new());
    small.set_space(1_165_083, 1_165_083);
    let disk: Arc<dyn Disk> = small;
    let why = serving(&settings, upstream.clone(), disk, nothing)
        .await
        .unwrap_err();
    assert!(why.to_string().contains("local_cache.budget"), "{why}");
    assert!(
        why.to_string().contains("free_floor of 10 percent"),
        "{why}"
    );
    assert_eq!(exit_status(&why), 2);

    let enough = Arc::new(FakeDisk::new());
    enough.set_space(1_165_084, 1_165_084);
    let disk: Arc<dyn Disk> = enough;
    let drained = serving(&settings, upstream, disk, nothing).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
}

/// Asserts what the start does with a file system whose size it cannot use: when the system
/// refuses the question the answer is the reason (naming that the size could not be read), when it
/// answers 0 bytes the answer is that reason, and in neither case is the budget refused; the node
/// starts (and says so on stderr). A size that is read is returned as it is. A defect that read
/// "unknown" as 0 would refuse every budget with exit status 2, and one that read it as a
/// size would start a node on a budget it was never compared with.
#[tokio::test]
async fn a_file_system_whose_size_is_unknown_is_not_judged_and_the_node_starts() {
    let path = std::env::temp_dir();
    let failing = FakeDisk::new();
    failing.set(Quirk::SpaceFails);
    let why = size_of_file_system(&failing, &path).unwrap_err();
    assert!(why.contains("could not be read"), "{why}");

    let empty = FakeDisk::new();
    empty.set_space(0, 0);
    let why = size_of_file_system(&empty, &path).unwrap_err();
    assert!(why.contains("reports a size of 0 bytes"), "{why}");
    let line = unjudged_warning(&why, &path);
    assert!(line.starts_with("tierstore: warning: "), "{line}");
    assert!(line.contains(&why), "{line}");
    assert!(line.contains(&path.display().to_string()), "{line}");
    assert!(
        line.ends_with("local_cache.budget is not checked against it"),
        "{line}"
    );

    let sized = FakeDisk::new();
    sized.set_space(5000, 100);
    assert_eq!(size_of_file_system(&sized, &path), Ok(5000));

    let node = Node::new("tscache-cli-room-unknown");
    let settings = node.settings("", "");
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let nothing = |_addr: SocketAddr| async {};
    let refusing = Arc::new(FakeDisk::new());
    refusing.set(Quirk::SpaceFails);
    let disk: Arc<dyn Disk> = refusing;
    let drained = serving(&settings, upstream.clone(), disk, nothing)
        .await
        .unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });

    let zero = Arc::new(FakeDisk::new());
    zero.set_space(0, 0);
    let disk: Arc<dyn Disk> = zero;
    let drained = serving(&settings, upstream, disk, nothing).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
}

/// What a read-only key sees of a store: the reads are answered and every write is refused as a
/// 403 is, with an error that is no precondition's.
struct ReadOnly(Arc<MemoryBackend>);

fn forbidden() -> BackendError {
    BackendError::Other("403 AccessDenied".to_owned())
}

#[async_trait]
impl Backend for ReadOnly {
    async fn put(&self, _key: &str, _body: Bytes) -> Result<(), BackendError> {
        Err(forbidden())
    }

    async fn put_if_match(
        &self,
        _key: &str,
        _body: Bytes,
        _etag: &str,
    ) -> Result<String, BackendError> {
        Err(forbidden())
    }

    async fn get(&self, key: &str, range: Option<TierRange>) -> Result<Bytes, BackendError> {
        self.0.get(key, range).await
    }

    async fn head(&self, key: &str) -> Result<Meta, BackendError> {
        self.0.head(key).await
    }

    async fn delete(&self, _key: &str) -> Result<(), BackendError> {
        Err(forbidden())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, BackendError> {
        self.0.list(prefix).await
    }

    async fn create_upload(&self, _key: &str) -> Result<String, BackendError> {
        Err(forbidden())
    }
}

/// Asserts that a build node over an upstream with a call counter makes no call of it while it
/// starts and stops, whether or not it writes through: nothing is probed, not by a self-test
/// (which wrote under `_tiering/`) and not by a HEAD of a probe key. An upstream that refuses
/// every write, as a read-only key does, starts a write-through node too, since nothing asks it to
/// write; and the upstream holds no key afterwards.
#[tokio::test]
async fn a_start_makes_no_call_of_the_upstream_and_leaves_it_no_key() {
    let node = Node::new("tscache-cli-no-probe");
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let nothing = |_addr: SocketAddr| async {};
    for local in ["", "write_through = true"] {
        let settings = node.settings("", local);
        let memory = Arc::new(MemoryBackend::new());
        let read_only: Arc<dyn Backend> = Arc::new(ReadOnly(memory.clone()));
        let counted = Arc::new(FaultyBackend::new(read_only));
        let upstream: Arc<dyn Backend> = counted.clone();
        let drained = serving(&settings, upstream, disk.clone(), nothing)
            .await
            .unwrap();
        assert_eq!(drained, Drained { abandoned: 0 });
        for op in ALL_OPS {
            assert_eq!(counted.calls(op), 0, "{local:?}: {op:?}");
        }
        assert!(memory.list("").await.unwrap().is_empty(), "{local:?}");
    }
}

/// Every call of a backend that a [`FaultyBackend`] counts.
const ALL_OPS: [Op; 12] = [
    Op::Put,
    Op::PutIfMatch,
    Op::Get,
    Op::Head,
    Op::Delete,
    Op::DeleteIfMatch,
    Op::List,
    Op::CreateUpload,
    Op::UploadPart,
    Op::CompleteUpload,
    Op::AbortUpload,
    Op::ListUploads,
];

/// Asserts that a node with `write_through` takes a create-only put through its front, which is
/// made at the upstream, and a repeat of it is refused with a precondition error; and that the
/// same node without `write_through` refuses the put and the upstream gets none.
#[tokio::test]
async fn a_write_through_node_takes_a_put_and_a_read_cache_refuses_it() {
    let node = Node::new("tscache-cli-wthru-serve");
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    for writes in [true, false] {
        let flat = Arc::new(MemoryBackend::new());
        let upstream: Arc<dyn Backend> = flat.clone();
        let local = if writes { "write_through = true" } else { "" };
        let settings = node.settings("", local);
        let work = |addr: SocketAddr| async move {
            let store = client(addr);
            let key = ObjectKey::new("cas/made").unwrap();
            let made = store.put_new(&key, Bytes::from_static(b"made"), None).await;
            assert_eq!(made.is_ok(), writes, "{made:?}");
            let again = store
                .put_new(&key, Bytes::from_static(b"twice"), None)
                .await;
            assert!(again.is_err());
        };
        let drained = serving(&settings, upstream, disk.clone(), work)
            .await
            .unwrap();
        assert_eq!(drained, Drained { abandoned: 0 });
        let stored = flat.get("cas/made", None).await;
        assert_eq!(stored.ok(), writes.then(|| Bytes::from_static(b"made")));
        assert!(flat.list("_tiering/").await.unwrap().is_empty());
    }
}

/// Asserts what `--check-config` finds in the settings of a build node: a file that is whole
/// passes, a request timeout of zero is refused with the message of a start, and a key file that
/// is not there is refused (the branch for a cache), and that a budget far over the file system
/// is not looked at (the start's check of the disk is not made).
#[test]
fn check_config_of_a_build_node_refuses_a_zero_timeout_and_a_missing_key_file() {
    let node = Node::new("tscache-cli-check-cache");
    let big = node.text("", "").replace("\"1MiB\"", "\"8TiB\"");
    let whole = settings_from_text(&big, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    assert!(checked(&Settings::Cache(Box::new(whole))).is_ok());

    let zero = node.settings("s3_request_timeout = \"0s\"", "");
    let why = checked(&Settings::Cache(Box::new(zero))).unwrap_err();
    assert!(why.to_string().contains("--s3-request-timeout"), "{why}");

    let text = node
        .text("", "")
        .replace(&node.key.display().to_string(), "/no/such/access.key");
    let gone = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let why = checked(&Settings::Cache(Box::new(gone))).unwrap_err();
    assert!(why.to_string().contains("/no/such/access.key"), "{why}");
}

/// Asserts what `--check-config` finds in the settings of a storage node: a file whose key file
/// is there passes, one whose bucket is the name of a probe path is refused, and one whose key
/// file is not there is refused (the branch for a storage node).
#[test]
fn check_config_of_a_storage_node_reads_its_key_files() {
    let node = Node::new("tscache-cli-check-storage");
    let text = format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "s1"
bucket          = "tier-bucket"
access_key_file = "{key}"

[hot_store]
kind   = "memory"
budget = 1048576

[cold_store]
kind = "memory"
"#,
        key = node.key.display()
    );
    let storage = |text: &str| settings_from_text(text, QUICK).unwrap();
    assert!(checked(&storage(&text)).is_ok());
    let probe = text.replace("tier-bucket", "healthz");
    let why = checked(&storage(&probe)).unwrap_err();
    assert!(why.to_string().contains("probe path"), "{why}");
    let gone = text.replace(&node.key.display().to_string(), "/no/such/access.key");
    let why = checked(&storage(&gone)).unwrap_err();
    assert!(why.to_string().contains("/no/such/access.key"), "{why}");
}

/// Asserts what `--check-config` finds in the `oci` interface of a storage node: a plain listener
/// off loopback passes (the warning of a start is not printed, which the binary test checks on
/// stderr); a prefix that overlaps `_journal/` and a certificate file that is not there are
/// refused, each with the reason; and a certificate without its key does not load at all.
#[test]
fn check_config_of_a_storage_node_checks_its_oci_interface() {
    let node = Node::new("tscache-cli-check-oci");
    let with = |listen: &str, more: &str| {
        format!(
            r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}
{oci}
[server]
proxy_id        = "s1"
bucket          = "tier-bucket"
access_key_file = "{key}"

[hot_store]
kind   = "memory"
budget = 1048576

[cold_store]
kind = "memory"
"#,
            oci = oci_interface(listen, more),
            key = node.key.display()
        )
    };
    let load = |listen: &str, more: &str| settings_from_text(&with(listen, more), QUICK);
    let plain = load("0.0.0.0:0", "").unwrap();
    assert!(checked(&plain).is_ok());

    let overlapping = load("127.0.0.1:0", ", prefix = \"_journal/x/\"").unwrap();
    let why = checked(&overlapping).unwrap_err();
    assert!(why.to_string().contains("overlaps"), "{why}");
    assert_eq!(exit_status(&why), 2);

    let key = node.key.display();
    let no_cert = format!(", tls_cert_file = \"/no/such/cert.pem\", tls_key_file = \"{key}\"");
    let why = checked(&load("127.0.0.1:0", &no_cert).unwrap()).unwrap_err();
    assert!(why.to_string().contains("/no/such/cert.pem"), "{why}");

    let lone = format!(", tls_cert_file = \"{key}\"");
    let why = load("127.0.0.1:0", &lone).unwrap_err();
    assert!(why.to_string().contains("tls_key_file"), "{why}");
}

/// Asserts what `--check-config` finds in the `oci` interface of a build node, as for a storage
/// node: a plain listener off loopback passes without the warning of a start; a certificate file
/// that is not there is refused with the reason and status 2; a certificate without its key does
/// not load; and a prefix outside every keeping policy does not load, naming `params.prefix`.
#[test]
fn check_config_of_a_build_node_checks_its_oci_interface() {
    let node = Node::new("tscache-cli-check-oci-cache");
    let load = |listen: &str, more: &str| {
        let text = format!("{}{}", node.text("", ""), oci_interface(listen, more));
        settings_from_text(&text, QUICK)
    };
    let plain = load("0.0.0.0:0", ", prefix = \"cas/\"").unwrap();
    assert!(checked(&plain).is_ok());

    let key = node.key.display();
    let no_cert = format!(
        ", prefix = \"cas/\", tls_cert_file = \"/no/such/cert.pem\", tls_key_file = \"{key}\""
    );
    let why = checked(&load("127.0.0.1:0", &no_cert).unwrap()).unwrap_err();
    assert!(why.to_string().contains("/no/such/cert.pem"), "{why}");
    // A start exits 1 for a file it cannot read (a restart may mend that); `--check-config` exits
    // 2 for any refusal, which the binary test checks.
    assert_eq!(exit_status(&why), 1);

    let lone = format!(", prefix = \"cas/\", tls_cert_file = \"{key}\"");
    let why = load("127.0.0.1:0", &lone).unwrap_err();
    assert!(why.to_string().contains("tls_key_file"), "{why}");

    let unkept = load("127.0.0.1:0", ", prefix = \"_journal/x/\"").unwrap_err();
    assert!(unkept.to_string().contains("params.prefix"), "{unkept}");
}

/// Asserts that a build node whose `oci` certificate is not a certificate is refused at start
/// with exit status 2, before the cache directory is made, as a storage node's front is.
#[tokio::test]
async fn a_build_node_with_a_bad_oci_certificate_is_refused_before_the_cache_opens() {
    let node = Node::new("tscache-cli-oci-cert");
    let key = node.key.display();
    let more = format!(", prefix = \"cas/\", tls_cert_file = \"{key}\", tls_key_file = \"{key}\"");
    let text = format!(
        "{}{}",
        node.text("", ""),
        oci_interface("127.0.0.1:0", &more)
    );
    let settings = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let nothing = |_addr: SocketAddr| async {};
    let why = serving(&settings, upstream, disk, nothing)
        .await
        .unwrap_err();
    assert_eq!(exit_status(&why), 2, "{why}");
    assert!(!node.cache_dir().exists());
}

/// Asserts that an OCI address that is taken stops the start of a build node with an error that
/// a restart may mend (exit status 1), and that the S3 listener, which was bound first, is
/// closed again: its address can be bound by someone else as soon as the start has returned.
#[tokio::test]
async fn a_taken_oci_address_stops_the_start_and_closes_the_s3_listener() {
    let node = Node::new("tscache-cli-oci-taken");
    // The taken listener is bound before the free address is chosen, so the system cannot hand the
    // same port to both.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let s3 = free.local_addr().unwrap();
    drop(free);
    let text = node.text("", "").replace("127.0.0.1:0", &s3.to_string());
    let text = format!(
        "{text}{}",
        oci_interface(&busy.to_string(), ", prefix = \"cas/\"")
    );
    let settings = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let nothing = |_addr: SocketAddr| async {};
    let why = serving(&settings, upstream, disk, nothing)
        .await
        .unwrap_err();
    assert!(why.to_string().contains(&busy.to_string()), "{why}");
    assert_eq!(exit_status(&why), 1, "{why}");
    let again = std::net::TcpListener::bind(s3);
    assert!(again.is_ok(), "the S3 address is still held");
}

/// Asserts that a build node serves its S3 port on 127.0.0.1 as well as on the configured
/// address, and answers `/readyz` on both, with the configured address first in `ready`.
#[tokio::test]
async fn a_build_node_also_serves_the_s3_port_on_loopback() {
    let node = Node::new("tscache-cli-loopback");
    let free = std::net::TcpListener::bind((beside_loopback(), 0)).unwrap();
    let configured = free.local_addr().unwrap();
    drop(free);
    let text = node
        .text("", "")
        .replace("127.0.0.1:0", &configured.to_string());
    let settings = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let loopback = SocketAddr::from(([127, 0, 0, 1], configured.port()));
    let work = |bound: SocketAddr| async move {
        assert_eq!(bound, configured);
        assert_eq!(probe(configured, "/readyz").await.0, 200);
        assert_eq!(probe(loopback, "/readyz").await.0, 200);
    };
    serving(&settings, upstream, disk, work).await.unwrap();
}

/// Asserts that a loopback port in use stops the start with an error that says loopback and the
/// port, and that the configured address, bound first, is released again.
#[tokio::test]
async fn a_taken_loopback_port_stops_the_start_of_a_build_node() {
    let node = Node::new("tscache-cli-loopback-taken");
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let configured = SocketAddr::from((beside_loopback(), port));
    let text = node
        .text("", "")
        .replace("127.0.0.1:0", &configured.to_string());
    let settings = settings_from_text(&text, QUICK)
        .unwrap()
        .into_cache()
        .unwrap();
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let nothing = |_addr: SocketAddr| async {};
    let why = serving(&settings, upstream, disk, nothing)
        .await
        .unwrap_err();
    let named = why
        .downcast_ref::<LoopbackBind>()
        .expect("a loopback error");
    assert_eq!(named.addr, SocketAddr::from(([127, 0, 0, 1], port)));
    let text = why.to_string();
    assert!(
        text.contains("loopback") && text.contains(&port.to_string()),
        "{text}"
    );
    assert_eq!(exit_status(&why), 1, "{why}");
    assert!(
        std::net::TcpListener::bind(configured).is_ok(),
        "still held"
    );
}

/// Asserts the times of the loops beside a cache's server: a cache at the defaults has the passes
/// every 10 s, the lock every second, the scrub reading its rate each second and rounds counted
/// in seconds; and a cache with other intervals has them, with the scrub's bytes a tick the rate
/// for the tick's length (a rate of 100 B/s and a tick of 2.5 s are 250 B), the rounds counted
/// in ticks, and no scrub staying none.
#[test]
fn the_loops_have_the_times_of_the_settings() {
    use super::cache_cli::Loops;
    let config = CacheConfig::new("/c", 1000, Vec::new());
    let hour = Duration::from_secs(3600);
    let secs = Duration::from_secs;
    let loops = Loops::of(&config, Some(100), hour);
    let expected = Loops {
        pass: secs(10),
        lock: secs(1),
        tick: secs(1),
        per_tick: Some(100),
        min_round: 3600,
    };
    assert_eq!(loops, expected);
    let mut config = config;
    config.pass_interval = secs(30);
    config.lock_interval = Duration::from_millis(250);
    config.scrub_tick = Duration::from_millis(2500);
    let loops = Loops::of(&config, Some(100), hour);
    assert_eq!(loops.pass, secs(30));
    assert_eq!(loops.lock, Duration::from_millis(250));
    assert_eq!(loops.tick, Duration::from_millis(2500));
    assert_eq!(loops.per_tick, Some(250));
    assert_eq!(loops.min_round, 1440);
    assert_eq!(Loops::of(&config, None, Duration::ZERO).per_tick, None);
    assert_eq!(Loops::of(&config, None, Duration::ZERO).min_round, 0);
    // A rate too small for the tick still reads a byte a tick, and a minimum between rounds that
    // is not a whole number of ticks is rounded up to the next tick.
    config.scrub_tick = Duration::from_millis(1);
    assert_eq!(Loops::of(&config, Some(100), hour).per_tick, Some(1));
    assert_eq!(Loops::of(&config, Some(1500), hour).per_tick, Some(2));
    config.scrub_tick = secs(1);
    assert_eq!(
        Loops::of(&config, None, Duration::from_millis(1500)).min_round,
        2
    );
    // A tick of no length is read as a millisecond, and a rate that overflows is the most.
    config.scrub_tick = Duration::ZERO;
    assert_eq!(Loops::of(&config, Some(1_000), hour).per_tick, Some(1));
    config.scrub_tick = Duration::from_secs(u64::MAX);
    assert_eq!(
        Loops::of(&config, Some(u64::MAX), hour).per_tick,
        Some(u64::MAX)
    );
}

/// Asserts that the backlog given to the bind of a node with a local cache is the one every one
/// of its sockets listens with, the configured address and the loopback socket added for the
/// cache: with a backlog of 1, of six connections no more than the queue and the one the kernel
/// lets over it are established while nothing accepts; with a larger one more than that are.
#[tokio::test]
async fn the_cache_bind_listens_with_the_backlog_given_on_every_socket() {
    let configured = [SocketAddr::from((beside_loopback(), 0))];
    let small = bind_cache_s3(&configured, 1).expect("bound");
    assert_eq!(small.len(), 2);
    for listener in &small {
        let at = listener.local_addr().expect("an address");
        let held = established_unaccepted(at, 6).await;
        assert!((1..=3).contains(&held), "{held} established on {at}");
    }
    let large = bind_cache_s3(&configured, 1024).expect("bound");
    for listener in &large {
        let at = listener.local_addr().expect("an address");
        assert!(established_unaccepted(at, 6).await > 3, "{at}");
    }
}
