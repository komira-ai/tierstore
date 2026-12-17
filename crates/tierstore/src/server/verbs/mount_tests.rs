//! The verbs `tierstore mount` and `tierstore unmount` against the node's real mount provider,
//! served on a socket in the test, with a fake mounter that keeps its binds in a table and a
//! sleeper that returns at once and runs what a test asks at its n-th look at the path: the
//! source of a path, each refusal by its exact words, the renewal and what follows one not
//! answered with the directory, a bind refused, a stop, an unmount from another shell, and the
//! node files and command lines the verbs read.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest as _, Sha256};
use tierstore_testkit::dir::{SHORT_ROOT, TestDir};
use tierstore_trees_api::provider::v1::Source;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tonic::Code;

use super::super::mount_service::{Fault, Service};
use super::super::mount_system::{Mounter, Way};
use super::{
    AGAIN, AGENT, Knobs, MOUNT, Node, Rig as Verb, UNMOUNT, WATCH, absolute, mount, refusal,
    run_mount, run_mount_with, run_unmount, run_unmount_with, source_of, unmount,
};
use crate::server::config::settings_from_text;
use crate::server::config_testing::DEFAULTS;
use crate::server::provider::testing::Rig;
use crate::server::provider::{NOT_PREPARED_HERE, serve};
use crate::{ContentAddressed, ContentHash, Sleeper, TreeDigest};

#[path = "mount_link_tests.rs"]
mod link;
#[path = "mount_node_tests.rs"]
mod node;
#[path = "mount_scripted_tests.rs"]
mod scripted;
#[path = "mount_steps_tests.rs"]
mod steps;

/// A call of the fake mounter.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    Bind(PathBuf, PathBuf),
    Unmount(PathBuf),
}

/// What the fake mounter holds: the binds by their path, every call that changed them, the error
/// number every bind or every unmount is refused with, if one is, the look at the mount table
/// (counted from 1) at which every bind is gone, as an unmount from another shell leaves it, and
/// the look at which the table cannot be read.
#[derive(Default)]
struct Mounts {
    at: BTreeMap<PathBuf, PathBuf>,
    calls: Vec<Call>,
    refuse_bind: Option<i32>,
    refuse_unmount: Option<i32>,
    looks: usize,
    gone_at: Option<usize>,
    unreadable_at: Option<usize>,
}

/// A mounter that keeps its binds in a table.
#[derive(Default)]
struct Fake(Mutex<Mounts>);

impl Fake {
    /// A mounter that refuses every bind with the error number `errno`.
    fn refusing(errno: i32) -> Self {
        let fake = Self::default();
        fake.0.lock().unwrap().refuse_bind = Some(errno);
        fake
    }

    /// A mounter that refuses every unmount with the error number `errno`.
    fn refusing_unmount(errno: i32) -> Self {
        let fake = Self::default();
        fake.0.lock().unwrap().refuse_unmount = Some(errno);
        fake
    }

    /// A mounter whose binds are all gone at its `look`-th look at the mount table.
    fn gone_at(look: usize) -> Self {
        let fake = Self::default();
        fake.0.lock().unwrap().gone_at = Some(look);
        fake
    }

    /// A mounter whose mount table cannot be read at its `look`-th look (`EIO`).
    fn unreadable_at(look: usize) -> Self {
        let fake = Self::default();
        fake.0.lock().unwrap().unreadable_at = Some(look);
        fake
    }

    fn calls(&self) -> Vec<Call> {
        self.0.lock().unwrap().calls.clone()
    }

    /// Mounts `from` at `at`, as a mount made before the test's.
    fn mounted_before(&self, from: &Path, at: &Path) {
        let mut mounts = self.0.lock().unwrap();
        mounts.at.insert(at.to_owned(), from.to_owned());
    }
}

impl Mounter for Fake {
    fn way(&self) -> Way {
        Way::Bind
    }

    fn bind(&self, from: &Path, at: &Path) -> io::Result<()> {
        let mut mounts = self.0.lock().unwrap();
        if let Some(errno) = mounts.refuse_bind {
            return Err(io::Error::from_raw_os_error(errno));
        }
        mounts.at.insert(at.to_owned(), from.to_owned());
        mounts
            .calls
            .push(Call::Bind(from.to_owned(), at.to_owned()));
        Ok(())
    }

    fn unmount(&self, at: &Path) -> io::Result<()> {
        let mut mounts = self.0.lock().unwrap();
        if let Some(errno) = mounts.refuse_unmount {
            return Err(io::Error::from_raw_os_error(errno));
        }
        if mounts.at.remove(at).is_none() {
            // EINVAL, as umount(2) answers a path that is not a mount point.
            return Err(io::Error::from_raw_os_error(22));
        }
        mounts.calls.push(Call::Unmount(at.to_owned()));
        Ok(())
    }

    fn mounted(&self, at: &Path) -> io::Result<bool> {
        let mut mounts = self.0.lock().unwrap();
        mounts.looks += 1;
        if mounts.gone_at == Some(mounts.looks) {
            mounts.at.clear();
        }
        if mounts.unreadable_at == Some(mounts.looks) {
            return Err(io::Error::from_raw_os_error(5));
        }
        Ok(mounts.at.contains_key(at))
    }
}

/// What a test runs at a look at the path.
type Step = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>;

/// The most waits of each kind a [`Steps`] takes: no test of the verbs looks at the path, or asks
/// the service again, nearly as often, so a mount that waits more was never ended by its test.
const WAITS_MOST: usize = 10_000;

/// A sleeper that returns at once: at its n-th wait of [`WATCH`] (the n-th look at the path), it
/// first runs the step given for n, and at its n-th wait of [`AGAIN`] the step given for that.
/// Its wait past [`WAITS_MOST`] of either kind panics, failing the test: a mount its test does not
/// end (a stop never told, a refusal that did not come) would otherwise wait at once, forever.
#[derive(Default)]
struct Steps {
    looks: Mutex<usize>,
    agains: Mutex<usize>,
    at: Mutex<BTreeMap<usize, Step>>,
    again_at: Mutex<BTreeMap<usize, Step>>,
}

impl Steps {
    /// Runs `step` at the `look`-th look.
    fn at(&self, look: usize, step: impl FnOnce() + Send + 'static) {
        self.at_async(look, async move { step() });
    }

    /// Runs `step` to its end at the `look`-th look.
    fn at_async(&self, look: usize, step: impl Future<Output = ()> + Send + 'static) {
        let step: Step = Box::new(move || Box::pin(step));
        self.at.lock().unwrap().insert(look, step);
    }

    /// Runs `step` at the `again`-th wait of [`AGAIN`].
    fn at_again(&self, again: usize, step: impl FnOnce() + Send + 'static) {
        let step: Step = Box::new(move || Box::pin(async move { step() }));
        self.again_at.lock().unwrap().insert(again, step);
    }

    fn looks(&self) -> usize {
        *self.looks.lock().unwrap()
    }

    fn agains(&self) -> usize {
        *self.agains.lock().unwrap()
    }
}

#[async_trait]
impl Sleeper for Steps {
    async fn sleep(&self, duration: Duration) {
        if duration == AGAIN {
            let again = {
                let mut agains = self.agains.lock().unwrap();
                *agains += 1;
                *agains
            };
            assert!(
                again <= WAITS_MOST,
                "the service was asked again more than {WAITS_MOST} times: the mount was not ended"
            );
            let step = self.again_at.lock().unwrap().remove(&again);
            if let Some(step) = step {
                step().await;
            }
        } else {
            assert_eq!(duration, WATCH);
            let look = {
                let mut looks = self.looks.lock().unwrap();
                *looks += 1;
                *looks
            };
            assert!(
                look <= WAITS_MOST,
                "the path was looked at more than {WAITS_MOST} times: the mount was not ended"
            );
            let step = self.at.lock().unwrap().remove(&look);
            if let Some(step) = step {
                step().await;
            }
        }
        tokio::task::yield_now().await;
    }
}

/// The private folder of the provider's store in these tests.
fn cas() -> ContentAddressed {
    ContentAddressed::new("cas/", ContentHash::Sha256).unwrap()
}

/// A scratch directory named `name` and the path of the socket `provider.sock` in it, under the
/// temporary directory with its links resolved, as the verb resolves the parent of a path
/// ([`absolute`]): on macOS that directory is under `/var`, a link to `/private/var`, and a path
/// under the link is another path, and another source, than the one the verb mounts at. Under the
/// short root (`/tmp`, resolved too) when the socket's path is too long to bind there.
fn scratch(name: &str) -> (TestDir, PathBuf) {
    let roots = [std::env::temp_dir(), PathBuf::from(SHORT_ROOT)]
        .map(|root| std::fs::canonicalize(root).unwrap());
    let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
    TestDir::for_socket(&roots, name, "provider.sock")
}

/// The provider over a store with one tree, served on a socket in a scratch directory, and an
/// empty directory to mount at.
struct Served {
    rig: Rig,
    dir: TestDir,
    socket: PathBuf,
    halt: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Served {
    async fn start(name: &str) -> Self {
        let rig = Rig::new(name).await;
        let (dir, socket) = scratch(name);
        std::fs::create_dir(dir.path().join("mnt")).unwrap();
        let halt = Arc::new(Notify::new());
        let (provider, cache) = (rig.provider.clone(), rig.bench.rig.cache.clone());
        let (path, notify) = (socket.clone(), Arc::clone(&halt));
        let task = tokio::spawn(async move { serve(provider, &cache, &path, None, notify).await });
        crate::server::provider::testing::listening(&socket).await;
        Self {
            rig,
            dir,
            socket,
            halt,
            task,
        }
    }

    async fn stop(self) {
        self.halt.notify_one();
        self.task.await.unwrap();
    }

    /// The directory to mount at.
    fn at(&self) -> PathBuf {
        self.dir.path().join("mnt")
    }

    /// The id of the store's tree.
    fn id(&self) -> TreeDigest {
        cas().digest_of(&self.rig.key).unwrap()
    }

    /// The node, whose placements last `ttl_max`.
    fn node(&self, ttl_max: Duration) -> Node {
        Node {
            socket: self.socket.clone(),
            ttl_max,
            folder: cas(),
        }
    }

    fn service(&self) -> Service {
        Service {
            socket: self.socket.clone(),
        }
    }

    /// The source of the path `at` prepared with the store's tree and mounted: the directory the
    /// provider answers.
    async fn placed(&self, at: &Path) -> PathBuf {
        let source = source_of(at);
        let service = self.service();
        service.prepare(&source, &self.rig.key).await.unwrap();
        service.mount(&source).await.unwrap()
    }

    /// Asserts that the source of the path `at` is released: its `Mount` is answered
    /// `UNAVAILABLE`, not prepared here.
    async fn assert_released(&self, at: &Path) {
        match self.service().mount(&source_of(at)).await {
            Err(Fault::Answered(Code::Unavailable, why)) => assert_eq!(why, NOT_PREPARED_HERE),
            other => panic!("the source is held: {other:?}"),
        }
    }
}

/// What a mount gave: its result and what it said.
struct Said {
    done: Result<(), String>,
    err: String,
}

/// Runs a mount of `id` at `path` on `node` with `mounter` and `steps`, until `stop`.
async fn mounting(
    node: &Node,
    id: TreeDigest,
    path: &Path,
    mounter: &dyn Mounter,
    steps: &Steps,
    stop: Arc<Notify>,
) -> Said {
    let service = Service {
        socket: node.socket.clone(),
    };
    let rig = Verb {
        service: &service,
        mounter,
        sleeper: steps,
    };
    let mut err = Vec::new();
    let done = mount(
        node,
        id,
        path,
        &rig,
        async move { stop.notified().await },
        &mut err,
    )
    .await;
    Said {
        done,
        err: String::from_utf8(err).unwrap(),
    }
}

/// The directory the provider answers for the source of the path `at`, as the configuration docs
/// give its shape: `<mountpoint>/mount-provider/<agent hex>/<run hex>/<index>`.
fn dir_of(at: &Path) -> PathBuf {
    let source = source_of(at);
    PathBuf::from(format!(
        "/run/tierstore/fs/mount-provider/{}/{}/0",
        hex::encode(&source.agent),
        hex::encode(&source.run)
    ))
}

/// The line a mount says once its bind is made.
fn mounted_line(id: &TreeDigest, at: &Path) -> String {
    let at = at.display();
    format!(
        "tierstore mount: mounted {id} at {at} (read-only); stop with Ctrl-C or `tierstore unmount {at}`\n"
    )
}

/// The id of a tree no store has.
fn unknown() -> TreeDigest {
    TreeDigest::from_hex(&"0".repeat(64)).unwrap()
}

/// Asserts that the source of a path is the agent `tierstore-mount`, the run `path.` and the first
/// 32 hex digits of the SHA-256 of the absolute path, index 0 and attempt 0; that the same path
/// gives the same source however it is written (relative, with `.`, with a slash at its end, or
/// through a link in its parent), and that another path gives another.
#[test]
fn the_source_of_a_path_is_tierstore_mount_and_the_hash_of_the_absolute_path() {
    let dir = TestDir::under(std::env::temp_dir(), "mount-source");
    let real = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(real.join("mnt")).unwrap();
    std::os::unix::fs::symlink(&real, real.join("link")).unwrap();
    let path = real.join("mnt");
    let hex = hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()));
    let wanted = Source {
        agent: AGENT.to_owned(),
        run: format!("path.{}", &hex[..32]),
        index: 0,
        attempt: 0,
    };
    assert_eq!(AGENT, "tierstore-mount");
    assert_eq!(source_of(&path), wanted);
    for written in [
        real.join("mnt/"),
        real.join("./mnt"),
        real.join("mnt/."),
        real.join("link/mnt"),
    ] {
        assert_eq!(absolute(&written).unwrap(), path, "{}", written.display());
        assert_eq!(source_of(&absolute(&written).unwrap()), wanted);
    }
    assert_ne!(source_of(&real.join("other")), wanted);
    assert_eq!(
        absolute(Path::new("/")).unwrap_err(),
        "/ names no directory"
    );
    let missing = real.join("no/such/mnt");
    assert_eq!(
        absolute(&missing).unwrap_err(),
        format!(
            "{}: No such file or directory (os error 2)",
            missing.display()
        )
    );
}

/// Asserts that a relative path is made absolute against the working directory.
#[test]
fn a_relative_path_is_taken_from_the_working_directory() {
    let here = std::env::current_dir().unwrap();
    let name = "a-name-the-directory-does-not-hold";
    assert_eq!(
        absolute(Path::new(name)).unwrap(),
        std::fs::canonicalize(&here).unwrap().join(name)
    );
}

/// Asserts how a refusal of `Mount` is told: a tree the store has no list of is `no tree <id> in
/// this store`, an expired tree is said as the provider says it, and any other is `tree <id> is
/// refused: <reason>`.
#[test]
fn a_refusal_is_told_as_no_tree_expired_or_refused_with_the_reason() {
    let id = unknown();
    assert_eq!(
        refusal(&id, &format!("no tree list at cas/l/{id}")),
        format!("no tree {id} in this store")
    );
    assert_eq!(
        refusal(&id, &format!("tree {id} has expired")),
        format!("tree {id} has expired")
    );
    assert_eq!(
        refusal(&id, "the tree is refused: too deep"),
        format!("tree {id} is refused: the tree is refused: too deep")
    );
}

/// Asserts that a mount places the tree, binds the directory the provider answers at the path,
/// says so, and at a stop removes the bind, releases the source and says that too.
#[tokio::test]
async fn a_mount_binds_the_tree_and_a_stop_unmounts_and_releases() {
    let served = Served::start("mount-stop").await;
    let (at, id) = (served.at(), served.id());
    let (fake, steps, stop) = (Fake::default(), Steps::default(), Arc::new(Notify::new()));
    let told = Arc::clone(&stop);
    steps.at(2, move || told.notify_one());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    let dir = dir_of(&at);
    assert_eq!(
        fake.calls(),
        [Call::Bind(dir, at.clone()), Call::Unmount(at.clone())]
    );
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: unmounted {}\n",
            mounted_line(&id, &at),
            at.display()
        )
    );
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that renewals answered with the directory the bind shows leave the bind as it is, to
/// the stop (when the renewals are asked is held by the next test).
#[tokio::test]
async fn a_renewal_answered_with_the_directory_keeps_the_bind() {
    let served = Served::start("mount-renew").await;
    let (at, id) = (served.at(), served.id());
    let (fake, steps, stop) = (Fake::default(), Steps::default(), Arc::new(Notify::new()));
    let told = Arc::clone(&stop);
    // A third of 30 s is two looks: renewals after the second and the fourth.
    steps.at(5, move || told.notify_one());
    let node = served.node(3 * 2 * WATCH);
    let said = mounting(&node, id, &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(fake.calls().len(), 2, "{:?}", fake.calls());
    assert_eq!(steps.looks(), 5);
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that the renewal is asked after every third of `trees.ttl_max` (not before), and that
/// one not answered with the directory (the source was released behind the mount's back, as a
/// lease that ended would leave it) removes the bind, says so, places the tree again and binds it
/// again, and that the mount goes on until its stop.
#[tokio::test]
async fn a_renewal_not_answered_with_the_directory_unmounts_places_again_and_binds_again() {
    let served = Served::start("mount-again").await;
    let (at, id) = (served.at(), served.id());
    let (fake, steps, stop) = (Fake::default(), Steps::default(), Arc::new(Notify::new()));
    let (service, source) = (served.service(), source_of(&at));
    steps.at_async(1, async move { service.release(&source).await.unwrap() });
    // A third of `trees.ttl_max` is two looks: at the second look no renewal has placed it again.
    let (service, source) = (served.service(), source_of(&at));
    steps.at_async(2, async move {
        let fault = service.mount(&source).await.unwrap_err();
        assert!(
            matches!(&fault, Fault::Answered(Code::Unavailable, why) if why == NOT_PREPARED_HERE),
            "{fault:?}"
        );
    });
    let told = Arc::clone(&stop);
    steps.at(3, move || told.notify_one());
    let node = served.node(3 * 2 * WATCH);
    let said = mounting(&node, id, &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    let dir = dir_of(&at);
    assert_eq!(
        fake.calls(),
        [
            Call::Bind(dir.clone(), at.clone()),
            Call::Unmount(at.clone()),
            Call::Bind(dir, at.clone()),
            Call::Unmount(at.clone()),
        ]
    );
    let shown = at.display();
    let socket = served.socket.display();
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: the renewal of {shown} was answered the mount service at {socket} answered Unavailable: {NOT_PREPARED_HERE}; mounting it again\ntierstore mount: unmounted {shown}\n",
            mounted_line(&id, &at)
        )
    );
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that an unknown id fails with `no tree <id> in this store`, releases the source and
/// leaves the path as it was: no bind, nothing in it.
#[tokio::test]
async fn an_unknown_id_is_no_tree_in_this_store_and_leaves_nothing() {
    let served = Served::start("mount-unknown").await;
    let at = served.at();
    let (fake, steps) = (Fake::default(), Steps::default());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, unknown(), &at, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!("no tree {} in this store", unknown()))
    );
    assert_eq!(said.err, "");
    assert_eq!(fake.calls(), []);
    assert_eq!(std::fs::read_dir(&at).unwrap().count(), 0);
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a refusal of the tree other than a missing one is `tree <id> is refused:` and the
/// provider's reason, and releases the source: a manifest that is not a manifest.
#[tokio::test]
async fn another_refusal_is_tree_refused_with_the_reason() {
    let served = Served::start("mount-refused").await;
    let at = served.at();
    let id = TreeDigest::from_hex(&"1".repeat(64)).unwrap();
    served
        .rig
        .bench
        .rig
        .put(&format!("cas/l2/{id}"), b"not a manifest")
        .await;
    let (fake, steps) = (Fake::default(), Steps::default());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
    let why = said.done.unwrap_err();
    let wanted = format!("tree {id} is refused: the L2 sidecar cas/l2/{id} is refused: ");
    assert!(why.starts_with(&wanted), "{why}");
    assert_eq!(fake.calls(), []);
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a mount at a path whose source holds another tree is refused, naming that tree,
/// and releases nothing; and that a mount at a path that is a mount already is refused the same
/// way, naming the tree asked for, and releases nothing either.
#[tokio::test]
async fn a_mount_at_a_path_holding_a_tree_is_refused_naming_it() {
    let served = Served::start("mount-occupied").await;
    let (at, id) = (served.at(), served.id());
    let other = TreeDigest::from_hex(&"2".repeat(64)).unwrap();
    let source = source_of(&at);
    let other_key = format!("cas/l/{other}");
    served.service().prepare(&source, &other_key).await.unwrap();
    let (fake, steps) = (Fake::default(), Steps::default());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
    let shown = at.display();
    assert_eq!(
        said.done,
        Err(format!(
            "{shown} has tree {other} mounted; unmount it first"
        ))
    );
    // Still the other tree's: a `Prepare` of its ref is taken.
    served.service().prepare(&source, &other_key).await.unwrap();
    served.service().release(&source).await.unwrap();

    let first = served.placed(&at).await;
    fake.mounted_before(&first, &at);
    let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!("{shown} has tree {id} mounted; unmount it first"))
    );
    assert_eq!(served.service().mount(&source).await.unwrap(), first);
    assert_eq!(fake.calls(), []);
    served.stop().await;
}

/// Asserts that a path that does not exist, a file, a link to a directory, a path below a file,
/// and a directory that is not empty are each refused naming the path; that the first four ask the
/// service nothing (the socket here is nobody's); and that the last releases the source. (The
/// tree is placed before the verb runs: a release while the provider is still placing it is
/// finished by that preparation afterwards, so the source would not yet be released when the
/// verb ends.)
#[tokio::test]
async fn a_path_that_is_not_an_empty_directory_is_refused() {
    let served = Served::start("mount-path").await;
    let id = served.id();
    let (fake, steps) = (Fake::default(), Steps::default());
    let mut nobody = served.node(Duration::from_secs(3600));
    nobody.socket = served.dir.path().join("nobody.sock");
    let missing = served.dir.path().join("missing");
    let said = mounting(&nobody, id, &missing, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!("{} does not exist", missing.display()))
    );
    let file = served.dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let said = mounting(&nobody, id, &file, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!("{} is not a directory", file.display()))
    );
    let link = served.dir.path().join("link");
    std::os::unix::fs::symlink(served.at(), &link).unwrap();
    let said = mounting(&nobody, id, &link, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!(
            "{} is a link; name the directory it links to",
            link.display()
        ))
    );
    let below = file.join("inner");
    let said = mounting(&nobody, id, &below, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!(
            "{}: Not a directory (os error 20)",
            below.display()
        ))
    );

    let at = served.at();
    std::fs::write(at.join("held"), b"x").unwrap();
    served.placed(&at).await;
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!("{} is not an empty directory", at.display()))
    );
    assert_eq!(fake.calls(), []);
    served.assert_released(&at).await;
    served.stop().await;
}

/// A stop at the `look`-th look at the path.
fn stop_at(steps: &Steps, look: usize) -> Arc<Notify> {
    let stop = Arc::new(Notify::new());
    let told = Arc::clone(&stop);
    steps.at(look, move || told.notify_one());
    stop
}

/// Asserts that a directory whose entries cannot be read is refused with the system's error and
/// the source released. A user who reads a directory of mode 000 anyway (root, or one with
/// `CAP_DAC_OVERRIDE`) cannot see this refusal, so there the test says so and skips; CI runs the
/// tests as a user without it. (The tree is placed before the verb runs, as in
/// `a_path_that_is_not_an_empty_directory_is_refused`.)
#[tokio::test]
#[expect(
    clippy::disallowed_macros,
    reason = "a skipped test says why on standard error (AGENTS.md T12)"
)]
async fn a_directory_that_cannot_be_read_is_refused_and_the_source_released() {
    use std::os::unix::fs::PermissionsExt as _;
    let served = Served::start("mount-unreadable").await;
    let (at, id) = (served.at(), served.id());
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&at).is_ok() {
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: this user reads a directory of mode 000, so it is never refused");
        served.stop().await;
        return;
    }
    served.placed(&at).await;
    let (fake, steps) = (Fake::default(), Steps::default());
    let stop = stop_at(&steps, 1);
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, stop).await;
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        said.done,
        Err(format!("{}: Permission denied (os error 13)", at.display()))
    );
    assert_eq!(fake.calls(), []);
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a mount table that cannot be read ends the mount with the system's error: before
/// anything is prepared, nothing is taken; at a look at the path, and after a renewal that failed,
/// the bind is removed and the source released.
#[tokio::test]
async fn a_mount_table_that_cannot_be_read_ends_the_mount() {
    let served = Served::start("mount-table").await;
    let (at, id) = (served.at(), served.id());
    let node = served.node(3 * WATCH);
    let unreadable = "cannot read the mount table: Input/output error (os error 5)".to_owned();
    let mounted = [
        Call::Bind(dir_of(&at), at.clone()),
        Call::Unmount(at.clone()),
    ];
    // Looks at the table: before the mount, at the first look at the path, after the renewal.
    for (look, calls) in [(1, &[][..]), (2, &mounted[..]), (3, &mounted[..])] {
        let (fake, steps) = (Fake::unreadable_at(look), Steps::default());
        let (service, source) = (served.service(), source_of(&at));
        steps.at_async(1, async move { service.release(&source).await.unwrap() });
        let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
        assert_eq!(said.done, Err(unreadable.clone()), "look {look}");
        assert_eq!(fake.calls(), calls, "look {look}");
        served.assert_released(&at).await;
    }
    served.stop().await;
}

/// Asserts that a bind the system refuses releases the source and says `cannot mount at <path>`
/// with the system's error.
#[tokio::test]
async fn a_bind_that_fails_releases_the_source() {
    let served = Served::start("mount-bind").await;
    let (at, id) = (served.at(), served.id());
    // EPERM, as mount(2) answers a process without CAP_SYS_ADMIN.
    let (fake, steps) = (Fake::refusing(1), Steps::default());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!(
            "cannot mount at {}: Operation not permitted (os error 1)",
            at.display()
        ))
    );
    assert_eq!(said.err, "");
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that `tierstore unmount` from another shell ends a mount: at its next look the path is
/// no longer mounted, and the mount releases the source, says so and ends without binding again.
#[tokio::test]
async fn an_unmount_from_another_shell_ends_the_mount() {
    let served = Served::start("mount-elsewhere").await;
    let (at, id) = (served.at(), served.id());
    let (fake, steps) = (Arc::new(Fake::default()), Steps::default());
    let (elsewhere, path) = (Arc::clone(&fake), at.clone());
    steps.at(1, move || elsewhere.unmount(&path).unwrap());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, fake.as_ref(), &steps, Arc::default()).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(fake.calls().len(), 2);
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: {} was unmounted; the tree is released\n",
            mounted_line(&id, &at),
            at.display()
        )
    );
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a bind that cannot be removed, at the stop or after a failure, keeps the source
/// (the path never shows a placement that is gone), exits 1 and says how to finish it, after the
/// failure when there is one.
#[tokio::test]
async fn a_bind_that_cannot_be_removed_keeps_the_source() {
    let served = Served::start("mount-stuck").await;
    let (at, id) = (served.at(), served.id());
    let (fake, steps, stop) = (
        Fake::refusing_unmount(16),
        Steps::default(),
        Arc::new(Notify::new()),
    );
    let told = Arc::clone(&stop);
    steps.at(1, move || told.notify_one());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, stop).await;
    let shown = at.display();
    // EBUSY, in the system's words: "Device or resource busy" on Linux, "Resource busy" on macOS.
    let busy = io::Error::from_raw_os_error(16);
    assert_eq!(
        said.done,
        Err(format!(
            "cannot unmount {shown}: {busy}; the tree is kept until `tierstore unmount {shown}` releases it"
        ))
    );
    assert_eq!(
        served.service().mount(&source_of(&at)).await.unwrap(),
        dir_of(&at)
    );
    served.service().release(&source_of(&at)).await.unwrap();

    // A mount ended by a failure (here the mount table, unreadable at the first look at the path)
    // whose bind cannot be removed either says both, the failure first, and keeps the source.
    let fake = Fake::refusing_unmount(16);
    fake.0.lock().unwrap().unreadable_at = Some(2);
    let said = mounting(&node, id, &at, &fake, &Steps::default(), Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!(
            "cannot read the mount table: Input/output error (os error 5); cannot unmount {shown}: {busy}; the tree is kept until `tierstore unmount {shown}` releases it"
        ))
    );
    assert_eq!(
        served.service().mount(&source_of(&at)).await.unwrap(),
        dir_of(&at)
    );
    served.service().release(&source_of(&at)).await.unwrap();
    served.stop().await;
}

/// Asserts that a renewal that failed because another shell unmounted the path and released the
/// source while it was asked ends the mount as that unmount, exit 0, and neither unmounts nor binds
/// again.
#[tokio::test]
async fn a_renewal_failed_by_an_unmount_from_another_shell_ends_the_mount() {
    let served = Served::start("mount-raced").await;
    let (at, id) = (served.at(), served.id());
    // Looks at the table: before the mount, at the first look, after the renewal.
    let (fake, steps) = (Fake::gone_at(3), Steps::default());
    let (service, source) = (served.service(), source_of(&at));
    steps.at_async(1, async move { service.release(&source).await.unwrap() });
    let node = served.node(3 * WATCH);
    let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(fake.calls(), [Call::Bind(dir_of(&at), at.clone())]);
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: {} was unmounted; the tree is released\n",
            mounted_line(&id, &at),
            at.display()
        )
    );
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a stop before the tree is placed (here, one given before the mount starts)
/// releases the source and says so, with no bind.
#[tokio::test]
async fn a_stop_before_the_mount_releases_the_source() {
    let served = Served::start("mount-early-stop").await;
    let (at, id) = (served.at(), served.id());
    let (fake, steps, stop) = (Fake::default(), Steps::default(), Arc::new(Notify::new()));
    stop.notify_one();
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(
        said.err,
        format!(
            "tierstore mount: stopped before {} was mounted; the tree is released\n",
            at.display()
        )
    );
    assert_eq!(fake.calls(), []);
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that `tierstore unmount` removes the mount at the path and releases its source, and
/// that it succeeds on a path whose source is released already and that is not mounted.
#[tokio::test]
async fn unmount_removes_the_mount_and_succeeds_when_the_source_is_released() {
    let served = Served::start("unmount").await;
    let at = served.at();
    let fake = Fake::default();
    let dir = served.placed(&at).await;
    fake.mounted_before(&dir, &at);
    let mut err = Vec::new();
    unmount(&served.service(), &fake, &at, &mut err)
        .await
        .unwrap();
    assert_eq!(fake.calls(), [Call::Unmount(at.clone())]);
    served.assert_released(&at).await;
    unmount(&served.service(), &fake, &at, &mut err)
        .await
        .unwrap();
    let line = format!("tierstore unmount: unmounted {}\n", at.display());
    assert_eq!(String::from_utf8(err).unwrap(), line.repeat(2));
    served.stop().await;
}

/// Asserts how a failed call of the service is told: a socket nobody serves is `no mount service
/// at <socket>`, one the user may not open is `cannot open <socket>: permission denied` with what
/// to ask for, a call with no answer and a status each name the socket.
#[tokio::test]
async fn a_failed_call_names_the_socket() {
    let dir = TestDir::under(std::env::temp_dir(), "mount-faults");
    let service = Service {
        socket: dir.path().join("nobody.sock"),
    };
    let socket = service.socket.display().to_string();
    let source = source_of(dir.path());
    let fault = service.release(&source).await.unwrap_err();
    assert_eq!(
        service.said(&fault),
        format!("no mount service at {socket}: No such file or directory (os error 2)")
    );
    let denied = Fault::Closed(io::Error::from_raw_os_error(13));
    assert_eq!(
        service.said(&denied),
        format!(
            "cannot open {socket}: permission denied; ask to be added to the mount service's group"
        )
    );
    let silent = Fault::Silent("Mount: no answer within 30000 ms".to_owned());
    assert_eq!(
        service.said(&silent),
        format!("the mount service at {socket}: Mount: no answer within 30000 ms")
    );
    let answered = Fault::Answered(Code::Internal, "a bug".to_owned());
    assert_eq!(
        service.said(&answered),
        format!("the mount service at {socket} answered Internal: a bug")
    );
}
