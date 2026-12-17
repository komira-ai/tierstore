//! The provider on its socket: the four calls and a refusal over gRPC, the codes and the bound of a
//! refusal's reason, a tree with no L2 sidecar mounted from its list, and when the socket is bound,
//! rebound, kept through a hand-over and removed, and a call's wait for the cache's write role.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tierstore_testkit::dir::TestDir;
use tierstore_trees_api::provider::v1::{
    KeptAttempt, MountRequest, MountResponse, PrepareRequest, PrepareResponse, ReleaseRequest,
    ReleaseResponse, SweepRequest, SweepResponse,
};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tonic::Code;

use super::listener::CALL_WAIT;
use super::service::status_of;
use super::socket::{REBIND_PAUSE, bind_socket};
use super::testing::{AGENT, Client, READ_ONLY, Rig, attempt_of, member, settings, source};
use super::{
    HANDED_OVER, MAX_REASON_BYTES, NO_WRITER, Provider, ProviderError, WRITER_WAIT, serve,
};
use crate::server::local_cache::testing::{until, wait_advancing};
use crate::server::local_cache::{LocalCache, Mode, Tick};
use crate::{Op, TreeList};

/// The directory of a socket, and the path of the socket in it.
struct Place {
    _dir: TestDir,
    path: PathBuf,
}

impl Place {
    fn new(name: &str) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let path = dir.path().join("provider.sock");
        Self { _dir: dir, path }
    }
}

/// The provider served on a socket in a task, and the means to stop it.
struct Served {
    halt: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Served {
    fn start(provider: &Provider, cache: &LocalCache, path: &Path) -> Self {
        Self::start_of(provider, cache, path, None)
    }

    /// The provider served on a socket of the group `group`, if there is one.
    fn start_of(provider: &Provider, cache: &LocalCache, path: &Path, group: Option<u32>) -> Self {
        let halt = Arc::new(Notify::new());
        let (provider, cache, path) = (provider.clone(), cache.clone(), path.to_owned());
        let notify = Arc::clone(&halt);
        let task = tokio::spawn(async move { serve(provider, &cache, &path, group, notify).await });
        Self { halt, task }
    }

    async fn stop(self) {
        self.halt.notify_one();
        self.task.await.unwrap();
    }
}

/// Asserts that the attempt of a source and the runs a sweep keeps from an attempt on reach the
/// provider over the socket: two attempts of one source are prepared and mounted at their own
/// directories, a late release of the first leaves the second placed, and a sweep that keeps the
/// run from attempt 3 releases the second.
#[tokio::test]
async fn attempts_are_answered_over_the_socket() {
    let rig = Rig::new("prov-socket-attempt").await;
    let place = Place::new("prov-socket-attempt");
    let served = Served::start(&rig.provider, &rig.bench.rig.cache, &place.path);
    let mut client = Client::connect(&place.path).await;
    for attempt in [1, 2] {
        let prepare = PrepareRequest {
            source: attempt_of("js.1", 0, attempt),
            r#ref: rig.key.clone(),
            mode: READ_ONLY,
            host: "host-1".into(),
        };
        let _: PrepareResponse = client.call("Prepare", &prepare).await.unwrap();
        let mount = MountRequest {
            source: attempt_of("js.1", 0, attempt),
        };
        let mounted: MountResponse = client.call("Mount", &mount).await.unwrap();
        let expected =
            Path::new(super::testing::MOUNT).join(Rig::attempt_place_of("js.1", 0, attempt));
        assert_eq!(mounted.path, expected.to_string_lossy());
    }
    let release = ReleaseRequest {
        source: attempt_of("js.1", 0, 1),
    };
    let _: ReleaseResponse = client.call("Release", &release).await.unwrap();
    let placed = vec![Rig::attempt_place_of("js.1", 0, 2)];
    assert_eq!(rig.bench.store.mount_paths(), placed);
    let sweep = SweepRequest {
        agent: AGENT.into(),
        keep: vec!["js.1".into()],
        keep_attempts: vec![KeptAttempt {
            run: "js.1".into(),
            attempt: 3,
        }],
    };
    let swept: SweepResponse = client.call("Sweep", &sweep).await.unwrap();
    assert_eq!(swept.released, 1);
    assert!(rig.bench.store.mount_paths().is_empty());
    served.stop().await;
}

/// Asserts the code of each answer that is not a success, and that a reason over the contract's
/// bound is cut to it at a character boundary.
#[test]
fn a_refusal_is_its_code_and_a_bounded_reason() {
    let invalid = status_of(ProviderError::Invalid("bad".into()));
    assert_eq!(
        (invalid.code(), invalid.message()),
        (Code::InvalidArgument, "bad")
    );
    let refused = status_of(ProviderError::Refused("no".into()));
    assert_eq!(
        (refused.code(), refused.message()),
        (Code::FailedPrecondition, "no")
    );
    let later = status_of(ProviderError::Unavailable("later".into()));
    assert_eq!(
        (later.code(), later.message()),
        (Code::Unavailable, "later")
    );
    assert_eq!(MAX_REASON_BYTES, 256);
    let exact = "x".repeat(MAX_REASON_BYTES);
    assert_eq!(
        status_of(ProviderError::Refused(exact.clone())).message(),
        exact
    );
    let long = format!("a{}", "é".repeat(200));
    let cut = status_of(ProviderError::Refused(long.clone()));
    assert_eq!(cut.message().len(), 255);
    assert!(long.starts_with(cut.message()));
}

/// Asserts that a provider whose interface names a `client_group` serves its socket mode 0660 and
/// of that group (one of this user's groups other than its own, when it has one), and answers a
/// call on it.
#[tokio::test]
async fn a_provider_with_a_client_group_serves_a_socket_of_that_group() {
    use std::os::unix::fs::MetadataExt as _;
    let rig = Rig::new("prov-socket-group").await;
    let place = Place::new("prov-socket-group");
    let own = rustix::process::getegid().as_raw();
    let group = rustix::process::getgroups()
        .unwrap()
        .into_iter()
        .map(rustix::process::Gid::as_raw)
        .find(|group| *group != own)
        .unwrap_or(own);
    let served = Served::start_of(
        &rig.provider,
        &rig.bench.rig.cache,
        &place.path,
        Some(group),
    );
    let mut client = Client::connect(&place.path).await;
    let meta = std::fs::metadata(&place.path).unwrap();
    assert_eq!((meta.mode() & 0o777, meta.gid()), (0o660, group));
    let release = ReleaseRequest {
        source: source("js.1", 0),
    };
    let released: ReleaseResponse = client.call("Release", &release).await.unwrap();
    assert_eq!(released, ReleaseResponse {});
    served.stop().await;
}

/// Asserts the four calls over the socket, as the agent makes them: a prepare, a mount that answers
/// the directory, a sweep that keeps the run, and a release; and a refusal with its code and
/// reason. The socket is mode 0600, and is gone when the provider stops.
#[tokio::test]
async fn the_four_calls_are_answered_over_the_socket() {
    let rig = Rig::new("prov-socket").await;
    let place = Place::new("prov-socket");
    let served = Served::start(&rig.provider, &rig.bench.rig.cache, &place.path);
    let mut client = Client::connect(&place.path).await;
    let mode = std::fs::metadata(&place.path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let prepare = PrepareRequest {
        source: source("js.1", 0),
        r#ref: rig.key.clone(),
        mode: READ_ONLY,
        host: "host-1".into(),
    };
    let prepared: PrepareResponse = client.call("Prepare", &prepare).await.unwrap();
    assert_eq!(prepared, PrepareResponse {});
    let mount = MountRequest {
        source: source("js.1", 0),
    };
    let mounted: MountResponse = client.call("Mount", &mount).await.unwrap();
    assert_eq!(
        mounted.path,
        Rig::path_of("js.1", 0).to_string_lossy().into_owned()
    );
    let sweep = SweepRequest {
        agent: AGENT.into(),
        keep: vec!["js.1".into()],
        keep_attempts: Vec::new(),
    };
    let swept: SweepResponse = client.call("Sweep", &sweep).await.unwrap();
    assert_eq!(swept.released, 0);
    let release = ReleaseRequest {
        source: source("js.1", 0),
    };
    let released: ReleaseResponse = client.call("Release", &release).await.unwrap();
    assert_eq!(released, ReleaseResponse {});
    assert!(rig.bench.store.mount_paths().is_empty());
    let bad = PrepareRequest {
        r#ref: "cas/l/short".into(),
        ..prepare
    };
    let refused = client
        .call::<PrepareResponse>("Prepare", &bad)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument);
    assert_eq!(
        refused.message(),
        "the ref is not the key of a tree list: cas/l/ and 64 lowercase hex digits"
    );
    let mount_unprepared = MountRequest {
        source: source("js.9", 0),
    };
    let refused = client
        .call::<MountResponse>("Mount", &mount_unprepared)
        .await
        .unwrap_err();
    assert_eq!(
        (refused.code(), refused.message()),
        (Code::Unavailable, "the source is not prepared here")
    );
    let release_none = ReleaseRequest { source: None };
    let refused = client
        .call::<ReleaseResponse>("Release", &release_none)
        .await
        .unwrap_err();
    assert_eq!(
        (refused.code(), refused.message()),
        (Code::InvalidArgument, "no source")
    );
    let sweep_none = SweepRequest {
        agent: String::new(),
        keep: Vec::new(),
        keep_attempts: Vec::new(),
    };
    let refused = client
        .call::<SweepResponse>("Sweep", &sweep_none)
        .await
        .unwrap_err();
    assert_eq!(
        (refused.code(), refused.message()),
        (Code::InvalidArgument, "the agent is 1 to 120 bytes")
    );
    // A connection that closes is reaped, and the next is served.
    drop(client);
    let mut next = Client::connect(&place.path).await;
    let swept: SweepResponse = next.call("Sweep", &sweep).await.unwrap();
    assert_eq!(swept.released, 0);
    served.stop().await;
    assert!(!place.path.exists());
}

/// Asserts that a tree whose version 2 list is in the store but whose L2 sidecar (`cas/l2/<id>`) is
/// not is mounted over the socket from its list: `Mount` answers the source's directory, and a
/// `Mount` asked again answers the same; the list is read once, and the preparation is counted
/// once as a missing sidecar and once as a tree placed from its list, and as no refusal.
#[tokio::test]
async fn a_tree_with_no_sidecar_is_mounted_from_its_list_and_counted() {
    let rig = Rig::new("prov-no-sidecar").await;
    let place = Place::new("prov-no-sidecar");
    let served = Served::start(&rig.provider, &rig.bench.rig.cache, &place.path);
    let mut client = Client::connect(&place.path).await;
    let list = TreeList {
        entries: vec![member(&rig.bench.pack, "only", 0, 0o644)],
    };
    let key = rig.put_bytes(&list.encode_v2().unwrap()).await;
    let prepare = PrepareRequest {
        source: source("js.1", 0),
        r#ref: key.clone(),
        mode: READ_ONLY,
        host: "host-1".into(),
    };
    let prepared: PrepareResponse = client.call("Prepare", &prepare).await.unwrap();
    assert_eq!(prepared, PrepareResponse {});
    let mount = MountRequest {
        source: source("js.1", 0),
    };
    for _ in 0..2 {
        let mounted: MountResponse = client.call("Mount", &mount).await.unwrap();
        assert_eq!(
            mounted.path,
            Rig::path_of("js.1", 0).to_string_lossy().into_owned()
        );
    }
    let metricz = rig.bench.rig.cache.metrics();
    for counted in [
        "tierstore_list_refused_total{reason=\"missing_sidecar\"} 0\n",
        "tierstore_list_refused_total{reason=\"v1_list\"} 0\n",
        "tierstore_l2_sidecar_missing_total 1\n",
        "tierstore_l2_sidecar_fallback_total 1\n",
    ] {
        assert!(metricz.contains(counted), "{counted} in {metricz}");
    }
    assert!(
        rig.bench
            .store
            .locate_fs(&Rig::place_of("js.1", 0))
            .is_some()
    );
    assert_eq!(rig.bench.rig.calls_on(Op::Get, &key), 1);
    served.stop().await;
}

/// Asserts that an instance whose cache does not hold the lock of its directory binds no socket
/// (the instance that holds it answers), and binds it in the tick in which it takes the lock.
#[tokio::test]
async fn a_read_only_instance_binds_nothing_until_it_takes_the_lock() {
    let rig = Rig::new("prov-socket-wait").await;
    let place = Place::new("prov-socket-wait");
    let holder = rig.bench.rig.locked();
    let waiting = rig.bench.rig.locked();
    let served = Served::start(&rig.provider, &waiting, &place.path);
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!place.path.exists());
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    let mut client = Client::connect(&place.path).await;
    let sweep = SweepRequest {
        agent: AGENT.into(),
        keep: Vec::new(),
        keep_attempts: Vec::new(),
    };
    let swept: SweepResponse = client.call("Sweep", &sweep).await.unwrap();
    assert_eq!(swept.released, 0);
    served.stop().await;
}

/// Asserts that a socket that cannot be bound (its directory is not there) is tried again after a
/// pause, and is bound when the directory is made; and that a halt stops the reads of files the
/// provider had not begun. The clock is paused and moves when every task waits.
#[tokio::test(start_paused = true)]
async fn a_socket_that_cannot_be_bound_is_tried_again() {
    let rig = Rig::new("prov-socket-rebind").await;
    let place = Place::new("prov-socket-rebind");
    let dir = place.path.with_file_name("later");
    let path = dir.join("provider.sock");
    let served = Served::start(&rig.provider, &rig.bench.rig.cache, &path);
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(!path.exists());
    std::fs::create_dir(&dir).unwrap();
    wait_advancing(
        "the socket was tried again and bound",
        Duration::from_secs(1),
        || path.exists(),
    )
    .await;
    served.stop().await;
    assert!(*rig.provider.shared.stop.borrow());
    until("the socket is gone", || !path.exists()).await;
}

/// A sweep that keeps nothing: a call any provider answers.
fn sweep_all() -> SweepRequest {
    SweepRequest {
        agent: AGENT.into(),
        keep: Vec::new(),
        keep_attempts: Vec::new(),
    }
}

/// The device and inode the name `path` leads to.
fn identity(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::symlink_metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

/// Asserts that an instance that handed its writes over keeps its socket at the path, answering
/// every call `UNAVAILABLE` with [`HANDED_OVER`] at once, through pauses of its look; that once
/// another socket replaces its file it closes its socket, and the connections it had end; and that at
/// its halt it leaves the newer file. The clock is paused and moves when every task waits. It
/// would catch an old instance that removes the socket at `ready` (the path has none until the
/// successor binds), that serves a call it can no longer answer, or that takes the successor's
/// file at its halt.
#[tokio::test(start_paused = true)]
async fn a_handed_instance_answers_unavailable_until_its_successor_replaces_its_socket() {
    let rig = Rig::new("prov-socket-linger").await;
    let place = Place::new("prov-socket-linger");
    let holder = rig.bench.rig.locked();
    assert_eq!(holder.mode(), Mode::ReadWrite);
    let provider = Provider::with(rig.bench.store.clone(), holder.clone(), settings());
    let served = Served::start(&provider, &holder, &place.path);
    let mut client = Client::connect(&place.path).await;
    let ours = identity(&place.path);
    holder.hand_writes();
    let refused = client
        .call::<SweepResponse>("Sweep", &sweep_all())
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::Unavailable);
    assert_eq!(refused.message(), HANDED_OVER);
    for _ in 0..3 {
        tokio::time::advance(REBIND_PAUSE).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(identity(&place.path), ours, "the socket lingers");
    let again = client
        .call::<SweepResponse>("Sweep", &sweep_all())
        .await
        .unwrap_err();
    assert_eq!(again.message(), HANDED_OVER);
    // The successor's socket, as its bind makes it: renamed over the path.
    let (_newer, newer_file) = bind_socket(&place.path, None).unwrap();
    let newer = identity(&place.path);
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::clone(&closed);
    let _watch = tokio::spawn(async move {
        let _ = client
            .try_call::<SweepResponse>("Sweep", &sweep_all())
            .await;
        // A connection the old instance closed gives no answer to the next call.
        while client
            .try_call::<SweepResponse>("Sweep", &sweep_all())
            .await
            .is_some()
        {
            tokio::task::yield_now().await;
        }
        seen.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    wait_advancing(
        "the handed instance closed its socket and its connections",
        REBIND_PAUSE,
        || closed.load(std::sync::atomic::Ordering::SeqCst),
    )
    .await;
    served.stop().await;
    assert_eq!(identity(&place.path), newer, "the newer file is left");
    drop(newer_file);
}

/// Asserts that a call in flight when the socket closes is answered: a `Mount` waiting for its tree
/// when the provider halts gets the tree's directory once the tree is placed, on the connection it
/// was sent on, and the halt ends after it; the socket's file is gone from the close on. It would catch a close that cuts the calls of its
/// connections, which the agent counts as a provider that did not answer.
#[tokio::test]
async fn a_call_in_flight_when_the_socket_closes_is_answered() {
    let rig = Rig::new("prov-socket-close").await;
    let place = Place::new("prov-socket-close");
    let sidecar = super::testing::sidecar_key_of(&rig.key);
    let gate = rig.bench.rig.tamper.hold_key(&sidecar);
    let served = Served::start(&rig.provider, &rig.bench.rig.cache, &place.path);
    let mut client = Client::connect(&place.path).await;
    let prepare = PrepareRequest {
        source: source("js.1", 0),
        r#ref: rig.key.clone(),
        mode: READ_ONLY,
        host: "host-1".into(),
    };
    let _: PrepareResponse = client.call("Prepare", &prepare).await.unwrap();
    let mount = MountRequest {
        source: source("js.1", 0),
    };
    let mounting = tokio::spawn(async move { client.call::<MountResponse>("Mount", &mount).await });
    until("the tree's sidecar is being read", || {
        rig.bench.rig.calls_on(Op::Get, &sidecar) == 1
    })
    .await;
    let stopping = tokio::spawn(served.stop());
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!mounting.is_finished());
    assert!(!stopping.is_finished(), "the halt waits for the call");
    assert!(!place.path.exists(), "the file goes as the socket closes");
    gate.add_permits(1);
    let mounted = mounting.await.unwrap().unwrap();
    assert_eq!(
        mounted.path,
        Rig::path_of("js.1", 0).to_string_lossy().into_owned()
    );
    stopping.await.unwrap();
}

/// Asserts the bound of a close: a `Mount` that waits for its tree longer than [`CALL_WAIT`] (its own
/// wait is an hour here) when the provider halts is cut at that bound, the call failing, and the
/// halt ends. The clock is paused and moves when every task waits. It would catch a close that
/// waits for its calls for ever.
#[tokio::test(start_paused = true)]
async fn a_call_still_in_flight_at_the_bound_of_the_close_is_cut() {
    let rig = Rig::new("prov-socket-cut").await;
    let place = Place::new("prov-socket-cut");
    let sidecar = super::testing::sidecar_key_of(&rig.key);
    let _gate = rig.bench.rig.tamper.hold_key(&sidecar);
    let served = Served::start(&rig.provider, &rig.bench.rig.cache, &place.path);
    let mut client = Client::connect(&place.path).await;
    let prepare = PrepareRequest {
        source: source("js.1", 0),
        r#ref: rig.key.clone(),
        mode: READ_ONLY,
        host: "host-1".into(),
    };
    let _: PrepareResponse = client.call("Prepare", &prepare).await.unwrap();
    let mount = MountRequest {
        source: source("js.1", 0),
    };
    let mounting =
        tokio::spawn(async move { client.try_call::<MountResponse>("Mount", &mount).await });
    until("the tree's sidecar is being read", || {
        rig.bench.rig.calls_on(Op::Get, &sidecar) == 1
    })
    .await;
    // The paused clock: it moves only to the next timer once every task waits.
    let begun = tokio::time::Instant::now();
    served.stop().await;
    assert!(tokio::time::Instant::now().duration_since(begun) >= CALL_WAIT);
    assert!(mounting.await.unwrap().is_none(), "the call was cut");
}

/// Asserts that a read-only instance promised the write role at a hand-over's `ready` binds the
/// socket at once, and that a call it is asked waits for the role and is answered once the
/// cache takes it. It would catch a successor that leaves the path without a socket until it
/// takes the role (the gap a live update had), or that answers a call before it can write.
#[tokio::test]
async fn a_promised_successor_binds_at_once_and_its_call_waits_for_the_write_role() {
    let rig = Rig::new("prov-socket-promised").await;
    let place = Place::new("prov-socket-promised");
    let holder = rig.bench.rig.locked();
    let waiting = rig.bench.rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    waiting.promise_write_role();
    let provider = Provider::with(rig.bench.store.clone(), waiting.clone(), settings());
    let served = Served::start(&provider, &waiting, &place.path);
    let mut client = Client::connect(&place.path).await;
    let watchers = waiting.mode_watchers();
    let call =
        tokio::spawn(async move { client.call::<SweepResponse>("Sweep", &sweep_all()).await });
    until("the call waits for the write role", || {
        waiting.mode_watchers() > watchers
    })
    .await;
    assert!(!call.is_finished());
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    let swept = call.await.unwrap().unwrap();
    assert_eq!(swept.released, 0);
    served.stop().await;
}

/// Asserts that a call waits [`WRITER_WAIT`] for the write role and no longer: on a paused clock it
/// is still waiting a millisecond before, and is then answered `UNAVAILABLE` with [`NO_WRITER`],
/// counted as `not_ready`; and that a cache that handed its writes over is answered with
/// [`HANDED_OVER`] without a wait. It would catch a call that waits past the agent's bound for
/// the role, or one that never ends.
#[tokio::test(start_paused = true)]
async fn a_call_waits_for_the_write_role_within_its_bound() {
    let rig = Rig::new("prov-writer-wait").await;
    let holder = rig.bench.rig.locked();
    let waiting = rig.bench.rig.locked();
    let provider = Provider::with(rig.bench.store.clone(), waiting.clone(), settings());
    let asked = provider.clone();
    let watchers = waiting.mode_watchers();
    let call = tokio::spawn(async move { asked.writer().await });
    until("the call waits for the write role", || {
        waiting.mode_watchers() > watchers
    })
    .await;
    tokio::time::advance(WRITER_WAIT - Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(!call.is_finished(), "still waiting before its bound");
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(
        call.await.unwrap(),
        Err(ProviderError::Unavailable(NO_WRITER.to_owned()))
    );
    assert!(
        waiting
            .metrics()
            .contains("tierstore_provider_unavailable_total{reason=\"not_ready\"} 1"),
        "counted as not_ready"
    );
    let handed = Provider::with(rig.bench.store.clone(), holder.clone(), settings());
    holder.hand_writes();
    assert_eq!(
        handed.writer().await,
        Err(ProviderError::Unavailable(HANDED_OVER.to_owned()))
    );
}
