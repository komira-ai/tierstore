//! The verb `tierstore mount` against a mount service whose answers a test scripts, served on a
//! socket in the test: the answers the node's provider gives only under load, at a fault or never
//! (`UNAVAILABLE` and its waits, a status that is not one of the protocol's refusals, another
//! directory at a renewal, a failed `Release`, no answer at all), each with its exact words, and
//! for a link in place of a bind, the link that cannot be made and the link made again.

use std::collections::VecDeque;

use hyper::body::Incoming;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tierstore_trees_api::provider::v1::mount_provider_server::{
    MountProvider, MountProviderServer,
};
use tierstore_trees_api::provider::v1::{
    MountRequest, MountResponse, PrepareRequest, PrepareResponse, ReleaseRequest, ReleaseResponse,
    SweepRequest, SweepResponse,
};
use tokio::net::UnixListener;
use tonic::codegen::Service as _;
use tonic::{Request, Response, Status};

use super::*;
use crate::server::provider::ANOTHER_REF;

/// The file system mount of the scripted service's node, under which it answers.
const MOUNT: &str = "/scripted";

/// The directory a `Mount` is answered with when its script has no answer left.
const DIR: &str = "/scripted/tree";

/// What the service answers, call by call (each call with no answer left in its list is taken,
/// a `Mount` with [`DIR`]), whether a `Mount` is never answered, and the calls it was asked.
#[derive(Default)]
struct Script {
    prepare: VecDeque<Result<(), Status>>,
    mount: VecDeque<Result<String, Status>>,
    release: VecDeque<Result<(), Status>>,
    silent: bool,
    calls: Vec<&'static str>,
}

/// The service of a [`Script`].
#[derive(Clone)]
struct Front(Arc<Mutex<Script>>);

#[tonic::async_trait]
impl MountProvider for Front {
    async fn prepare(
        &self,
        _: Request<PrepareRequest>,
    ) -> Result<Response<PrepareResponse>, Status> {
        let mut script = self.0.lock().unwrap();
        script.calls.push("Prepare");
        let answer = script.prepare.pop_front().unwrap_or(Ok(()));
        answer.map(|()| Response::new(PrepareResponse {}))
    }

    async fn mount(&self, _: Request<MountRequest>) -> Result<Response<MountResponse>, Status> {
        let answer = {
            let mut script = self.0.lock().unwrap();
            script.calls.push("Mount");
            let answer = script.mount.pop_front();
            (!script.silent).then(|| answer.unwrap_or_else(|| Ok(DIR.to_owned())))
        };
        match answer {
            Some(answer) => answer.map(|path| {
                Response::new(MountResponse {
                    path,
                    ..MountResponse::default()
                })
            }),
            None => std::future::pending().await,
        }
    }

    async fn release(
        &self,
        _: Request<ReleaseRequest>,
    ) -> Result<Response<ReleaseResponse>, Status> {
        let mut script = self.0.lock().unwrap();
        script.calls.push("Release");
        let answer = script.release.pop_front().unwrap_or(Ok(()));
        answer.map(|()| Response::new(ReleaseResponse {}))
    }

    async fn sweep(&self, _: Request<SweepRequest>) -> Result<Response<SweepResponse>, Status> {
        Err(Status::unimplemented("the verb never sweeps"))
    }
}

/// A scripted service on a socket in a scratch directory, and an empty directory to mount at.
struct Scripted {
    script: Arc<Mutex<Script>>,
    dir: TestDir,
    socket: PathBuf,
    task: JoinHandle<()>,
}

impl Scripted {
    fn start(name: &str, script: Script) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        std::fs::create_dir(dir.path().join("mnt")).unwrap();
        let socket = dir.path().join("provider.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let script = Arc::new(Mutex::new(script));
        let service = MountProviderServer::new(Front(Arc::clone(&script)));
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let service = service.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request: hyper::Request<Incoming>| {
                        let mut service = service.clone();
                        async move { service.call(request).await }
                    });
                    let _ = http2::Builder::new(TokioExecutor::new())
                        .timer(TokioTimer::new())
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Self {
            script,
            dir,
            socket,
            task,
        }
    }

    /// The directory to mount at.
    fn at(&self) -> PathBuf {
        self.dir.path().join("mnt")
    }

    fn node(&self, ttl_max: Duration) -> Node {
        Node {
            socket: self.socket.clone(),
            ttl_max,
            folder: cas(),
            mountpoint: PathBuf::from(MOUNT),
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.script.lock().unwrap().calls.clone()
    }

    /// What a person is told the service at this socket answered `code` with `why`.
    fn answered(&self, code: &str, why: &str) -> String {
        format!(
            "the mount service at {} answered {code}: {why}",
            self.socket.display()
        )
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The tree the scripted tests mount.
fn id() -> TreeDigest {
    TreeDigest::from_hex(&"3".repeat(64)).unwrap()
}

/// A script whose `Prepare` answers `prepare` in turn, and whose `Mount` answers `mount`.
fn script(
    prepare: Vec<Result<(), Status>>,
    mount: Vec<Result<String, Status>>,
    release: Vec<Result<(), Status>>,
) -> Script {
    Script {
        prepare: prepare.into(),
        mount: mount.into(),
        release: release.into(),
        ..Script::default()
    }
}

/// Asserts that a `Prepare` or a `Mount` answered `UNAVAILABLE` is asked again after [`AGAIN`],
/// each new reason said once (a reason said already is not said again), until the tree is placed
/// and bound.
#[tokio::test]
async fn while_the_service_is_unavailable_it_is_asked_again_saying_each_new_reason_once() {
    let unavailable = |why: &str| Err(Status::unavailable(why));
    let service = Scripted::start(
        "mount-wait",
        script(
            vec![
                unavailable("warming"),
                unavailable("warming"),
                unavailable("loading"),
            ],
            vec![Err(Status::unavailable("placing"))],
            vec![],
        ),
    );
    let at = service.at();
    let (fake, steps) = (Fake::default(), Steps::default());
    let stop = stop_at(&steps, 1);
    let node = service.node(Duration::from_secs(3600));
    let said = mounting(&node, id(), &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(steps.agains(), 4);
    let waiting = |why: &str| format!("tierstore mount: waiting for the mount service: {why}\n");
    assert_eq!(
        said.err,
        format!(
            "{}{}{}{}tierstore mount: unmounted {}\n",
            waiting("warming"),
            waiting("loading"),
            waiting("placing"),
            mounted_line(&id(), &at),
            at.display()
        )
    );
    assert_eq!(
        service.calls(),
        [
            "Prepare", "Prepare", "Prepare", "Prepare", "Prepare", "Mount", "Prepare", "Mount",
            "Release"
        ]
    );
    assert_eq!(
        fake.calls(),
        [Call::Bind(DIR.into(), at.clone()), Call::Unmount(at)]
    );
}

/// Asserts that a `Prepare` refused other than for another tree (`FAILED_PRECONDITION`,
/// `INVALID_ARGUMENT`) is `tree <id> is refused:` and the reason, that any other status is told
/// naming the socket, and that each releases the source and binds nothing.
#[tokio::test]
async fn a_refusal_of_the_prepare_releases_the_source_and_is_told() {
    for (answer, told) in [
        (Status::failed_precondition("the store refuses it"), None),
        (Status::invalid_argument("not a ref"), None),
        (Status::internal("a bug"), Some(("Internal", "a bug"))),
    ] {
        let why = answer.message().to_owned();
        let service = Scripted::start("mount-prepare", script(vec![Err(answer)], vec![], vec![]));
        let (fake, steps) = (Fake::default(), Steps::default());
        let node = service.node(Duration::from_secs(3600));
        let said = mounting(&node, id(), &service.at(), &fake, &steps, Arc::default()).await;
        let wanted = match told {
            None => format!("tree {} is refused: {why}", id()),
            Some((code, why)) => service.answered(code, why),
        };
        assert_eq!(said.done, Err(wanted));
        assert_eq!(service.calls(), ["Prepare", "Release"]);
        assert_eq!(fake.calls(), []);
    }
}

/// Asserts that a `Mount` answered with a status that is not one of the protocol's refusals is
/// told naming the socket, releases the source and binds nothing.
#[tokio::test]
async fn a_mount_answered_with_another_status_releases_the_source_and_is_told() {
    let service = Scripted::start(
        "mount-status",
        script(vec![], vec![Err(Status::internal("a bug"))], vec![]),
    );
    let (fake, steps) = (Fake::default(), Steps::default());
    let node = service.node(Duration::from_secs(3600));
    let said = mounting(&node, id(), &service.at(), &fake, &steps, Arc::default()).await;
    assert_eq!(said.done, Err(service.answered("Internal", "a bug")));
    assert_eq!(service.calls(), ["Prepare", "Prepare", "Mount", "Release"]);
    assert_eq!(fake.calls(), []);
}

/// Asserts that a `Release` that fails at the stop is said with the service's answer and with
/// `tierstore unmount <path>`, which releases it, and that the stop still ends with success.
#[tokio::test]
async fn a_release_that_fails_is_said_with_how_to_finish_it() {
    let service = Scripted::start(
        "mount-release",
        script(vec![], vec![], vec![Err(Status::unavailable("busy"))]),
    );
    let at = service.at();
    let (fake, steps) = (Fake::default(), Steps::default());
    let stop = stop_at(&steps, 1);
    let node = service.node(Duration::from_secs(3600));
    let said = mounting(&node, id(), &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    let shown = at.display();
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: the tree of {shown} was not released: {}; `tierstore unmount {shown}` releases it\ntierstore mount: unmounted {shown}\n",
            mounted_line(&id(), &at),
            service.answered("Unavailable", "busy"),
        )
    );
}

/// Asserts that a renewal answered with another directory than the bind shows is said, removes
/// the bind, and binds the directory the tree is placed at again.
#[tokio::test]
async fn a_renewal_answered_with_another_directory_unmounts_and_binds_the_new_one() {
    let other = "/scripted/other";
    let service = Scripted::start(
        "mount-moved",
        script(
            vec![],
            vec![
                Ok(DIR.to_owned()),
                Ok(other.to_owned()),
                Ok(other.to_owned()),
            ],
            vec![],
        ),
    );
    let at = service.at();
    let (fake, steps) = (Fake::default(), Steps::default());
    let stop = stop_at(&steps, 2);
    let node = service.node(3 * WATCH);
    let said = mounting(&node, id(), &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(
        fake.calls(),
        [
            Call::Bind(DIR.into(), at.clone()),
            Call::Unmount(at.clone()),
            Call::Bind(other.into(), at.clone()),
            Call::Unmount(at.clone()),
        ]
    );
    let shown = at.display();
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: the renewal of {shown} was answered with another directory, {other}; mounting it again\ntierstore mount: unmounted {shown}\n",
            mounted_line(&id(), &at),
        )
    );
}

/// Asserts that a stop while the tree is being placed again after a failed renewal (its bind
/// removed already) releases the source, binds nothing more and ends with success.
#[tokio::test]
async fn a_stop_while_the_tree_is_placed_again_releases_it_and_binds_nothing() {
    let service = Scripted::start(
        "mount-replace",
        script(
            vec![Ok(()), Ok(()), Err(Status::unavailable("warming"))],
            vec![Ok(DIR.to_owned()), Err(Status::unavailable("gone"))],
            vec![],
        ),
    );
    let at = service.at();
    let (fake, steps, stop) = (Fake::default(), Steps::default(), Arc::new(Notify::new()));
    let told = Arc::clone(&stop);
    steps.at_again(1, move || told.notify_one());
    let node = service.node(3 * WATCH);
    let said = mounting(&node, id(), &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(
        fake.calls(),
        [
            Call::Bind(DIR.into(), at.clone()),
            Call::Unmount(at.clone())
        ]
    );
    let shown = at.display();
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: the renewal of {shown} was answered {}; mounting it again\ntierstore mount: waiting for the mount service: warming\ntierstore mount: unmounted {shown}\n",
            mounted_line(&id(), &at),
            service.answered("Unavailable", "gone"),
        )
    );
    assert_eq!(service.calls().last(), Some(&"Release"));
}

/// Asserts that a placement again after a failed renewal that the service refuses ends the mount
/// with the refusal: the bind removed already, the source released, nothing bound again.
#[tokio::test]
async fn a_placement_again_that_is_refused_ends_the_mount_with_the_refusal() {
    let service = Scripted::start(
        "mount-again-refused",
        script(
            vec![
                Ok(()),
                Ok(()),
                Err(Status::failed_precondition("the store refuses it")),
            ],
            vec![Ok(DIR.to_owned()), Err(Status::internal("a bug"))],
            vec![],
        ),
    );
    let at = service.at();
    let (fake, steps) = (Fake::default(), Steps::default());
    let node = service.node(3 * WATCH);
    let said = mounting(&node, id(), &at, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!("tree {} is refused: the store refuses it", id()))
    );
    assert_eq!(
        service.calls(),
        ["Prepare", "Prepare", "Mount", "Mount", "Prepare", "Release"]
    );
    assert_eq!(
        fake.calls(),
        [
            Call::Bind(DIR.into(), at.clone()),
            Call::Unmount(at.clone())
        ]
    );
    let shown = at.display();
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: the renewal of {shown} was answered {}; mounting it again\n",
            mounted_line(&id(), &at),
            service.answered("Internal", "a bug"),
        )
    );
}

/// Asserts that a path that is a mount already is refused naming the tree its source holds: the
/// other tree a `Prepare` refusal names, this tree at another refusal, and the service's answer
/// when it answers otherwise; and that none of them releases the running mount's source.
#[tokio::test]
async fn a_path_already_mounted_is_refused_naming_its_tree_and_releases_nothing() {
    let other = TreeDigest::from_hex(&"4".repeat(64)).unwrap();
    for (answer, told) in [
        (
            Status::failed_precondition(format!("{ANOTHER_REF}cas/l/{other}")),
            Some(other),
        ),
        (Status::failed_precondition("expired"), Some(id())),
        (Status::unavailable("busy"), None),
    ] {
        let service = Scripted::start("mount-held", script(vec![Err(answer)], vec![], vec![]));
        let at = service.at();
        let (fake, steps) = (Fake::default(), Steps::default());
        fake.mounted_before(Path::new(DIR), &at);
        let node = service.node(Duration::from_secs(3600));
        let said = mounting(&node, id(), &at, &fake, &steps, Arc::default()).await;
        let wanted = match told {
            Some(tree) => format!("{} has tree {tree} mounted; unmount it first", at.display()),
            None => service.answered("Unavailable", "busy"),
        };
        assert_eq!(said.done, Err(wanted));
        assert_eq!(service.calls(), ["Prepare"]);
        assert_eq!(fake.calls(), []);
    }
}

/// Asserts that a call not answered within its bound is told as no answer within that bound, in
/// milliseconds, named by its method (the clock is the test's, moved on while nothing else runs).
#[tokio::test(start_paused = true)]
async fn a_call_with_no_answer_within_its_bound_is_told_so() {
    let service = Scripted::start(
        "mount-silent",
        Script {
            silent: true,
            ..Script::default()
        },
    );
    let client = Service {
        socket: service.socket.clone(),
    };
    let fault = client.mount(&source_of(&service.at())).await.unwrap_err();
    assert!(
        matches!(&fault, Fault::Silent(why) if why == "Mount: no answer within 30000 ms"),
        "{fault:?}"
    );
}

/// Asserts that, for a process without `CAP_SYS_ADMIN`, a link that cannot be made (here, a file
/// another process put at the path while the service was placing the tree) releases the source,
/// says `cannot link <path>` with the system's error, leaves that file, and asks for no bind.
#[tokio::test]
async fn a_link_that_cannot_be_made_releases_the_source() {
    let service = Scripted::start(
        "mount-link-taken",
        script(vec![], vec![Err(Status::unavailable("placing"))], vec![]),
    );
    let at = service.dir.path().join("link");
    let (fake, steps) = (Fake::without_admin(), Steps::default());
    let taken = at.clone();
    steps.at_again(1, move || std::fs::write(&taken, b"theirs").unwrap());
    let node = service.node(Duration::from_secs(3600));
    let said = mounting(&node, id(), &at, &fake, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!(
            "cannot link {}: File exists (os error 17)",
            at.display()
        ))
    );
    assert_eq!(
        service.calls(),
        ["Prepare", "Prepare", "Mount", "Prepare", "Mount", "Release"]
    );
    assert_eq!(std::fs::read(&at).unwrap(), b"theirs");
    assert_eq!(fake.calls(), []);
}

/// Asserts that, for a process without `CAP_SYS_ADMIN`, a renewal answered with another directory
/// than the link shows removes the link and links the directory the tree is placed at again, so
/// the path never shows a placement that is gone; and that the stop then removes that link.
#[tokio::test]
async fn a_renewal_answered_with_another_directory_links_the_new_one() {
    let other = "/scripted/other";
    let service = Scripted::start(
        "mount-link-moved",
        script(
            vec![],
            vec![
                Ok(DIR.to_owned()),
                Ok(other.to_owned()),
                Ok(other.to_owned()),
            ],
            vec![],
        ),
    );
    let at = service.dir.path().join("link");
    let (fake, steps) = (Fake::without_admin(), Steps::default());
    // The link at the first look, and at the second, after the renewal, when the stop is given.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (first, path) = (Arc::clone(&seen), at.clone());
    steps.at(1, move || {
        first
            .lock()
            .unwrap()
            .push(std::fs::read_link(&path).unwrap())
    });
    let stop = Arc::new(Notify::new());
    let (told, second, path) = (Arc::clone(&stop), Arc::clone(&seen), at.clone());
    steps.at(2, move || {
        second
            .lock()
            .unwrap()
            .push(std::fs::read_link(&path).unwrap());
        told.notify_one();
    });
    let node = service.node(3 * WATCH);
    let said = mounting(&node, id(), &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(
        *seen.lock().unwrap(),
        [PathBuf::from(DIR), PathBuf::from(other)]
    );
    assert!(
        std::fs::symlink_metadata(&at).is_err(),
        "the link is removed"
    );
    let shown = at.display();
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: the renewal of {shown} was answered with another directory, {other}; mounting it again\ntierstore mount: unmounted {shown}\n",
            linked_line(&id(), &at),
        )
    );
    assert_eq!(fake.calls(), []);
}
