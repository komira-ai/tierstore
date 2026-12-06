//! The provider as the start of a cache node serves it: bound beside the S3 front from the node's
//! `mount-provider` interface, a source prepared, mounted and released over the socket from a tree
//! list in the node's upstream, and the socket gone when the node has drained; and, on a node whose
//! provider is not served, every `Prepare` and `Mount` answered `UNAVAILABLE` over the socket; and
//! the service answered under both of its package names, tierstore's `tierstore.mount.v1` and the
//! `jobscheduler.provider.v1` it was first served under, the same for the same call.

use std::fmt::Debug;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use tierstore_trees_api::prost::Message;
use tierstore_trees_api::provider::v1::{
    MountMode, MountRequest, MountResponse, PrepareRequest, PrepareResponse, ReleaseRequest,
    ReleaseResponse, SweepRequest, SweepResponse,
};
use tonic::Code;

use super::super::Drained;
use super::super::cache_cli_tests::{Node, cold_put, serving};
use super::super::config_cache::CacheSettings;
use super::super::local_cache::pack_testing::Pack;
use super::super::local_cache::{Disk, SystemDisk};
use super::NOT_PREPARED_HERE;
use super::check::TREES;
use super::sources::no_fs;
use super::testing::{AGENT, Client, MOUNT, READ_ONLY, Rig, listening, source, tree_objects};
use crate::{Backend, FaultyBackend, MemoryBackend};

/// The `mount-provider` interface of a node, on `socket`, under the tests' mount.
fn provider_interface(socket: &std::path::Path) -> String {
    format!(
        "\n[[interface]]\ntype   = \"mount-provider\"\nparams = {{ socket = \"{}\", mountpoint = \"{MOUNT}\" }}\n",
        socket.display()
    )
}

/// The settings of a cache node whose file has a `mount-provider` interface on `socket` and the
/// `fs` interface that serves its mount, as a file must (a provider with no `fs` interface is
/// refused at load), with the file system itself left out: the test mounts none.
fn settings_of(node: &Node, socket: &std::path::Path) -> CacheSettings {
    let (uid, gid) = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    let fs = format!(
        "\n[[interface]]\ntype = \"fs\"\n[interface.params]\nmountpoint = \"{MOUNT}\"\nclient_group = \"{gid}\"\nowner = \"{uid}:{gid}\"\n"
    );
    let mut settings = node.settings("", &format!("{}{fs}", provider_interface(socket)));
    settings.fs = None;
    settings
}

/// Asserts that a cache node whose file has a `mount-provider` interface serves the provider on
/// its socket while it serves: a prepare of a tree list in the node's upstream, a mount that
/// answers the source's directory under the interface's mount, and a release; and that the socket
/// is gone when the node has drained. The mount is taken as served, as an `fs` interface of the
/// file makes it (the test mounts none).
#[tokio::test]
async fn a_cache_node_serves_its_mount_provider_beside_the_s3_front() {
    let fake = FakeS3::start().await;
    let node = Node::new("prov-node").over(fake.endpoint());
    let socket = node.cache_dir().with_file_name("provider.sock");
    let settings = settings_of(&node, &socket);
    assert!(settings.provider.as_ref().expect("a provider").served);
    let memory = Arc::new(MemoryBackend::new());
    let pack = Pack::new("cas/pack/one", &[1000, 2000, 3000]);
    let [(key, list), (sidecar, l2)] = tree_objects(&pack);
    // The upstream holds the objects, and so does the cold store, which the node's read path asks
    // what an object is before the cache reads it from the upstream.
    for (at, bytes) in [
        (&pack.key, pack.bytes().to_vec()),
        (&key, list),
        (&sidecar, l2),
    ] {
        memory.put(at, Bytes::from(bytes.clone())).await.unwrap();
        cold_put(&fake, at, &bytes).await;
    }
    let upstream: Arc<dyn Backend> = Arc::new(FaultyBackend::new(memory));
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let path = socket.clone();
    let work = |_| async move {
        let mut client = Client::connect(&path).await;
        let prepare = PrepareRequest {
            source: source("js.1", 0),
            r#ref: key,
            mode: READ_ONLY,
            host: String::new(),
        };
        let _: PrepareResponse = client.call("Prepare", &prepare).await.unwrap();
        let mount = MountRequest {
            source: source("js.1", 0),
        };
        let mounted: MountResponse = client.call("Mount", &mount).await.unwrap();
        assert_eq!(
            mounted.path,
            Rig::path_of("js.1", 0).to_string_lossy().into_owned()
        );
        let release = ReleaseRequest {
            source: source("js.1", 0),
        };
        let _: ReleaseResponse = client.call("Release", &release).await.unwrap();
    };
    let drained = serving(&settings, upstream, disk, work).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
    assert!(!socket.exists());
}

/// Asserts that a cache node with a mount provider has the update check's objects in front of its
/// upstream: with nothing of the check in the upstream, the tree of the check is prepared and
/// mounted over the socket (from its sidecar), read from no store, and released, and nothing is
/// written to the upstream. Catches a node whose update check would need
/// the objects in the store, or the network.
#[tokio::test]
async fn a_cache_node_answers_the_check_trees_without_its_upstream() {
    use crate::server::update_hook::MountProvider as _;
    use crate::server::update_hook::machine::{ProviderSocket, ProviderTimes};

    let node = Node::new("prov-node-check");
    let socket = node.cache_dir().with_file_name("provider.sock");
    let settings = settings_of(&node, &socket);
    let memory = Arc::new(MemoryBackend::new());
    let upstream: Arc<dyn Backend> = Arc::new(FaultyBackend::new(memory.clone()));
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let path = socket.clone();
    let work = |_| async move {
        listening(&path).await;
        let answers = tokio::task::spawn_blocking(move || {
            let client = ProviderSocket::new("/".into(), ProviderTimes::default());
            let mut answers = Vec::new();
            for tree in TREES {
                answers.push(
                    client
                        .prepare(&path, tree.index, &tree.key())
                        .map(|()| None),
                );
                answers.push(client.mount(&path, tree.index).map(Some));
                answers.push(client.release(&path, tree.index).map(|()| None));
            }
            answers
        })
        .await
        .unwrap();
        for answer in answers {
            assert!(answer.is_ok(), "{answer:?}");
        }
    };
    let drained = serving(&settings, upstream, disk, work).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
    assert!(memory.list("").await.unwrap().is_empty());
}

/// Asserts that a cache node whose provider is not served (its mount is not served by any
/// process) still serves the provider's socket, and answers its `Prepare` and `Mount`
/// `UNAVAILABLE` with the reason that names the mount no process serves, over the wire as the
/// agent reads it, and its `Release` with success; and that the socket is gone when the node has
/// drained. A file can no longer make such a provider (a `mount-provider` interface with no `fs`
/// interface is refused at load), so the test loads a file with both and clears `served`, as a
/// start whose file system is gone would leave it. Catches a node that answers the agent a
/// directory under a mount nothing serves, which fails the job's start on every try.
#[tokio::test]
async fn a_cache_node_with_no_fs_interface_answers_its_provider_unavailable() {
    let node = Node::new("prov-node-no-fs");
    let socket = node.cache_dir().with_file_name("provider.sock");
    let mut settings = settings_of(&node, &socket);
    settings.provider.as_mut().expect("a provider").served = false;
    let upstream: Arc<dyn Backend> = Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())));
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let pack = Pack::new("cas/pack/one", &[1000, 2000, 3000]);
    let [(key, _), _] = tree_objects(&pack);
    let path = socket.clone();
    let work = |_| async move {
        let mut client = Client::connect(&path).await;
        let why = no_fs(MOUNT.as_ref());
        let prepare = PrepareRequest {
            source: source("js.1", 0),
            r#ref: key,
            mode: READ_ONLY,
            host: String::new(),
        };
        let refused = client
            .call::<PrepareResponse>("Prepare", &prepare)
            .await
            .unwrap_err();
        assert_eq!(
            (refused.code(), refused.message()),
            (Code::Unavailable, why.as_str())
        );
        let mount = MountRequest {
            source: source("js.1", 0),
        };
        let refused = client
            .call::<MountResponse>("Mount", &mount)
            .await
            .unwrap_err();
        assert_eq!(
            (refused.code(), refused.message()),
            (Code::Unavailable, why.as_str())
        );
        let release = ReleaseRequest {
            source: source("js.1", 0),
        };
        let _: ReleaseResponse = client.call("Release", &release).await.unwrap();
    };
    let drained = serving(&settings, upstream, disk, work).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
    assert!(!socket.exists());
}

/// tierstore's package name of the service, as a client that has moved to it names it.
const TIERSTORE: &str = "tierstore.mount.v1";

/// The package name the service was first served under, as a job agent of today names it.
const JOBSCHEDULER: &str = "jobscheduler.provider.v1";

/// The path on the wire of a call of `method` of the service named in `package`.
fn path_in(package: &str, method: &str) -> String {
    format!("/{package}.MountProvider/{method}")
}

/// Serves a cache node whose upstream holds one tree, as [`tree_objects`] stores it, and runs
/// `work` with the provider's socket and the tree's key; asserts the node drains with nothing
/// abandoned.
async fn with_one_tree<F, Fut>(name: &str, work: F)
where
    F: FnOnce(PathBuf, String) -> Fut,
    Fut: Future<Output = ()>,
{
    let node = Node::new(name);
    let socket = node.cache_dir().with_file_name("provider.sock");
    let settings = settings_of(&node, &socket);
    let memory = Arc::new(MemoryBackend::new());
    let pack = Pack::new("cas/pack/one", &[1000, 2000, 3000]);
    memory
        .put(&pack.key, Bytes::copy_from_slice(pack.bytes()))
        .await
        .unwrap();
    let [(key, list), (sidecar, l2)] = tree_objects(&pack);
    memory.put(&key, Bytes::from(list)).await.unwrap();
    memory.put(&sidecar, Bytes::from(l2)).await.unwrap();
    let upstream: Arc<dyn Backend> = Arc::new(FaultyBackend::new(memory));
    let disk: Arc<dyn Disk> = Arc::new(SystemDisk);
    let drained = serving(&settings, upstream, disk, |_| work(socket, key))
        .await
        .unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
}

/// A client naming the service in `package` prepares, mounts and releases the tree at `key` as
/// the source `run`/0 over the socket at `socket`, and is answered the source's directory under
/// the mount.
async fn mounts_the_tree_under(package: &str, socket: PathBuf, key: String, run: &str) {
    let mut client = Client::connect(&socket).await;
    let prepare = PrepareRequest {
        source: source(run, 0),
        r#ref: key,
        mode: READ_ONLY,
        host: String::new(),
    };
    let _: PrepareResponse = client
        .call_at(&path_in(package, "Prepare"), &prepare)
        .await
        .unwrap();
    let mount = MountRequest {
        source: source(run, 0),
    };
    let mounted: MountResponse = client
        .call_at(&path_in(package, "Mount"), &mount)
        .await
        .unwrap();
    assert_eq!(
        mounted.path,
        Rig::path_of(run, 0).to_string_lossy().into_owned()
    );
    let release = ReleaseRequest {
        source: source(run, 0),
    };
    let _: ReleaseResponse = client
        .call_at(&path_in(package, "Release"), &release)
        .await
        .unwrap();
}

/// Asserts that a client that names the service by tierstore's package, `tierstore.mount.v1`,
/// prepares, mounts and releases a tree over the socket and is answered the source's directory.
/// Catches a provider that serves the service under the old package name alone.
#[tokio::test]
async fn a_client_of_the_tierstore_name_mounts_a_tree() {
    with_one_tree("prov-name-new", |socket, key| {
        mounts_the_tree_under(TIERSTORE, socket, key, "js.1")
    })
    .await;
}

/// Asserts that a client that names the service by the package it was first served under,
/// `jobscheduler.provider.v1` (every job agent deployed today), still prepares, mounts and
/// releases a tree over the socket. Catches a provider that moved to the new name and dropped
/// the old one, which would refuse every job of a node whose agent has not moved.
#[tokio::test]
async fn a_client_of_the_jobscheduler_name_still_mounts_a_tree() {
    with_one_tree("prov-name-old", |socket, key| {
        mounts_the_tree_under(JOBSCHEDULER, socket, key, "js.1")
    })
    .await;
}

/// Asserts that one client may name the service both ways on one connection, one source by each,
/// and each is placed: the two names reach one provider, not two.
#[tokio::test]
async fn both_names_reach_one_provider_on_one_socket() {
    with_one_tree("prov-name-both", |socket, key| async move {
        mounts_the_tree_under(TIERSTORE, socket.clone(), key.clone(), "js.1").await;
        mounts_the_tree_under(JOBSCHEDULER, socket.clone(), key.clone(), "js.2").await;
        let mut client = Client::connect(&socket).await;
        let prepare = |run| PrepareRequest {
            source: source(run, 0),
            r#ref: key.clone(),
            mode: READ_ONLY,
            host: String::new(),
        };
        let _: PrepareResponse = client
            .call_at(&path_in(TIERSTORE, "Prepare"), &prepare("js.3"))
            .await
            .unwrap();
        let mount = MountRequest {
            source: source("js.3", 0),
        };
        let mounted: MountResponse = client
            .call_at(&path_in(JOBSCHEDULER, "Mount"), &mount)
            .await
            .unwrap();
        assert_eq!(
            mounted.path,
            Rig::path_of("js.3", 0).to_string_lossy().into_owned()
        );
    })
    .await;
}

/// The answer to one call: the message, or the code and reason of the refusal.
type Answer<A> = Result<A, (Code, String)>;

/// The answers to `message` sent as `method` under each name, tierstore's first, on `client`;
/// asserts they are the same.
async fn under_both<A: Message + Default + PartialEq + Debug>(
    client: &mut Client,
    method: &str,
    message: &impl Message,
) -> Answer<A> {
    let mut answers = Vec::new();
    for package in [TIERSTORE, JOBSCHEDULER] {
        let answer: Result<A, _> = client.call_at(&path_in(package, method), message).await;
        answers.push(answer.map_err(|status| (status.code(), status.message().to_owned())));
    }
    let old = answers.pop().expect("two answers");
    let new = answers.pop().expect("two answers");
    assert_eq!(
        new, old,
        "{method} answered differently under the two names"
    );
    new
}

/// Asserts that the two names answer the same for the same call, a success or a refusal, for
/// every method: a `Prepare` of a source, again (idempotent), with another ref, with a ref that is
/// no tree list's key, with a mode the provider refuses and with no source; a `Mount` of a
/// prepared source and of one never prepared; a `Sweep` that keeps the run; a `Release` and a
/// second `Release`. Each refusal's code and reason are the provider's own. Catches a second service under the new name that
/// drifts from the first, or a refusal that one name gives and the other does not.
#[tokio::test]
async fn the_two_names_answer_the_same_for_the_same_call() {
    with_one_tree("prov-name-same", |socket, key| async move {
        let mut client = Client::connect(&socket).await;
        let prepare = |r#ref: &str, mode| PrepareRequest {
            source: source("js.1", 0),
            r#ref: r#ref.to_owned(),
            mode,
            host: String::new(),
        };
        let prepared: Answer<PrepareResponse> =
            under_both(&mut client, "Prepare", &prepare(&key, READ_ONLY)).await;
        assert_eq!(prepared, Ok(PrepareResponse::default()));
        let again: Answer<PrepareResponse> =
            under_both(&mut client, "Prepare", &prepare(&key, READ_ONLY)).await;
        assert_eq!(again, Ok(PrepareResponse::default()));
        let another = format!("cas/l/{}", "0".repeat(64));
        let other: Answer<PrepareResponse> =
            under_both(&mut client, "Prepare", &prepare(&another, READ_ONLY)).await;
        assert_eq!(
            other,
            Err((
                Code::FailedPrecondition,
                format!("the source was prepared with another ref, {key}")
            ))
        );
        let malformed: Answer<PrepareResponse> =
            under_both(&mut client, "Prepare", &prepare("cas/l/other", READ_ONLY)).await;
        assert_eq!(
            malformed,
            Err((
                Code::InvalidArgument,
                "the ref is not the key of a tree list: cas/l/ and 64 lowercase hex digits"
                    .to_owned()
            ))
        );
        let writable: Answer<PrepareResponse> = under_both(
            &mut client,
            "Prepare",
            &prepare(&key, MountMode::ReadWrite.into()),
        )
        .await;
        assert_eq!(
            writable,
            Err((
                Code::FailedPrecondition,
                "tierstore makes read-only trees: the mode must be READ_ONLY".to_owned()
            ))
        );
        let sourceless = PrepareRequest {
            source: None,
            ..prepare(&key, READ_ONLY)
        };
        let nameless: Answer<PrepareResponse> =
            under_both(&mut client, "Prepare", &sourceless).await;
        assert_eq!(
            nameless,
            Err((Code::InvalidArgument, "no source".to_owned()))
        );

        let mount = |run| MountRequest {
            source: source(run, 0),
        };
        let mounted: Answer<MountResponse> = under_both(&mut client, "Mount", &mount("js.1")).await;
        assert_eq!(
            mounted.map(|answer| answer.path),
            Ok(Rig::path_of("js.1", 0).to_string_lossy().into_owned())
        );
        let unknown: Answer<MountResponse> = under_both(&mut client, "Mount", &mount("js.9")).await;
        assert_eq!(
            unknown,
            Err((Code::Unavailable, NOT_PREPARED_HERE.to_owned()))
        );

        let sweep = SweepRequest {
            agent: AGENT.to_owned(),
            keep: vec!["js.1".to_owned()],
            keep_attempts: Vec::new(),
        };
        let swept: Answer<SweepResponse> = under_both(&mut client, "Sweep", &sweep).await;
        assert_eq!(swept, Ok(SweepResponse { released: 0 }));

        let release = ReleaseRequest {
            source: source("js.1", 0),
        };
        let released: Answer<ReleaseResponse> = under_both(&mut client, "Release", &release).await;
        assert_eq!(released, Ok(ReleaseResponse::default()));
    })
    .await;
}

/// Asserts that a call whose path names neither package exactly, or a method the service does not
/// have, is answered `UNIMPLEMENTED` and reaches no method: a method unknown under each name, a
/// service of another name under each package, another version of the old package, another
/// package, the old package's service with no method, and the old package's prefix with no `/`
/// after the service. Catches a server that takes a path for the service by a prefix of its name.
#[tokio::test]
async fn a_path_of_neither_name_is_unimplemented() {
    with_one_tree("prov-name-none", |socket, key| async move {
        let mut client = Client::connect(&socket).await;
        let prepare = PrepareRequest {
            source: source("js.1", 0),
            r#ref: key,
            mode: READ_ONLY,
            host: String::new(),
        };
        for path in [
            "/tierstore.mount.v1.MountProvider/Unmount",
            "/jobscheduler.provider.v1.MountProvider/Unmount",
            "/tierstore.mount.v1.MountProviders/Prepare",
            "/jobscheduler.provider.v1.MountProviders/Prepare",
            "/jobscheduler.provider.v2.MountProvider/Prepare",
            "/other.v1.MountProvider/Prepare",
            "/jobscheduler.provider.v1.MountProvider/",
            "/jobscheduler.provider.v1.MountProviderPrepare",
        ] {
            let refused = client
                .call_at::<PrepareResponse>(path, &prepare)
                .await
                .unwrap_err();
            assert_eq!(refused.code(), Code::Unimplemented, "{path}");
        }
        let mount = MountRequest {
            source: source("js.1", 0),
        };
        let unknown = client
            .call_at::<MountResponse>(&path_in(TIERSTORE, "Mount"), &mount)
            .await
            .unwrap_err();
        assert_eq!(
            (unknown.code(), unknown.message()),
            (Code::Unavailable, NOT_PREPARED_HERE)
        );
    })
    .await;
}
