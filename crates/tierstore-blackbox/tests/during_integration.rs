//! The load of the live rig (`Loads` for `Live`) over stand-ins: a shell script as the node of
//! each unit, which writes the line of the new instance's ack to its standard error at its start
//! as tierstore does, a tree laid out in
//! a directory as the mount, and a mount provider of the test on the node's socket for the
//! placer. Its name ends in `_integration`: the rig reads the node's `/proc/<pid>/status`.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use support::provider::FakeProvider;
use tierstore_blackbox::during::calls::{Answer, Marker, Op};
use tierstore_blackbox::during::load::PACE;
use tierstore_blackbox::during::{Loads as _, Plan};
use tierstore_blackbox::live::{Live, NodeCommand, Setup, Tuning};
use tierstore_blackbox::rig::Rig as _;
use tierstore_blackbox::tree::Tree;
use tierstore_testkit::dir::TestDir;
use tonic::Status;

fn scratch(name: &str) -> (TestDir, PathBuf) {
    let temp = std::env::temp_dir();
    TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        name,
        "provider.sock",
    )
}

/// The stand-in node: unit `a` or `b` by its notify socket. Unit `b`, started as the new instance
/// of a hand-over, writes the line of its ack; each unit ends with status 0 when `exit-<unit>` is
/// in the directory.
const STAND_IN: &str = r#"
u=${NOTIFY_SOCKET##*-}; u=${u%.sock}
d=${NOTIFY_SOCKET%/*}
echo "stand-in listen=127.0.0.1:1 unit=$u pid=$$"
[ "$u" = b ] && echo "tierstore: start: asking the running instance for its mount and sockets took 1 ms" >&2
while [ ! -e "$d/exit-$u" ]; do sleep 0.05; done
exit 0
"#;

fn stand_in() -> NodeCommand {
    Box::new(|_file: &Path| {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(STAND_IN);
        command
    })
}

fn setup(dir: &Path) -> Setup {
    Setup {
        dir: dir.to_owned(),
        fake_s3: PathBuf::from(support::FAKE_S3),
        small_disk: None,
        budget_mib: 64,
        max_placements: None,
        write_through: false,
        max_concurrent_fills: None,
        answer_delay_ms: 0,
        fs: false,
        socket_wait: Duration::from_secs(30),
        switching: true,
        handover_wait: Duration::from_secs(30),
        farm: false,
        job: Vec::new(),
        tuning: Tuning::default(),
        ownership: None,
    }
}

/// Writes every file of `tree` under `root`, as a mount of it shows them.
fn lay_out(tree: &Tree, root: &Path) {
    for n in 0..tree.files() {
        let path = root.join(tree.nth_path(n));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, tree.nth_bytes(n)).unwrap();
    }
}

/// Waits until `done` holds, looking every 10 ms.
async fn until(mut done: impl FnMut() -> bool) {
    while !done() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Asserts the load of the live rig through a hand-over whose old instance is killed after its
/// ack: the lanes call on the tree's files, the put directory and the handles opened at the
/// start, and the placer prepares and mounts fresh sources on the provider's socket (a refused
/// Prepare and a refused Mount recorded as such, the oldest sources released past the ones it
/// keeps), whose directories a lane stats; the ack is read from the new instance's log and the
/// kill is the rig's mark; the killed instance is started again and serves alone; a second kill
/// or start is refused; the kernel's count is refused for a directory that is no FUSE mount; and
/// the load stops with every call answered as the files answer it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_live_load_runs_through_a_killed_hand_over() {
    let (dir, socket) = scratch("during-live");
    let mountpoint = dir.path().join("fs");
    let tree = Tree::new("during", 64, 16).unwrap();
    lay_out(&tree, &mountpoint.join("held"));
    let put = mountpoint.join("put");
    std::fs::create_dir_all(&put).unwrap();
    let provider = FakeProvider::serve(&socket, &mountpoint.join("mount-provider"));
    let mut live = Live::start(setup(dir.path()), stand_in()).await.unwrap();
    assert_eq!(live.mountpoint(), mountpoint);
    let plan = Plan {
        lanes: 9,
        root: mountpoint.clone(),
        held: vec![(mountpoint.join("held"), tree.clone())],
        cold: None,
        put: Some(put.clone()),
        placer: Some(tree.clone()),
        handles: 2,
    };
    // Before the load: nothing to hold, no marks, no calls.
    live.load_pause(true);
    live.load_pause(false);
    assert_eq!(live.marks(), Vec::new());
    assert_eq!(live.load_stop(), Vec::new());
    provider.answer_next_of("Prepare", Status::unavailable("busy"));
    provider.answer_next_of("Mount", Status::unavailable("busy"));
    live.load_start(&plan).unwrap();
    assert_eq!(live.load_start(&plan).unwrap_err(), "the load runs already");
    assert_eq!(
        live.waiting().unwrap_err(),
        format!(
            "/proc/self/mountinfo names no FUSE mount at {} (as the load started)",
            mountpoint.display()
        )
    );

    live.begin_hand_over().await.unwrap();
    until(|| live.marks().iter().any(|m| m.marker == Marker::Ack)).await;
    // The new instance gives way, as it does when its offer's connection ends with the old one.
    std::fs::write(dir.path().join("exit-b"), b"").unwrap();
    let said = live.kill_in_hand_over().await.unwrap();
    assert!(
        said.contains("; tierstore-a killed after the ack; "),
        "{said}"
    );
    assert!(said.ends_with("; tierstore-a serves"), "{said}");
    assert_eq!(live.running(), ['a']);
    assert_eq!(
        live.kill_in_hand_over().await.unwrap_err(),
        "no hand-over runs"
    );

    let released = || {
        provider
            .calls()
            .iter()
            .filter(|call| call.starts_with("Release "))
            .count()
    };
    until(|| released() >= 2).await;
    live.load_pause(true);
    // The lanes and the placer look at the hold a few times; nothing asserted depends on how often.
    tokio::time::sleep(PACE * 5).await;
    live.load_pause(false);
    let calls = live.load_stop();
    assert_eq!(live.load_stop(), Vec::new());
    let marks: Vec<(char, Marker)> = live.marks().iter().map(|m| (m.unit, m.marker)).collect();
    assert_eq!(
        marks
            .iter()
            .filter(|m| m.1 != Marker::Exit)
            .copied()
            .collect::<Vec<_>>(),
        vec![('b', Marker::Ack), ('a', Marker::Killed)]
    );

    for op in [
        Op::Root,
        Op::Placed,
        Op::Lookup,
        Op::Read,
        Op::Listing,
        Op::Missing,
        Op::PutWrite,
        Op::PutCommit,
        Op::Held,
        Op::Prepare,
        Op::Mount,
    ] {
        assert!(calls.iter().any(|c| c.op == op), "{op:?}: {calls:?}");
    }
    let refused: Vec<Op> = calls
        .iter()
        .filter(|c| matches!(c.done, Some((_, Answer::Refused(_)))))
        .map(|c| c.op)
        .collect();
    assert_eq!(refused, [Op::Prepare, Op::Mount]);
    for call in &calls {
        let (_, answer) = call.done.as_ref().unwrap();
        let want = if call.op == Op::Missing {
            Answer::Errno(2)
        } else {
            Answer::Done
        };
        if !matches!(answer, Answer::Refused(_)) {
            assert_eq!(answer, &want, "{call:?}");
        }
    }

    live.stop().await.unwrap();
    provider.stop().await;
}

/// Asserts that a kill in a hand-over whose new instance does not give way fails once the rig's
/// wait for one instance is over, naming the instances that run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_after_which_two_instances_run_fails() {
    let (dir, _) = scratch("during-two");
    let mountpoint = dir.path().join("fs");
    std::fs::create_dir_all(&mountpoint).unwrap();
    let mut short = setup(dir.path());
    short.handover_wait = Duration::from_secs(1);
    let mut live = Live::start(short, stand_in()).await.unwrap();
    let plan = Plan {
        lanes: 1,
        root: mountpoint,
        held: Vec::new(),
        cold: None,
        put: None,
        placer: None,
        handles: 0,
    };
    live.load_start(&plan).unwrap();
    live.begin_hand_over().await.unwrap();
    assert_eq!(
        live.kill_in_hand_over().await.unwrap_err(),
        "2 instance(s) run 1s after tierstore-a was killed in the hand-over, not one"
    );
    let calls = live.load_stop();
    assert!(calls.iter().all(|call| call.op == Op::Root), "{calls:?}");
    for unit in ['a', 'b'] {
        std::fs::write(dir.path().join(format!("exit-{unit}")), b"").unwrap();
    }
    live.stop().await.unwrap();
}
