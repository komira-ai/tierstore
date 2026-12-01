//! The Linux build node on the file the build farm runs (`tests/live_configs/linux-build-node.toml`,
//! moved onto a scratch directory by `live_configs.rs`): started as the process starts on it, over
//! a real FUSE mount where one can be made, and asked for trees on the mount provider's socket as a
//! job agent asks. The file's own settings are all that is served from: the test changes nothing in
//! it but the mount's `allow_other` and the address of its cold store, a loopback S3 service that
//! holds what the upstream holds, which the read path of the node (the local cache's, the file
//! having no `[cache]`) asks and reads packs from.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::{Capabilities, ObjectKey, ObjectStore as _};
use tierstore_testkit::dir::TestDir;
use tierstore_trees_api::provider::v1::{
    MountRequest, MountResponse, PrepareRequest, PrepareResponse, ReleaseRequest, ReleaseResponse,
};
use tokio::sync::oneshot;

use super::{Detached, Service, Started, platform, stop};
use crate::server::Drained;
use crate::server::cache_cli::{Imaging, OnSystem, serve_cache_on};
use crate::server::cache_cli_tests::{QUICK, probe};
use crate::server::cli::Addresses;
use crate::server::config::{PerRun, settings_from_text};
use crate::server::config_cache::CacheSettings;
use crate::server::config_testing::live_configs::{
    HOST, LINUX_KEYS, linux_cold_at, linux_on, write_keys,
};
use crate::server::handoff::testing::within;
use crate::server::local_cache::Disk;
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::testing::FakeDisk;
use crate::server::provider::testing::{Client, READ_ONLY, Rig, source, tree_objects};
use crate::server::treefs::launch::Platform;
use crate::server::treefs::run::Kernel;
use crate::server::treefs::testing::{FakeManager, with_fuse};
use crate::{Backend, MemoryBackend};

/// The bytes of the file system the node's cache and put directory are on: more than the file's
/// 185 GiB budget and the put directory's 20 GiB of free space it keeps.
const DISK: u64 = 1 << 40;

/// The Linux node's settings from the farm's file moved onto `dir`, its cold store at `cold`,
/// loaded as the process loads it on a host whose accounts are the test's own.
fn settings_on(dir: &Path, cold: &str) -> CacheSettings {
    write_keys(dir, &LINUX_KEYS);
    // The service manager makes the state directory of the unit before the process starts.
    std::fs::create_dir_all(dir.join("state")).unwrap();
    let per_run = PerRun {
        host: HOST,
        ..QUICK
    };
    let mut settings = settings_from_text(&linux_cold_at(&linux_on(dir), cold), per_run)
        .unwrap()
        .into_cache()
        .unwrap();
    // A mount the test makes is its user's alone: `allow_other` needs the system's consent.
    if let Some(fs) = &mut settings.fs {
        fs.allow_other = false;
    }
    settings
}

/// The kernel's files as a node that mounts afresh sees them: a table of mounts that shows nothing
/// and no connections.
fn kernel_showing_nothing(dir: &Path) -> Kernel {
    let table = dir.join("mountinfo");
    std::fs::write(&table, "").unwrap();
    let connections = dir.join("connections");
    std::fs::create_dir_all(&connections).unwrap();
    Kernel {
        mountinfo: table,
        connections,
        device: |_| Ok(()),
    }
}

/// Starts the node of `settings` over `upstream` and a disk that has room, on `platform`.
fn start_node(settings: CacheSettings, upstream: Arc<dyn Backend>, platform: Platform) -> Started {
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, bound) = oneshot::channel::<Addresses>();
    let disk = FakeDisk::new();
    disk.set_space(DISK, DISK);
    let disk: Arc<dyn Disk> = Arc::new(disk);
    let system = OnSystem {
        service: Some(Service::on(settings.fs.clone(), platform)),
        nfs: None,
    };
    let ended = tokio::spawn(async move {
        let stopped = async move {
            let _ = stopped.await;
        };
        let told = move |at| drop(told.send(at));
        let imaging = Imaging::default();
        serve_cache_on(&settings, (upstream, disk), system, stopped, told, imaging).await
    });
    Started { bound, stop, ended }
}

/// Puts `bytes` at `key` in `upstream` and in the cold store `cold`: the node's read path asks
/// the cold store what an object is before the cache reads it from `upstream`, so an object the
/// cold store lacks is a definitive miss.
async fn put_both(upstream: &MemoryBackend, cold: &FakeS3, key: &str, bytes: Bytes) {
    upstream.put(key, bytes.clone()).await.unwrap();
    let object = ObjectKey::new(key).unwrap();
    let store = cold.store(Capabilities::default());
    store.put_new(&object, bytes, None).await.unwrap();
}

/// Puts `pack`, and the tree of its files as the build service writes it, in `upstream` and in
/// the cold store `cold` ([`put_both`]): with its L2 sidecar beside its list when `sidecar`, and
/// with the list alone otherwise; the list's key.
async fn put_tree(upstream: &MemoryBackend, cold: &FakeS3, pack: &Pack, sidecar: bool) -> String {
    let bytes = Bytes::copy_from_slice(pack.bytes());
    put_both(upstream, cold, &pack.key, bytes).await;
    let [(key, list), (sidecar_key, l2)] = tree_objects(pack);
    put_both(upstream, cold, &key, Bytes::from(list)).await;
    if sidecar {
        put_both(upstream, cold, &sidecar_key, Bytes::from(l2)).await;
    }
    key
}

/// Prepares and mounts the source `run` of the list `key` on the provider's socket at `socket`
/// until a Mount answers it, as a job agent asks again when it finds no socket or the call fails:
/// the directory the Mount names.
async fn mount(socket: &Path, run: &str, key: &str) -> PathBuf {
    loop {
        if let Some(path) = mount_once(socket, run, key).await {
            return PathBuf::from(path);
        }
        tokio::task::yield_now().await;
    }
}

/// One Prepare and Mount of `run` on a connection of its own: the directory, or none when either
/// is not answered or not done.
async fn mount_once(socket: &Path, run: &str, key: &str) -> Option<String> {
    let mut client = Client::try_connect(socket).await?;
    let prepare = PrepareRequest {
        source: source(run, 0),
        r#ref: key.to_owned(),
        mode: READ_ONLY,
        host: String::new(),
    };
    let _: PrepareResponse = client.try_call("Prepare", &prepare).await?.ok()?;
    let mount = MountRequest {
        source: source(run, 0),
    };
    let mounted: MountResponse = client.try_call("Mount", &mount).await?.ok()?;
    Some(mounted.path)
}

/// Prepares the source `run` of the list `key` on the provider's socket at `socket`, which is
/// listening, and asks for its Mount once: the status the provider refuses it with.
async fn refused_mount(socket: &Path, run: &str, key: &str) -> tonic::Status {
    let mut client = Client::try_connect(socket)
        .await
        .expect("the provider listens");
    let prepare = PrepareRequest {
        source: source(run, 0),
        r#ref: key.to_owned(),
        mode: READ_ONLY,
        host: String::new(),
    };
    let _: PrepareResponse = client
        .try_call("Prepare", &prepare)
        .await
        .expect("an answer")
        .expect("prepared");
    let mount = MountRequest {
        source: source(run, 0),
    };
    client
        .try_call::<MountResponse>("Mount", &mount)
        .await
        .expect("an answer")
        .unwrap_err()
}

/// Waits until the provider's socket at `socket` takes a connection. The node binds it once its
/// cache is read-write, which can be after it says where it serves; until then `verify`'s check
/// defers (`NotReady`, the socket not there yet) and hostkeeper asks again.
async fn answering(socket: &Path) {
    while Client::try_connect(socket).await.is_none() {
        tokio::task::yield_now().await;
    }
}

/// Releases the source `run` on the provider's socket at `socket`, which is listening.
async fn release(socket: &Path, run: &str) {
    let mut client = Client::try_connect(socket).await.unwrap();
    let request = ReleaseRequest {
        source: source(run, 0),
    };
    let _: ReleaseResponse = client.try_call("Release", &request).await.unwrap().unwrap();
}

/// What a directory the provider answered holds, read through the mount.
struct Seen {
    /// The names in its root, sorted.
    names: Vec<String>,
    /// The bytes of `bin/tool`.
    tool: Vec<u8>,
    /// The bytes of `lib/deep/data`.
    deep: Vec<u8>,
    /// The target of `link`.
    link: PathBuf,
}

/// Reads the directory `root` of a tree through the mount. The server of the mount is in this
/// process, so this runs on a thread of its own, off the runtime.
fn look(root: &Path) -> Seen {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    Seen {
        names,
        tool: std::fs::read(root.join("bin/tool")).unwrap(),
        deep: std::fs::read(root.join("lib/deep/data")).unwrap(),
        link: std::fs::read_link(root.join("link")).unwrap(),
    }
}

/// Asserts that the node started on the farm's Linux file serves, over a real FUSE mount, the
/// trees its mount provider is asked for as the release serves a tree: one whose upstream holds
/// its list and the manifest beside it is placed, and one whose upstream holds its list alone (the
/// build service writes such trees) is refused. The file's `fs` and `mount-provider` interfaces
/// share the mount, which is made afresh; the first source's Mount answers its directory under the
/// mount, which lists the tree's names, holds the bytes of its files (read through the tree's
/// session on the read path, from the pack in the cold store) and a link to its target; the second
/// source's Mount is `FAILED_PRECONDITION` with `tree list not supported: missing_sidecar` and
/// nothing of it is served; `/readyz` says `ready read-write`; and a Release of each and a stop
/// end the node with no request abandoned and its socket gone. Catches a release that loads the
/// farm's Linux file and serves no tree from it: a mount provider whose mount nothing serves, or a
/// tree with no manifest that is served all the same.
#[test]
fn the_linux_build_nodes_file_serves_its_mount_provider_over_fuse() {
    let (dir, _) = TestDir::for_socket(
        &[&std::env::temp_dir()],
        "tsfs-live-linux",
        "state/handoff.sock",
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let cold = runtime.block_on(FakeS3::start());
    let settings = settings_on(dir.path(), cold.endpoint());
    let socket = dir.path().join("state/provider.sock");
    let mountpoint = settings.fs.as_ref().unwrap().mountpoint.clone();
    assert_eq!(mountpoint, dir.path().join("mnt"));
    with_fuse(|| {
        runtime.block_on(async {
            let upstream = MemoryBackend::new();
            let one = Pack::new("cas/pack/one", &[1000, 2000, 3000]);
            let two = Pack::new("cas/pack/two", &[1500, 2500, 3500]);
            let with = put_tree(&upstream, &cold, &one, true).await;
            let without = put_tree(&upstream, &cold, &two, false).await;
            let manager = FakeManager::start(&dir.path().join("manager.sock"));
            let on = platform(&manager, None, kernel_showing_nothing(dir.path()));
            let _detached = Detached(mountpoint.clone());
            let mut node = start_node(settings, Arc::new(upstream), on);
            let bound = within("the node serves", &mut node.bound).await.unwrap();
            let (status, text) = probe(bound.s3, "/readyz").await;
            assert_eq!((status, text.as_str()), (200, "ready read-write"));

            let answered = within(
                "the provider mounts the source",
                mount(&socket, "js.1", &with),
            )
            .await;
            assert_eq!(answered, mountpoint.join(Rig::place_of("js.1", 0)));
            let root = answered.clone();
            let seen = tokio::task::spawn_blocking(move || look(&root))
                .await
                .unwrap();
            let names = ["bin", "empty", "lib", "link", "zero"];
            assert_eq!(seen.names, names);
            assert_eq!(seen.tool, one.content(0));
            assert_eq!(seen.deep, one.content(2));
            assert_eq!(seen.link, Path::new("bin/tool"));

            // The tree whose list is alone has no manifest: it is refused, not served.
            let refused = within(
                "the provider refuses the source",
                refused_mount(&socket, "js.2", &without),
            )
            .await;
            assert_eq!(
                (refused.code(), refused.message()),
                (
                    tonic::Code::FailedPrecondition,
                    "tree list not supported: missing_sidecar"
                )
            );

            release(&socket, "js.1").await;
            release(&socket, "js.2").await;
            assert_eq!(stop(node).await.unwrap(), Drained { abandoned: 0 });
            assert!(!socket.exists());
            drop(manager);
        });
    });
}

/// Asserts that the update check of `verify` passes against the node started on the farm's Linux
/// file, over a real FUSE mount, with nothing of the check in its upstream or its cold store: the
/// tree of the check is prepared, mounted, read back through the mount byte for byte and released,
/// placed from its manifest and served from the read path of the node (the file has no `[cache]`:
/// the local cache's), and no request for the check's objects reaches the cold store. The check
/// runs once the provider's socket answers, which can be after the node says where it serves:
/// before it, the check defers (`NotReady`) and hostkeeper asks again. Catches a read path that
/// asks the cold store for the check's pack, which no store holds: the file `variant` of the tree
/// is then an I/O error through the mount, and `verify` fails every release on every Linux build
/// node with `mounted_tree_wrong`.
#[test]
fn the_update_check_passes_on_the_linux_build_nodes_file_over_fuse() {
    use crate::server::provider::check::{TREES, pack_key};
    use crate::server::update_hook::machine::{ProviderSocket, ProviderTimes};
    use crate::server::update_hook::{ProviderShape, check_provider};

    let (dir, _) = TestDir::for_socket(
        &[&std::env::temp_dir()],
        "tsfs-live-check",
        "state/handoff.sock",
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let cold = runtime.block_on(FakeS3::start());
    let settings = settings_on(dir.path(), cold.endpoint());
    assert!(settings.read_path.is_some(), "a read path");
    let socket = dir.path().join("state/provider.sock");
    let mountpoint = settings.fs.as_ref().unwrap().mountpoint.clone();
    with_fuse(|| {
        runtime.block_on(async {
            let upstream = Arc::new(MemoryBackend::new());
            let manager = FakeManager::start(&dir.path().join("manager.sock"));
            let on = platform(&manager, None, kernel_showing_nothing(dir.path()));
            let _detached = Detached(mountpoint.clone());
            let as_backend: Arc<dyn Backend> = upstream.clone();
            let mut node = start_node(settings, as_backend, on);
            within("the node serves", &mut node.bound).await.unwrap();
            // The check is run as hostkeeper's retry runs it: once the provider answers.
            within("the provider answers", answering(&socket)).await;

            let shape = ProviderShape {
                socket: socket.clone(),
                mountpoint,
                nfs: None,
            };
            let checked = tokio::task::spawn_blocking(move || {
                let provider = ProviderSocket::new("/".into(), ProviderTimes::default());
                check_provider(&provider, &shape, 5)
            });
            let said = checked.await.unwrap().unwrap();
            let expected = format!(
                "the mount provider at {} placed, served and released a tree with its L2 sidecar",
                socket.display()
            );
            assert_eq!(said, expected);
            let mut keys = vec![pack_key()];
            for tree in TREES {
                keys.extend([tree.key(), tree.sidecar_key()]);
            }
            let asked: Vec<String> = cold
                .requests()
                .into_iter()
                .filter(|line| keys.iter().any(|key| line.contains(key.as_str())))
                .collect();
            assert!(asked.is_empty(), "{asked:?}");
            assert!(cold.keys().is_empty(), "{:?}", cold.keys());
            assert!(upstream.list("").await.unwrap().is_empty());

            assert_eq!(stop(node).await.unwrap(), Drained { abandoned: 0 });
            drop(manager);
        });
    });
}
