//! The provider as the start of a build node serves it: bound beside the S3 front from the node's
//! `mount-provider` interface, a source prepared, mounted and released over the socket from a tree
//! list in the node's upstream, and the socket gone when the node has drained; and, on a node whose
//! provider is not served, every `Prepare` and `Mount` answered `UNAVAILABLE` over the socket.

use std::sync::Arc;

use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use tierstore_trees_api::provider::v1::{
    MountRequest, MountResponse, PrepareRequest, PrepareResponse, ReleaseRequest, ReleaseResponse,
};
use tonic::Code;

use super::super::Drained;
use super::super::cache_cli_tests::{Node, cold_put, serving};
use super::super::config_cache::CacheSettings;
use super::super::local_cache::pack_testing::Pack;
use super::super::local_cache::{Disk, SystemDisk};
use super::check::TREES;
use super::sources::no_fs;
use super::testing::{Client, MOUNT, READ_ONLY, Rig, listening, source, tree_objects};
use crate::{Backend, FaultyBackend, MemoryBackend};

/// The `mount-provider` interface of a node, on `socket`, under the tests' mount.
fn provider_interface(socket: &std::path::Path) -> String {
    format!(
        "\n[[interface]]\ntype   = \"mount-provider\"\nparams = {{ socket = \"{}\", mountpoint = \"{MOUNT}\" }}\n",
        socket.display()
    )
}

/// The settings of a build node whose file has a `mount-provider` interface on `socket` and the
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

/// Asserts that a build node whose file has a `mount-provider` interface serves the provider on
/// its socket while it serves: a prepare of a tree list in the node's upstream, a mount that
/// answers the source's directory under the interface's mount, and a release; and that the socket
/// is gone when the node has drained. The mount is taken as served, as an `fs` interface of the
/// file makes it (the test mounts none).
#[tokio::test]
async fn a_build_node_serves_its_mount_provider_beside_the_s3_front() {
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

/// Asserts that a build node with a mount provider has the update check's objects in front of its
/// upstream: with nothing of the check in the upstream, the tree of the check is prepared and
/// mounted over the socket (from its sidecar), read from no store, and released, and nothing is
/// written to the upstream. Catches a node whose update check would need
/// the objects in the store, or the network.
#[tokio::test]
async fn a_build_node_answers_the_check_trees_without_its_upstream() {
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

/// Asserts that a build node whose provider is not served (its mount is not served by any
/// process) still serves the provider's socket, and answers its `Prepare` and `Mount`
/// `UNAVAILABLE` with the reason that names the mount no process serves, over the wire as the
/// agent reads it, and its `Release` with success; and that the socket is gone when the node has
/// drained. A file can no longer make such a provider (a `mount-provider` interface with no `fs`
/// interface is refused at load), so the test loads a file with both and clears `served`, as a
/// start whose file system is gone would leave it. Catches a node that answers the agent a
/// directory under a mount nothing serves, which fails the job's start on every try.
#[tokio::test]
async fn a_build_node_with_no_fs_interface_answers_its_provider_unavailable() {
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
