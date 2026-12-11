//! Starts of `tierstore` at the same time over one hand-off socket: they take turns, and the
//! second takes the sockets of the first over.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};
use tierstore::server::build_info::VERSION;
use tierstore_testkit::port::Lent;
use tierstore_testkit::reaped::{Reaped, first_line, spawn};

use crate::files::{Files, Tables, socket_dir};

const BIN: &str = env!("CARGO_BIN_EXE_tierstore");

/// The most polls of a state that a process changes; the polls are spaced, and a test that never
/// sees the state fails.
const POLLS: usize = 1200;

/// The space between two polls.
const POLL: Duration = Duration::from_millis(50);

/// A process started with its stdout piped and its stderr in a file.
struct Started {
    child: Reaped,
    stderr: PathBuf,
}

impl Started {
    /// Starts the binary with `flags`; its standard error goes to the file `stderr`.
    fn new(flags: &[String], stderr: PathBuf) -> Self {
        let mut command = Command::new(BIN);
        command
            .args(flags)
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr).unwrap());
        Self {
            child: spawn(&mut command, 3).unwrap(),
            stderr,
        }
    }

    /// What the process has said on stderr so far.
    fn said(&self) -> String {
        std::fs::read_to_string(&self.stderr).unwrap()
    }

    /// The exit code, if the process has ended.
    fn ended(&mut self) -> Option<Option<i32>> {
        self.child.try_wait().unwrap().map(|status| status.code())
    }

    fn signal(&self, signal: Signal) {
        let pid = Pid::from_raw(i32::try_from(self.child.id()).unwrap()).unwrap();
        kill_process(pid, signal).unwrap();
    }
}

/// The flags of a start over a file with an S3 interface at `addr`, memory tiers, and the control
/// socket `socket`.
fn flags_of(files: &Files, addr: &str, socket: &Path) -> Vec<String> {
    let tables = Tables {
        listen: vec![addr.to_owned()],
        server: format!("handoff_socket = \"{}\"", socket.display()),
        ..Tables::default()
    };
    files.flags_of(&tables, &["--drain-lb-wait", "50ms"])
}

/// The status of `/readyz` at `addr`, none if nothing answers.
async fn readyz(addr: &str) -> Option<u16> {
    let client = tierstore_testkit::http::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();
    let sent = client.get(format!("http://{addr}/readyz")).send().await;
    sent.ok().map(|answer| answer.status().as_u16())
}

/// Asserts that two processes started at once from one file, with one hand-off socket and one
/// S3 address, end with exactly one serving: the process that was second to take its turn takes
/// the sockets of the first, and the first exits with status 0 after handing over, never with
/// status 1 for an address already bound; the survivor answers `/readyz` 200 at the address and
/// exits 0 on SIGTERM, and the control socket is gone then. Catches: two starts that both find no
/// running instance and both bind the address, so that one of them fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_starts_at_once_over_one_hand_off_socket_end_with_one_serving() {
    let files = Files::new("bin-turn-two");
    let (dir, socket) = socket_dir("ts-turn", "control.sock");
    // Lent until the test ends, after the processes it started have been stopped.
    let lent = Lent::new();
    let addr = lent.addr().to_string();
    let flags = flags_of(&files, &addr, &socket);
    let mut one = Started::new(&flags, dir.path().join("one.err"));
    let mut two = Started::new(&flags, dir.path().join("two.err"));

    // One of them has handed its sockets over and ended.
    let mut gone = None;
    for _ in 0..POLLS {
        gone = match (one.ended(), two.ended()) {
            (Some(code), _) => Some((code, 0)),
            (None, Some(code)) => Some((code, 1)),
            (None, None) => None,
        };
        if gone.is_some() {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    let (code, which) = gone.expect("one of the two starts ended");
    let (ended, serving) = if which == 0 {
        (&one, &mut two)
    } else {
        (&two, &mut one)
    };
    assert_eq!(code, Some(0), "stderr: {}", ended.said());
    assert!(serving.ended().is_none(), "stderr: {}", serving.said());

    let mut ready = None;
    for _ in 0..POLLS {
        ready = readyz(&addr).await;
        if ready == Some(200) {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(ready, Some(200), "stderr: {}", serving.said());
    assert!(serving.ended().is_none(), "the one that serves is running");

    serving.signal(Signal::TERM);
    for _ in 0..POLLS {
        if serving.ended().is_some() {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(serving.ended(), Some(Some(0)));
    assert!(!socket.exists(), "a process that stops removes its socket");
}

/// Asserts that a start whose turn file is locked by another process prints on stderr that
/// another instance is starting and holds the turn file, and waits: it binds nothing (nothing
/// answers at its address) and makes no control socket while the lock is held; and that it
/// serves, and prints its start line, once the lock is let go. Catches: a start that does not
/// wait for the instance that is starting.
#[tokio::test]
async fn a_start_waits_while_another_start_holds_the_turn_and_serves_after() {
    let files = Files::new("bin-turn-wait");
    let (dir, socket) = socket_dir("ts-turn", "control.sock");
    // Lent until the test ends, after the process it started has been stopped.
    let lent = Lent::new();
    let addr = lent.addr().to_string();
    let flags = flags_of(&files, &addr, &socket);

    let turn = format!("{}.start", socket.display());
    let held = File::create(&turn).unwrap();
    held.lock().unwrap();
    let mut waiting = Started::new(&flags, dir.path().join("waiting.err"));
    let note = format!(
        "tierstore: another instance is starting and holds {turn}; this start waits for it to \
         serve\n"
    );
    let mut said = String::new();
    for _ in 0..POLLS {
        said = waiting.said();
        if !said.is_empty() {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(said, note);
    assert!(waiting.ended().is_none());
    assert!(
        !socket.exists(),
        "a start that waits makes no control socket"
    );
    assert_eq!(
        readyz(&addr).await,
        None,
        "a start that waits binds nothing"
    );

    drop(held);
    let stdout = waiting.child.stdout.take().unwrap();
    let (line, _reader) = first_line(stdout, Duration::from_secs(30)).unwrap();
    assert!(
        line.starts_with(&format!("tierstore {VERSION} listen={addr}")),
        "{line}"
    );
    assert!(socket.exists());
    assert_eq!(readyz(&addr).await, Some(200));
    waiting.signal(Signal::TERM);
    for _ in 0..POLLS {
        if waiting.ended().is_some() {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    assert_eq!(waiting.ended(), Some(Some(0)));
}
