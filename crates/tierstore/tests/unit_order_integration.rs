//! The order systemd gives a unit started after an instance of `packaging/tierstore@.service` (the
//! job agent of a build node is one): the instance's start is done once the process serves its
//! mount, so a unit ordered `After=` it starts only when the mount root and its put directory are
//! there; and a hand-over from one instance to the other neither stops nor starts that unit again.
//!
//! The instances are transient units of real systemd with the `[Service]` options of the packaged
//! template, its type and readiness among them, but for [`LEFT_OUT`]; their process is this
//! commit's binary on the file of a cache node with an `fs` interface (and `put` enabled) and an S3
//! interface, both in a scratch directory. The dependent is a transient oneshot ordered `After=`
//! the instances, whose one command checks for the put directory in the mount, as the job agent's
//! start check checks its mount root, and writes what it found to a file the test reads. A start
//! is held before it makes the mount by the test holding the start's turn (the lock beside the
//! hand-over socket a start takes before it opens anything), so the order is read from systemd's
//! state while the instance is starting, not raced against a clock.
//!
//! An integration target of real OS adapters (systemd, `/dev/fuse`, a FUSE mount, which need root),
//! so it is ignored in a plain run. CI's `test` job runs it as root on its hosted runner, with the
//! mount verb's test (`.github/workflows/ci.yml`: `--run-ignored only` of the two binaries, with
//! sudo as Cargo's runner of test binaries). By hand: `cargo test -p tierstore --test
//! unit_order_integration --config "target.'cfg(unix)'.runner = 'sudo'" -- --ignored`. Run
//! without root, systemd or `/dev/fuse` it fails and says which, since a run that asks for it is a
//! run that needs its answer.
//!
//! Everything it makes is in a scratch directory and transient units of its own names, stopped
//! (and the mount detached) at the end. No assertion is about time: a wait is for a state of
//! systemd's or for an event (a `systemctl` that returns once a start is done, a process's end on
//! its pidfd), and [`POLLS`] and [`DEADLINE`] only bound a wait that a hung program never ends.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::fs::File;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags};
use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::Lent;

/// The packaged template whose service options the instances run with.
const TEMPLATE: &str = "../../packaging/tierstore@.service";

/// The options of [`TEMPLATE`] the transient units do not take: the commands (the test runs this
/// commit's binary itself, on its own file), the account (root runs it, as it runs the test, so that
/// it can read the scratch directory and mount), the runtime and state directories under `/run` and
/// `/var/lib` (the test's paths are in its scratch directory), and the restarts (a start that fails
/// is the test's failure, not a start again).
const LEFT_OUT: [&str; 12] = [
    "ExecStart",
    "ExecStartPre",
    "Restart",
    "RestartMaxDelaySec",
    "RestartPreventExitStatus",
    "RestartSec",
    "RestartSteps",
    "RuntimeDirectory",
    "RuntimeDirectoryPreserve",
    "StateDirectory",
    "StateDirectoryMode",
    "User",
];

const SYSTEMCTL: &str = "/usr/bin/systemctl";

/// The most looks at systemd's state a wait takes, [`POLL`] apart: only a hung start reaches it,
/// and the test then fails.
const POLLS: usize = 1200;

/// The space between two looks at systemd's state.
const POLL: Duration = Duration::from_millis(50);

/// The bound on a wait for a process's end: five minutes, which only a hung drain reaches. It fails
/// the test; it measures nothing.
const DEADLINE: Timespec = Timespec {
    tv_sec: 300,
    tv_nsec: 0,
};

/// Why this machine cannot run the test, if it cannot.
fn missing() -> Option<&'static str> {
    if !Path::new("/run/systemd/system").is_dir() {
        return Some("systemd is not the service manager here");
    }
    if !Path::new("/dev/fuse").exists() {
        return Some("there is no /dev/fuse");
    }
    (!rustix::process::geteuid().is_root()).then_some("transient units and a FUSE mount need root")
}

/// Runs `program` with `args` to its end.
fn ran(program: &str, args: &[&str]) -> Output {
    Command::new(program).args(args).output().unwrap()
}

/// What `systemctl show --property <property> --value <unit>` printed, trimmed.
fn property(unit: &str, property: &str) -> String {
    let out = ran(
        SYSTEMCTL,
        &["show", "--property", property, "--value", unit],
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The jobs systemd has queued for `unit`, one line each.
fn jobs_of(unit: &str) -> String {
    let out = ran(SYSTEMCTL, &["list-jobs", "--no-legend", "--plain", unit]);
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// What `unit` and its process said, for a failure's message.
fn journal(unit: &str) -> String {
    let out = ran("/usr/bin/journalctl", &["--unit", unit, "--no-pager"]);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The `[Service]` options of the packaged [`TEMPLATE`], one `key=value` each, continuation lines
/// joined, but those of [`LEFT_OUT`].
fn service_options() -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(TEMPLATE);
    let text = std::fs::read_to_string(path).unwrap();
    let joined = text.replace("\\\n", " ");
    let service = joined
        .split("[Service]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("a [Service] section");
    service
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter(|line| {
            let key = line.split('=').next().unwrap_or_default();
            !LEFT_OUT.contains(&key)
        })
        .map(str::to_owned)
        .collect()
}

/// The files and names of one test: the node's file, its mount point, the turn file of its starts,
/// the file the dependent writes what it found to, and the names of the transient units.
struct Node {
    dir: TestDir,
    file: PathBuf,
    mountpoint: PathBuf,
    turn: PathBuf,
    found: PathBuf,
    units: Vec<String>,
}

impl Node {
    /// The file of a cache node in a scratch directory of its own: an `fs` interface with `put`
    /// enabled, an S3 interface at `front`, the hand-over socket beside the file, a cache and a
    /// cold tier in memory.
    fn new(name: &str, front: &Lent) -> Node {
        let temp = std::env::temp_dir();
        let (dir, _) = TestDir::for_socket(&[temp.as_path()], name, "handoff.sock.start");
        let root = dir.path().to_path_buf();
        for made in ["cache", "stage"] {
            std::fs::create_dir_all(root.join(made)).unwrap();
        }
        let key = root.join("access.key");
        std::fs::write(&key, "AKIDORDER\norder-secret-of-the-test\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mountpoint = root.join("fs");
        let text = format!(
            r#"[[interface]]
type = "fs"
[interface.params]
mountpoint   = "{mountpoint}"
runtime_dir  = "{root}/fsrun"
client_group = "0"
owner        = "0:0"
[interface.params.put]
enabled   = true
prefixes  = ["out/"]
stage_dir = "{root}/stage"

[[interface]]
type   = "s3"
params = {{ addresses = ["{front}"] }}

[server]
proxy_id        = "order-integration"
bucket          = "cas"
access_key_file = "{key}"
handoff_socket  = "{root}/handoff.sock"

[local_cache]
path       = "{root}/cache"
budget     = "64MiB"
free_floor = 0

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#,
            mountpoint = mountpoint.display(),
            root = root.display(),
            front = front.addr(),
            key = key.display(),
        );
        let file = root.join("node.toml");
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        Node {
            turn: root.join("handoff.sock.start"),
            found: root.join("found"),
            file,
            mountpoint,
            dir,
            units: Vec::new(),
        }
    }

    /// The put directory of the mount: there only while an instance serves the mount.
    fn put_dir(&self) -> PathBuf {
        self.mountpoint.join("put")
    }

    /// What the dependent found, one line each time its command ran.
    fn found(&self) -> String {
        std::fs::read_to_string(&self.found).unwrap_or_default()
    }

    /// Runs `systemd-run` for the unit `unit` with `options` and `command`; with `block`, it
    /// returns once the unit's start is done (or failed), and asserts it was done.
    fn run(&mut self, unit: &str, block: bool, options: &[String], command: &[String]) {
        self.units.push(unit.to_owned());
        let mut args = vec!["--unit".to_owned(), unit.to_owned(), "--quiet".to_owned()];
        if !block {
            args.push("--no-block".to_owned());
        }
        for option in options {
            args.extend(["-p".to_owned(), option.clone()]);
        }
        args.extend(command.iter().cloned());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = ran("/usr/bin/systemd-run", &args);
        assert!(
            out.status.success(),
            "systemd-run {unit}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            journal(unit)
        );
    }

    /// Starts an instance of the template as the unit `unit`, whose process is this commit's
    /// binary on the node's file, from the scratch directory (where an instrumented binary leaves
    /// its profile).
    fn instance(&mut self, unit: &str, block: bool) {
        let mut options = vec![format!("WorkingDirectory={}", self.dir.path().display())];
        options.extend(service_options());
        let command = [
            env!("CARGO_BIN_EXE_tierstore").to_owned(),
            "--config".to_owned(),
            self.file.display().to_string(),
            "--drain-lb-wait".to_owned(),
            "50ms".to_owned(),
        ];
        self.run(unit, block, &options, &command);
    }

    /// Starts the dependent as the unit `unit`, ordered `After=` each of `after`: a oneshot that
    /// stays active once its command has run, which writes `found` when the put directory is in
    /// the mount, and else `missing` and fails.
    fn dependent(&mut self, unit: &str, after: &[&str], block: bool) {
        let mut options = vec!["Type=oneshot".to_owned(), "RemainAfterExit=yes".to_owned()];
        options.extend(after.iter().map(|name| format!("After={name}")));
        let check = format!(
            "if test -d {put}; then echo found >> {found}; else echo missing >> {found}; exit 2; fi",
            put = self.put_dir().display(),
            found = self.found.display(),
        );
        let command = ["/bin/sh".to_owned(), "-c".to_owned(), check];
        self.run(unit, block, &options, &command);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        for unit in self.units.iter().rev() {
            let _ = ran(SYSTEMCTL, &["stop", unit]);
            let _ = ran(SYSTEMCTL, &["reset-failed", unit]);
        }
        let mountpoint = self.mountpoint.display().to_string();
        let _ = ran("/usr/bin/umount", &["-l", &mountpoint]);
    }
}

/// The names of the transient units of the test `tag`, unique to this process, with their suffix
/// (`systemctl list-jobs` matches a name as a pattern, which a name without it does not match).
fn unit_names(tag: &str) -> (String, String, String) {
    let pid = std::process::id();
    (
        format!("ts-order-{tag}-{pid}-a.service"),
        format!("ts-order-{tag}-{pid}-b.service"),
        format!("ts-order-{tag}-{pid}-dependent.service"),
    )
}

/// What a look at systemd found while the instance's start was held.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    /// The dependent's command ran.
    Ran,
    /// The instance is starting, with its process running, and the dependent's start waits.
    Waiting,
}

/// Asserts that a unit ordered `After=` an instance whose start is held before it makes its mount
/// does not start: the instance stays `activating` with its process running, the dependent's start
/// job stays queued and its command does not run; and that once the start goes on, the
/// dependent's command runs once and finds the put directory in the mount, with the instance
/// active. Catches a template whose start is done when the process runs (`Type=simple`), with
/// which the dependent runs at once and finds no mount, and a process that says `READY=1` before
/// its mount is served.
#[test]
#[ignore = "real OS adapters (systemd, /dev/fuse, root): CI's test job runs it as root"]
fn a_unit_ordered_after_an_instance_starts_once_the_instance_serves_its_mount() {
    if let Some(why) = missing() {
        panic!("this test needs systemd, /dev/fuse and root: {why}");
    }
    let front = Lent::new();
    let mut node = Node::new("ts-order-held", &front);
    let (instance, _, dependent) = unit_names("held");

    // The start's turn, held as a start that is still opening its cache holds it.
    let held = File::create(&node.turn).unwrap();
    held.lock().unwrap();
    node.instance(&instance, false);
    node.dependent(&dependent, &[instance.as_str()], false);

    let mut seen = None;
    for _ in 0..POLLS {
        if !node.found().is_empty() {
            seen = Some(Seen::Ran);
            break;
        }
        let starting = property(&instance, "ActiveState") == "activating"
            && property(&instance, "MainPID") != "0";
        if starting && !jobs_of(&dependent).is_empty() {
            seen = Some(Seen::Waiting);
            break;
        }
        std::thread::sleep(POLL);
    }
    assert_eq!(
        seen,
        Some(Seen::Waiting),
        "the dependent did not wait for the instance's mount; it found {:?}; the instance is {} \
         with jobs {:?}\n{}",
        node.found(),
        property(&instance, "ActiveState"),
        jobs_of(&instance),
        journal(&instance)
    );
    assert!(
        !node.put_dir().exists(),
        "a start that waits for its turn has no mount"
    );

    drop(held);
    // Joins the dependent's queued start and returns once it is done: after the instance's.
    let started = ran(SYSTEMCTL, &["start", &dependent]);
    assert!(
        started.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&started.stderr),
        journal(&instance)
    );
    assert_eq!(node.found(), "found\n");
    assert_eq!(property(&instance, "ActiveState"), "active");
    assert!(node.put_dir().is_dir());
}

/// Waits for the process `pid` to end, at most [`DEADLINE`].
fn ended(pid: u32) {
    let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    let process = match rustix::process::pidfd_open(pid, PidfdFlags::empty()) {
        Ok(process) => process,
        // Ended already.
        Err(Errno::SRCH) => return,
        Err(fault) => panic!("pidfd_open of {pid:?}: {fault}"),
    };
    let mut fds = [PollFd::new(&process, PollFlags::IN)];
    loop {
        match rustix::event::poll(&mut fds, Some(&DEADLINE)) {
            Ok(0) => panic!("the process {pid:?} did not end"),
            Ok(_) => return,
            Err(Errno::INTR) => {}
            Err(fault) => panic!("the wait for {pid:?} failed: {fault}"),
        }
    }
}

/// Asserts that a hand-over from the instance that serves to the other neither stops nor starts a
/// unit ordered `After=` both: the dependent started once the first instance served its mount; the
/// second instance's start is done once it has taken the mount over; the first then ends, by
/// itself, and not as a failure; and the dependent is still active with the same invocation and
/// the same moment of becoming active, its command run once, with the put directory in the mount
/// all along. Catches a dependent bound to an instance's life, which the end of the old instance
/// stops, and an instance whose end after a hand-over is a failure.
#[test]
#[ignore = "real OS adapters (systemd, /dev/fuse, root): CI's test job runs it as root"]
fn a_hand_over_neither_stops_nor_starts_a_unit_ordered_after_both_instances() {
    if let Some(why) = missing() {
        panic!("this test needs systemd, /dev/fuse and root: {why}");
    }
    let front = Lent::new();
    let mut node = Node::new("ts-order-hand", &front);
    let (first, second, dependent) = unit_names("hand");

    node.instance(&first, true);
    assert!(node.put_dir().is_dir(), "{}", journal(&first));
    node.dependent(&dependent, &[first.as_str(), second.as_str()], true);
    assert_eq!(node.found(), "found\n");
    let invocation = property(&dependent, "InvocationID");
    let entered = property(&dependent, "ActiveEnterTimestampMonotonic");
    let old: u32 = property(&first, "MainPID").parse().unwrap();

    // Returns once the second instance said READY=1: it has taken the sockets and the mount.
    node.instance(&second, true);
    assert_eq!(property(&second, "ActiveState"), "active");
    ended(old);
    let failed = ran(SYSTEMCTL, &["is-failed", &first]);
    assert!(
        !failed.status.success(),
        "the instance that handed over ended as a failure\n{}",
        journal(&first)
    );

    assert_eq!(property(&dependent, "ActiveState"), "active");
    assert_eq!(property(&dependent, "InvocationID"), invocation);
    assert_eq!(
        property(&dependent, "ActiveEnterTimestampMonotonic"),
        entered
    );
    assert_eq!(jobs_of(&dependent), "");
    assert_eq!(node.found(), "found\n");
    assert!(node.put_dir().is_dir(), "{}", journal(&second));
}
