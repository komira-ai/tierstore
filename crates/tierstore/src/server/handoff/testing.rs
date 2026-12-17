//! Fixtures of the tests of the hand-off: a scratch directory for the control socket, listening
//! sockets, and a fake running instance that says what a test wants it to.

use std::fmt::Display;
use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::time::Duration;

use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::Lent;
use tokio::net::{UnixListener, UnixStream};

use super::wire::{self, Frame};
use super::{Front, Handoff, Socket};

/// The longest a test of the hand-off waits for one step: twice the longest step (the lingering
/// close of a connection whose client keeps its end open, which waits the server's
/// `header_timeout` of 60s), so it only turns a step that never ends into a failure that names
/// it. No test passes or fails by how long a step took.
const BOUND: Duration = Duration::from_secs(120);

/// What `waiting` gives, or a failure of the test that names `step` if it has not given it within
/// [`BOUND`]: a test that would hang fails instead, and says where.
pub(crate) async fn within<F: Future>(step: impl Display, waiting: F) -> F::Output {
    let waited = tokio::time::timeout(BOUND, waiting).await;
    let hung = |_| format!("{step}: not done within {BOUND:?}, so the test stops here");
    waited.map_err(hung).expect("every step of a test ends")
}

/// Runs `steps` and gives what they give, polling `running` beside them in this test's own
/// future; fails the test if `running` ends first. A test on a paused clock that later waits with
/// [`within`] for `running` to end polls it itself, rather than as a task of its own: tokio
/// advances a paused clock in a park that found no task to run even when that park also read the
/// I/O event that wakes a task, and then polls the test's own future before any task, so a
/// [`within`] around a task's handle fails when that task's last step waits on such an event (the
/// end of a connection). Polled here, `running` reads its event in the same poll as [`within`]'s
/// deadline is looked at, and the step ends first.
pub(crate) async fn beside<R: Future + Unpin, S: Future>(running: &mut R, steps: S) -> S::Output {
    tokio::select! {
        biased;
        given = steps => given,
        _ = running => panic!("what the test runs beside its steps ended before them"),
    }
}

/// Ends `stream`, one side of a conversation, as the exit of the process that holds it does: the
/// other side reads the end at once. A drop closes only this descriptor of the connection, and the
/// other side reads the end once every descriptor of it is closed: a child process that another
/// test of this binary forks holds a copy of each descriptor of the process until it runs its
/// program, and a test on a paused clock that waits for the end meanwhile sees the clock jump past
/// [`within`]'s bound.
pub(crate) fn hang_up(stream: UnixStream) {
    rustix::net::shutdown(&stream, rustix::net::Shutdown::Both).expect("the connection ended");
}

/// A scratch directory and the path of a control socket in it. Keep the directory while the
/// path is used.
pub(crate) fn scratch() -> (TestDir, PathBuf) {
    let dir = TestDir::under(std::env::temp_dir(), "handoff");
    let path = dir.path().join("control.sock");
    (dir, path)
}

/// The hand-off of `path`, with a wait that only a hung test reaches.
pub(crate) fn handoff(path: PathBuf) -> Handoff {
    Handoff {
        socket: path,
        wait: Duration::from_secs(3600),
    }
}

/// A listening socket on a loopback port the system picks, and its address.
pub(crate) fn listening() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a socket");
    let addr = listener.local_addr().expect("an address");
    (listener, addr)
}

/// A listening socket on the address of `lent`, which holds the port against every other bind of
/// port 0 while the caller keeps it: a test that closes the socket and then connects to the
/// address reaches no listener of another test.
pub(crate) fn listening_on(lent: &Lent) -> TcpListener {
    TcpListener::bind(lent.addr()).expect("a socket on the lent port")
}

/// The socket of `front` that is a copy of `listener`.
pub(crate) fn socket(front: Front, listener: &TcpListener) -> Socket {
    Socket::new(front, listener.try_clone().expect("a copy"))
}

/// A client's connection to the control socket at `path`.
pub(crate) async fn connect(path: &std::path::Path) -> UnixStream {
    UnixStream::connect(path).await.expect("a connection")
}

/// Sends the request `lines` on `stream` and reads the answer.
pub(crate) async fn ask(stream: &UnixStream, lines: &[&str]) -> Frame {
    send(stream, lines).await;
    wire::recv(stream).await.expect("an answer")
}

/// Sends a frame of `lines` with no descriptor.
pub(crate) async fn send(stream: &UnixStream, lines: &[&str]) {
    let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    wire::send(stream, &lines, &[]).await.expect("sent");
}

/// A fake running instance at `path`: it reads one request, answers with `lines` and `fds`, and,
/// if `then` is given, reads the taker's answer and replies with `then`. Returns when it is done.
pub(crate) fn pretending(
    path: &std::path::Path,
    lines: Vec<String>,
    fds: Vec<TcpListener>,
    then: Option<Vec<String>>,
) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("a control socket");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("a taker");
        wire::recv(&stream).await.expect("a request");
        let borrowed: Vec<BorrowedFd<'_>> = fds.iter().map(AsFd::as_fd).collect();
        wire::send(&stream, &lines, &borrowed).await.expect("sent");
        if let Some(then) = then {
            wire::recv(&stream).await.expect("an answer");
            wire::send(&stream, &then, &[]).await.expect("sent");
        }
    })
}

/// [`pretending`], with `before_then` run after the taker's answer is read and before `then` is
/// sent: a test changes the world at the very point between the taker's `ack` and its `done`.
pub(crate) fn pretending_with(
    path: &std::path::Path,
    lines: Vec<String>,
    fds: Vec<TcpListener>,
    then: Vec<String>,
    before_then: impl FnOnce() + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("a control socket");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("a taker");
        wire::recv(&stream).await.expect("a request");
        let borrowed: Vec<BorrowedFd<'_>> = fds.iter().map(AsFd::as_fd).collect();
        wire::send(&stream, &lines, &borrowed).await.expect("sent");
        wire::recv(&stream).await.expect("an answer");
        before_then();
        wire::send(&stream, &then, &[]).await.expect("sent");
    })
}

/// What a fake mount was told, in order: `quiesce`, `resume`, `give up`.
pub(crate) type Steps = std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>;

/// A mount for the offer of the one hand-over, in `dir`, that records the steps it is told: its
/// device is one end of a datagram socket pair (the other end is returned, as the kernel's), and
/// its control socket listens at `fs-control.sock` in `dir`. Its mount point is `mnt` in `dir`.
pub(crate) fn fake_mount(
    dir: &std::path::Path,
) -> (super::Mount, Steps, std::os::unix::net::UnixDatagram) {
    fake_mount_at(dir, "fs")
}

/// [`fake_mount`], with its control socket at `<name>-control.sock` in `dir`, so that a test makes
/// two in one directory.
pub(crate) fn fake_mount_at(
    dir: &std::path::Path,
    name: &str,
) -> (super::Mount, Steps, std::os::unix::net::UnixDatagram) {
    use std::sync::{Arc, Mutex};
    let (device, kernel) = std::os::unix::net::UnixDatagram::pair().expect("a pair");
    let at = dir.join(format!("{name}-control.sock"));
    let control = std::os::unix::net::UnixListener::bind(&at).expect("bound");
    let steps: Steps = Arc::new(Mutex::new(Vec::new()));
    let step = |name: &'static str| -> super::mount::Step {
        let steps = Arc::clone(&steps);
        Arc::new(move || steps.lock().expect("the steps").push(name))
    };
    let mount = super::Mount {
        mountpoint: dir.join("mnt"),
        control: at,
        share: Arc::new(move || {
            let device = device.as_fd().try_clone_to_owned()?;
            Ok((device, control.as_fd().try_clone_to_owned()?))
        }),
        lock: Arc::new(|| Ok(None)),
        quiesce: step("quiesce"),
        resume: step("resume"),
        give_up: step("give up"),
        wait: std::time::Duration::from_secs(3600),
        claim: Arc::default(),
    };
    (mount, steps, kernel)
}

/// The steps `steps` recorded so far.
pub(crate) fn told(steps: &Steps) -> Vec<&'static str> {
    steps.lock().expect("the steps").clone()
}

/// The lines of `frame`, as text.
pub(crate) fn texts(lines: &[String]) -> Vec<&str> {
    lines.iter().map(String::as_str).collect()
}

/// The device and inode of the file a descriptor is of: two descriptors of one file have the same.
pub(crate) fn identity(fd: BorrowedFd<'_>) -> (u64, u64) {
    // Through std, whose numbers are `u64` on every system (macOS's `st_dev` is an `i32`).
    let file = std::fs::File::from(fd.try_clone_to_owned().expect("a copy"));
    let meta = file.metadata().expect("a stat");
    (meta.dev(), meta.ino())
}

/// Yields to the other tasks a thousand times: what a test does before it asserts that something
/// has not happened, which proves nothing about time.
pub(crate) async fn settle() {
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
}

/// Asserts that a step that never ends fails the test with the step's name, on the paused clock
/// (no real time passes).
#[tokio::test(start_paused = true)]
#[should_panic(expected = "a step that never ends: not done within 120s, so the test stops here")]
async fn a_step_that_never_ends_fails_with_its_name() {
    within("a step that never ends", std::future::pending::<()>()).await;
}

/// Asserts that a test fails, naming what happened, when what it runs beside its steps ends
/// before them: the steps would otherwise go on without the work they were to run beside.
#[tokio::test]
#[should_panic(expected = "what the test runs beside its steps ended before them")]
async fn what_ends_before_the_steps_it_runs_beside_fails_the_test() {
    let mut running = std::pin::pin!(std::future::ready(()));
    beside(&mut running, std::future::pending::<()>()).await;
}

/// Asserts that the steps' answer is given while what runs beside them goes on, and that a
/// connection hung up ends for the other side at once while a copy of the descriptor of the side
/// that hung up lives, as a child process that another test forks holds one: the other side reads
/// the end, on a paused clock, before [`within`]'s bound.
#[tokio::test(start_paused = true)]
async fn a_connection_hung_up_ends_for_the_other_side_while_a_copy_of_its_descriptor_lives() {
    let (near, far) = UnixStream::pair().expect("a pair");
    let copy = near.as_fd().try_clone_to_owned().expect("a copy");
    let mut running = std::pin::pin!(std::future::pending::<()>());
    let given = beside(&mut running, async {
        hang_up(near);
        7
    })
    .await;
    assert_eq!(given, 7);
    let ended = within("the end of the connection", wire::recv(&far)).await;
    assert_eq!(ended.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    drop(copy);
}
