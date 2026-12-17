//! The live rig's two units over stand-ins: a shell script as the node that prints a start line
//! with what its manager gave it (its standard input, its descriptor 3, `LISTEN_PID`, `LISTEN_FDS`,
//! `LISTEN_FDNAMES`) and ends when a file says so, and this test as the node that stores its
//! descriptor, by a datagram with `SCM_RIGHTS` to the unit's notify socket. Its name ends in
//! `_integration`: the rig reads the node's `/proc/<pid>/status`.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::collections::BTreeMap;
use std::io::{IoSlice, Read as _};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use tierstore_blackbox::live::{Live, NodeCommand, Setup, Tuning};
use tierstore_blackbox::rig::{Rig as _, Switch};
use tierstore_testkit::dir::TestDir;

fn scratch(name: &str) -> (TestDir, PathBuf) {
    let temp = std::env::temp_dir();
    TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        name,
        "provider.sock",
    )
}

/// The stand-in node. It is unit `a` or `b` by its notify socket (`notify-<unit>.sock`), and
/// refuses to start when `abort-<unit>` is in the directory. Its start line has the unit, its pid,
/// what its standard input and its descriptor 3 are, the variables of the manager, and the
/// binary it stands in for (`BINARY`, `none` when it is not set). It ends
/// with status 0 when `exit-<unit>` is there, and with status 3 when `fail-<unit>` is.
const STAND_IN: &str = r#"
u=${NOTIFY_SOCKET##*-}; u=${u%.sock}
d=${NOTIFY_SOCKET%/*}
[ -e "$d/abort-$u" ] && exit 1
fd3=none
[ -n "$LISTEN_FDS" ] && fd3=$(readlink /proc/self/fd/3)
echo "stand-in listen=127.0.0.1:1 unit=$u pid=$$ listen_pid=${LISTEN_PID-none} fds=${LISTEN_FDS-none} names=${LISTEN_FDNAMES-none} fd0=$(readlink /proc/self/fd/0) fd3=$fd3 bin=${BINARY-none}"
while [ ! -e "$d/exit-$u" ] && [ ! -e "$d/fail-$u" ]; do sleep 0.05; done
[ -e "$d/fail-$u" ] && exit 3
exit 0
"#;

fn stand_in() -> NodeCommand {
    Box::new(|_file: &Path| {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(STAND_IN);
        command
    })
}

/// The stand-in node as the binary `binary`, which its start line names.
fn stand_in_for(binary: &'static str) -> NodeCommand {
    Box::new(move |_file: &Path| {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(STAND_IN).env("BINARY", binary);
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

/// Stores `fd` under `fuse` at the notify socket of `unit`, as the node does, and waits until the
/// manager has handled it (a `BARRIER=1` with a pipe it closes).
fn store(dir: &Path, unit: char, fd: &OwnedFd) {
    let socket = dir.join(format!("notify-{unit}.sock"));
    let send = |text: &str, fd: &OwnedFd| {
        let datagram = UnixDatagram::unbound().unwrap();
        datagram.connect(&socket).unwrap();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        let fds = [fd.as_fd()];
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        let iov = [IoSlice::new(text.as_bytes())];
        sendmsg(&datagram, &iov, &mut control, SendFlags::empty()).unwrap();
    };
    send("FDSTORE=1\nFDNAME=fuse", fd);
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    send("BARRIER=1", &OwnedFd::from(theirs));
    ours.read_to_end(&mut Vec::new()).unwrap();
}

/// The words `key=value` of the stand-in lines in the log of `unit`, one map per start.
fn starts(dir: &Path, unit: char) -> Vec<BTreeMap<String, String>> {
    let log = dir.join(format!("logs/tierstore-{unit}.out"));
    let text = std::fs::read_to_string(log).unwrap();
    text.lines()
        .filter(|line| line.starts_with("stand-in "))
        .map(|line| {
            line.split_whitespace()
                .filter_map(|word| word.split_once('='))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect()
        })
        .collect()
}

fn word<'a>(start: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    start.get(key).map(String::as_str).unwrap()
}

/// Asserts what the rig's two units do for each way a node is switched: a first start has no
/// stored descriptor and none of the manager's variables but `NOTIFY_SOCKET`; a restart and a crash
/// start the same unit with the descriptor its store kept, as the process's descriptor 3, with the
/// null device as its input, `LISTEN_PID` its own pid, `LISTEN_FDS=1` and `LISTEN_FDNAMES=fuse`;
/// a hand-over starts the other unit while the live one runs and waits for the live one to end
/// by itself with status 0, and says so when it ends with another; a force stops each running
/// unit, drops the stores (the starts after it have no descriptor) and starts both units at once,
/// or only the live one; a hand-over to a unit that runs is refused; a start that does not come up
/// is named, and the switch fails when none does; and a stop ends every unit that runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rig_switches_two_units_as_the_hosts_do() {
    let (dir, _) = scratch("switch-units");
    let kept = dir.path().join("kept.txt");
    std::fs::write(&kept, b"kept").unwrap();
    let mut live = Live::start(setup(dir.path()), stand_in()).await.unwrap();
    let file = std::fs::read_to_string(dir.path().join("node.toml")).unwrap();
    let handoff = format!(
        "handoff_socket  = \"{}\"",
        dir.path().join("handoff.sock").display()
    );
    assert!(file.contains(&handoff), "{file}");
    assert!(!file.contains("127.0.0.1:0\""), "{file}");
    assert_eq!(live.running(), ['a']);
    let first = &starts(dir.path(), 'a')[0];
    assert_eq!(word(first, "listen_pid"), "none");
    assert_eq!(word(first, "fds"), "none");
    assert_eq!(word(first, "fd0"), "/dev/null");

    // The node stores its descriptor; a restart and a crash start it with that descriptor.
    store(
        dir.path(),
        'a',
        &OwnedFd::from(std::fs::File::open(&kept).unwrap()),
    );
    for (how, n) in [(Switch::Restart, 1), (Switch::Crash, 2)] {
        let said = live.switch(how).await.unwrap();
        assert_eq!(said, "tierstore-a started with 1 stored descriptor(s)");
        let start = &starts(dir.path(), 'a')[n];
        assert_eq!(word(start, "listen_pid"), word(start, "pid"));
        assert_eq!(word(start, "fds"), "1");
        assert_eq!(word(start, "names"), "fuse");
        assert_eq!(word(start, "fd0"), "/dev/null");
        // The descriptor is the kept file; a sandbox may show its directory under another root.
        let tail = kept.strip_prefix(dir.path().parent().unwrap()).unwrap();
        assert!(Path::new(word(start, "fd3")).ends_with(tail), "{start:?}");
        assert_eq!(live.running(), ['a']);
    }

    // A hand-over: b is started, a ends by itself when the test lets it.
    let exit_a = dir.path().join("exit-a");
    let b_log = dir.path().join("logs/tierstore-b.out");
    let (said, ()) = tokio::join!(live.switch(Switch::HandOver), async {
        while !std::fs::read_to_string(&b_log).is_ok_and(|text| text.contains("unit=b")) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&exit_a, b"").unwrap();
    });
    assert_eq!(
        said.unwrap(),
        "tierstore-b started; tierstore-a exited 0 by itself"
    );
    assert_eq!(word(&starts(dir.path(), 'b')[0], "fds"), "none");
    assert_eq!(live.running(), ['b']);
    assert!(live.alive());
    // The stand-in binds no provider socket: nothing takes a connection at its path.
    assert!(!live.socket_listens());
    std::fs::remove_file(&exit_a).unwrap();

    // A force stops b, drops both stores, and starts both units with no descriptor.
    store(
        dir.path(),
        'b',
        &OwnedFd::from(std::fs::File::open(&kept).unwrap()),
    );
    let said = live.switch(Switch::Force).await.unwrap();
    assert_eq!(said, "tierstore-a started; tierstore-b started");
    assert_eq!(live.running(), ['a', 'b']);
    assert_eq!(word(&starts(dir.path(), 'a')[3], "fds"), "none");
    assert_eq!(word(&starts(dir.path(), 'b')[1], "fds"), "none");
    let refused = live.switch(Switch::HandOver).await.unwrap_err();
    assert_eq!(refused, "tierstore-a runs already");

    // A force that starts the live unit alone: both stopped, one started.
    let said = live.switch(Switch::ForceOne).await.unwrap();
    assert_eq!(said, "tierstore-b started");
    assert_eq!(live.running(), ['b']);

    // A live unit that exits with another status than 0 fails the hand-over, naming it.
    let fail_b = dir.path().join("fail-b");
    let before = starts(dir.path(), 'a').len();
    let (refused, ()) = tokio::join!(live.switch(Switch::HandOver), async {
        while starts(dir.path(), 'a').len() == before {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&fail_b, b"").unwrap();
    });
    assert_eq!(
        refused.unwrap_err(),
        "tierstore-b ended exit status: 3 after the hand-over"
    );
    std::fs::remove_file(&fail_b).unwrap();
    assert_eq!(live.running(), ['a']);

    // A start that does not come up is named; the other one is kept.
    std::fs::write(dir.path().join("abort-b"), b"").unwrap();
    let said = live.switch(Switch::Force).await.unwrap();
    assert!(
        said.starts_with("tierstore-a started; tierstore-b ended before it printed its start line (exit status: 1)"),
        "{said}"
    );
    assert_eq!(live.running(), ['a']);

    // None comes up: the switch fails naming both, and the rig has no node.
    std::fs::write(dir.path().join("abort-a"), b"").unwrap();
    let refused = live.switch(Switch::Force).await.unwrap_err();
    assert!(
        refused.starts_with("tierstore-a ended before it printed its start line")
            && refused.contains("; tierstore-b ended before it printed its start line"),
        "{refused}"
    );
    assert!(live.running().is_empty());
    assert!(!live.alive());
    let refused = live.switch(Switch::Restart).await.unwrap_err();
    assert_eq!(refused, "the live instance is not running");

    // A rig with no node cannot restart one, and stops with nothing to end.
    assert_eq!(live.restart().await.unwrap_err(), "the node is not running");
    live.stop().await.unwrap();
}

/// Asserts that a stop ends every unit that runs, and that one that ended by itself earlier is not
/// signalled: a force starts both units, one ends with status 0 of its own, and the stop is clean.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_every_unit_that_runs() {
    let (dir, _) = scratch("switch-stop");
    let mut live = Live::start(setup(dir.path()), stand_in()).await.unwrap();
    live.switch(Switch::Force).await.unwrap();
    assert_eq!(live.running(), ['a', 'b']);
    live.stop().await.unwrap();

    let (dir, _) = scratch("switch-stop-gone");
    let mut live = Live::start(setup(dir.path()), stand_in()).await.unwrap();
    live.switch(Switch::Force).await.unwrap();
    std::fs::write(dir.path().join("exit-b"), b"").unwrap();
    while live.running() != ['a'] {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    live.stop().await.unwrap();
}

/// Asserts that after a force that started both units, the one that runs on when the other ends
/// by itself (as a node that took the mount over from it) is the live one: the node is alive, and
/// the force of the live unit after it starts that one. Catches a rig that keeps the unit that
/// ended as the live one, and fails the next switch with "the live instance is not running".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_force_the_unit_that_runs_on_is_the_live_one() {
    let (dir, _) = scratch("switch-force-live");
    let mut live = Live::start(setup(dir.path()), stand_in()).await.unwrap();
    live.switch(Switch::Force).await.unwrap();
    assert_eq!(live.running(), ['a', 'b']);
    std::fs::write(dir.path().join("exit-a"), b"").unwrap();
    while live.running() != ['b'] {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    std::fs::remove_file(dir.path().join("exit-a")).unwrap();
    assert!(live.alive());
    let said = live.switch(Switch::ForceOne).await.unwrap();
    assert_eq!(said, "tierstore-b started");
    assert_eq!(live.running(), ['b']);
    live.stop().await.unwrap();
}

/// Asserts that a rig whose notify socket cannot be bound (a file is there) does not start, naming
/// the socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rig_whose_notify_socket_cannot_be_bound_does_not_start() {
    let (dir, _) = scratch("switch-notify");
    std::fs::write(dir.path().join("notify-a.sock"), b"in the way").unwrap();
    let refused = Live::start(setup(dir.path()), stand_in())
        .await
        .err()
        .unwrap();
    assert!(
        refused.starts_with(&format!(
            "the notify socket {}: ",
            dir.path().join("notify-a.sock").display()
        )),
        "{refused}"
    );
}

/// Asserts that a hand-over whose live unit does not exit by itself within the rig's wait fails
/// naming it, and that the unit is still the rig's to stop. Catches a rig that waits for ever on an
/// old instance that never ends, or calls such a hand-over a success.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hand_over_whose_live_unit_does_not_exit_fails_naming_it() {
    let (dir, _) = scratch("switch-no-exit");
    let mut setup = setup(dir.path());
    setup.handover_wait = Duration::ZERO;
    let mut live = Live::start(setup, stand_in()).await.unwrap();
    let refused = live.switch(Switch::HandOver).await.unwrap_err();
    assert_eq!(refused, "tierstore-a did not exit by itself within 0ns");
    std::fs::write(dir.path().join("exit-a"), b"").unwrap();
    std::fs::write(dir.path().join("exit-b"), b"").unwrap();
    live.stop().await.unwrap();
}

/// Asserts that a rig of two binaries runs unit `a` by the first and unit `b` by the second at
/// every start, whatever the way: the first start is `a` by `from`; a hand-over starts `b` by `to`;
/// a restart of `b` starts it by `to` again, with its stored descriptor; a force starts `a` by
/// `from` and `b` by `to` at once; a force of the live unit alone starts `b` by `to`. Catches a rig
/// that runs both units by one binary, or swaps them, when a switch is between two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_unit_of_a_two_binary_rig_runs_its_own_binary() {
    let (dir, _) = scratch("switch-two");
    let kept = dir.path().join("kept.txt");
    std::fs::write(&kept, b"kept").unwrap();
    let mut live = Live::start_two(setup(dir.path()), stand_in_for("from"), stand_in_for("to"))
        .await
        .unwrap();
    assert_eq!(live.running(), ['a']);
    assert_eq!(word(&starts(dir.path(), 'a')[0], "bin"), "from");

    let exit_a = dir.path().join("exit-a");
    let b_log = dir.path().join("logs/tierstore-b.out");
    let (said, ()) = tokio::join!(live.switch(Switch::HandOver), async {
        while !std::fs::read_to_string(&b_log).is_ok_and(|text| text.contains("unit=b")) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&exit_a, b"").unwrap();
    });
    assert_eq!(
        said.unwrap(),
        "tierstore-b started; tierstore-a exited 0 by itself"
    );
    assert_eq!(live.running(), ['b']);
    assert_eq!(word(&starts(dir.path(), 'b')[0], "bin"), "to");
    std::fs::remove_file(&exit_a).unwrap();

    store(
        dir.path(),
        'b',
        &OwnedFd::from(std::fs::File::open(&kept).unwrap()),
    );
    let said = live.switch(Switch::Restart).await.unwrap();
    assert_eq!(said, "tierstore-b started with 1 stored descriptor(s)");
    let restarted = &starts(dir.path(), 'b')[1];
    assert_eq!(word(restarted, "bin"), "to");
    assert_eq!(word(restarted, "fds"), "1");

    let said = live.switch(Switch::Force).await.unwrap();
    assert_eq!(said, "tierstore-a started; tierstore-b started");
    assert_eq!(live.running(), ['a', 'b']);
    assert_eq!(word(&starts(dir.path(), 'a')[1], "bin"), "from");
    assert_eq!(word(&starts(dir.path(), 'b')[2], "bin"), "to");

    let said = live.switch(Switch::ForceOne).await.unwrap();
    assert_eq!(said, "tierstore-b started");
    assert_eq!(live.running(), ['b']);
    assert_eq!(word(&starts(dir.path(), 'b')[3], "bin"), "to");
    live.stop().await.unwrap();
}
