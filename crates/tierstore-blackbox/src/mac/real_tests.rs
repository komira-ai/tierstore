//! The real Mac's parts that are no Mac's: programs, files, the loopback upstream, HTTP, the
//! provider's socket, the tree read and the clock, on whatever system the tests run on.

use std::os::unix::fs::PermissionsExt as _;

use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::dead_addr;

use super::*;
use crate::provider::{Code, source};

fn mac() -> RealMac {
    RealMac::start().unwrap()
}

/// Asserts that a program's status, output and errors are what it gave, that a signal's end has
/// no status, and that a program that cannot be started is named.
#[test]
fn a_program_says_its_status_output_and_errors() {
    let mut mac = mac();
    let ran = mac
        .run("/bin/sh", &["-c", "echo out; echo err >&2; exit 3"])
        .unwrap();
    assert_eq!(
        ran,
        Ran {
            code: Some(3),
            stdout: "out\n".to_owned(),
            stderr: "err\n".to_owned(),
        }
    );
    assert!(!ran.ok());
    assert!(mac.run("/bin/sh", &["-c", "exit 0"]).unwrap().ok());
    assert_eq!(
        mac.run("/bin/sh", &["-c", "kill -9 $$"]).unwrap().code,
        None
    );
    let said = mac.run("/no/such/program", &[]).unwrap_err();
    assert!(
        said.starts_with("/no/such/program could not be started: "),
        "{said}"
    );
}

/// Asserts that a file is written with its parents and its mode, that a file written again gets
/// the new bytes and the new mode, and that a file below a file, a directory and the empty path are refused naming the path.
#[test]
fn a_file_is_written_with_its_mode() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-write");
    let mut mac = mac();
    let path = dir.path().join("a/b/key");
    mac.write(&path, b"one", 0o600).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"one");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    mac.write(&path, b"two", 0o640).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"two");
    assert_eq!(mode(&path), 0o640);
    let below = path.join("x");
    let said = mac.write(&below, b"", 0o600).unwrap_err();
    assert!(
        said.starts_with(&format!("{}: ", below.display())),
        "{said}"
    );
    // A path with no parent (the empty path) makes no directory and cannot be opened.
    let said = mac.write(Path::new(""), b"", 0o600).unwrap_err();
    assert!(said.starts_with(": "), "{said}");
    let said = mac.write(dir.path(), b"", 0o600).unwrap_err();
    assert!(
        said.starts_with(&format!("{}: ", dir.path().display())),
        "{said}"
    );
}

/// Asserts that a directory is made with its parents, that one already there is taken, and that
/// one below a file is refused naming it; whether a path is a directory; and a path resolved
/// through a link or left as it is when it is not there.
#[test]
fn a_directory_is_made_and_a_path_resolved() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-dir");
    let mut mac = mac();
    let made = dir.path().join("a/b/c");
    mac.make_dir(&made).unwrap();
    mac.make_dir(&made).unwrap();
    assert!(mac.is_dir(&made));
    std::fs::write(dir.path().join("file"), b"").unwrap();
    assert!(!mac.is_dir(&dir.path().join("file")));
    let below = dir.path().join("file/x");
    assert!(
        mac.make_dir(&below)
            .unwrap_err()
            .starts_with(&format!("{}: ", below.display()))
    );
    let none = dir.path().join("none");
    std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).unwrap();
    let real = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(mac.resolve(&dir.path().join("link")), real);
    assert_eq!(mac.resolve(&none), none);
}

/// Asserts that the upstream is a loopback address with no scheme, that a PUT into it is read
/// back by a GET, that an upstream that refuses the PUT is named with its status, and that an
/// address where nothing answers fails the GET.
#[test]
fn the_upstream_takes_the_trees_objects() {
    let mut mac = mac();
    let upstream = mac.upstream();
    assert!(upstream.starts_with("127.0.0.1:"), "{upstream}");
    mac.put("build-cas", "cas/k", b"bytes").unwrap();
    assert_eq!(
        mac.get(&upstream, "/build-cas/cas/k").unwrap(),
        (200, "bytes".to_owned())
    );
    mac.upstream.require_credentials("id", "secret");
    let said = mac.put("build-cas", "cas/j", b"bytes").unwrap_err();
    assert!(
        said.starts_with("PUT /build-cas/cas/j to the upstream answered 4"),
        "{said}"
    );
    let dead = dead_addr().to_string();
    assert!(mac.get(&dead, "/readyz").is_err());
}

/// Asserts that a socket where nothing listens is "not now" for each of the three calls, as the
/// agent takes no answer, on a client made again for another socket.
#[test]
fn a_provider_that_does_not_answer_is_asked_again() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-prov");
    let mut mac = mac();
    let one = source("tierstore-mac-check", "js.x", 0);
    for socket in [dir.path().join("a.sock"), dir.path().join("b.sock")] {
        assert!(matches!(
            mac.prepare(&socket, &one, "cas/l/x"),
            Err(Asked::Again(_))
        ));
        assert!(matches!(mac.mount(&socket, &one), Err(Asked::Again(_))));
        assert!(matches!(mac.release(&socket, &one), Err(Asked::Again(_))));
    }
}

/// Asserts that a refusal that fails a job's start is refused and any other is "not now", with
/// the refusal's words.
#[test]
fn a_refusal_is_taken_as_the_agent_takes_it() {
    let refusal = |code| Refusal {
        code,
        message: "why".to_owned(),
    };
    assert_eq!(
        asked(&refusal(Code::FailedPrecondition)),
        Asked::Refused("FailedPrecondition: why".to_owned())
    );
    assert_eq!(
        asked(&refusal(Code::InvalidArgument)),
        Asked::Refused("InvalidArgument: why".to_owned())
    );
    assert_eq!(
        asked(&refusal(Code::Unavailable)),
        Asked::Again("Unavailable: why".to_owned())
    );
    assert_eq!(Asked::Again("x".to_owned()).to_string(), "not now (x)");
    assert_eq!(Asked::Refused("x".to_owned()).to_string(), "refused (x)");
}

/// Asserts that a tree laid out at a directory is listed and read as the tree, and that a
/// directory that is not the tree is named with what is wrong.
#[test]
fn a_tree_is_listed_and_read() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-tree");
    let mut mac = mac();
    let tree = Tree::new("mac-check", 4, 64).unwrap();
    tree.lay_out(dir.path());
    assert_eq!(mac.read_tree(&tree, dir.path()), Ok(()));
    std::fs::write(dir.path().join("d0000/f0000001"), [0u8; 64]).unwrap();
    assert_eq!(
        mac.read_tree(&tree, dir.path()).unwrap_err(),
        format!(
            "the tree at {}: d0000/f0000001: 64 bytes that are not the tree's 64",
            dir.path().display()
        )
    );
}

/// Asserts that readers read every tree they were given, again and again, every pass whole and
/// counted per reader, until they are stopped, which gives what they read and leaves none; that
/// a reader of a directory that is not its tree fails every pass, naming the first failure; that
/// readers started again stop the ones before; that a check that ends with readers reading stops
/// them; and that the upstream made slow, and fast again, still takes the trees' objects.
#[test]
fn readers_read_the_trees_until_they_are_stopped() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-readers");
    let mut mac = mac();
    let (one, two) = (
        Tree::new("mac-check-a", 4, 64).unwrap(),
        Tree::new("mac-check-b", 3, 64).unwrap(),
    );
    let (at_one, at_two) = (dir.path().join("a"), dir.path().join("b"));
    one.lay_out(&at_one);
    two.lay_out(&at_two);
    assert_eq!(mac.reads(), Reads::default());
    assert_eq!(mac.stop_readers(), Reads::default());

    let trees = [(one.clone(), at_one.clone()), (two, at_two)];
    mac.start_readers(&trees, 3);
    let none = Reads::default();
    // Waited for by the passes the readers count, never by a time.
    while !mac.reads().again_since(&none, 2) {
        std::thread::yield_now();
    }
    let reads = mac.stop_readers();
    assert!(reads.again_since(&none, 2), "{reads:?}");
    assert_eq!(reads.passes.len(), 3);
    assert_eq!(reads.passes, reads.clean);
    assert_eq!((reads.failed, reads.first_failure), (0, None));
    assert_eq!(mac.reads(), Reads::default());

    let missing = dir.path().join("missing");
    mac.start_readers(&[(one.clone(), missing.clone())], 2);
    while mac.reads().failed < 4 {
        std::thread::yield_now();
    }
    let failing = mac.reads();
    assert_eq!(failing.clean, [0, 0]);
    let first = failing.first_failure.unwrap();
    assert!(
        first.starts_with(&format!("the tree at {}: ", missing.display())),
        "{first}"
    );
    // Started again: the readers before are stopped, and the new ones count from nothing.
    mac.start_readers(&[(one, at_one)], 1);
    let fresh = mac.reads();
    assert_eq!(fresh.failed, 0);
    assert_eq!(fresh.passes.len(), 1);

    mac.slow_upstream(Duration::from_millis(1));
    mac.put("build-cas", "cas/slow", b"bytes").unwrap();
    mac.slow_upstream(Duration::ZERO);
    mac.put("build-cas", "cas/fast", b"bytes").unwrap();
    // The check ends with the reader reading: it is stopped.
    drop(mac);
}

/// Asserts that the ids are the process's effective user and group, and that the clock moves
/// forward and a pause of nothing returns.
#[test]
fn the_ids_and_the_clock_are_the_processes() {
    let mut mac = mac();
    assert_eq!(
        mac.ids(),
        (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw()
        )
    );
    let before = mac.now();
    mac.pause(Duration::ZERO);
    assert!(mac.now() >= before);
}

/// The shell the tests' scripts are run with.
const SH: &str = "/bin/sh";

/// A shell script at `dir/name` that runs `body`, as an argument of [`SH`]: the script is read,
/// never executed itself. A file written by one test and executed while a child that another
/// test thread forked still holds it open for writing fails with "Text file busy"; read by the
/// shell, it cannot.
fn script(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("{body}\n")).unwrap();
    path.display().to_string()
}

/// A node that prints its start line, then runs until a signal: `SIGUSR2` is written to its
/// standard error and taken, `SIGTERM` ends it with status 0.
const NODE: &str = "trap 'echo usr2 >&2' USR2\ntrap 'exit 0' TERM\necho \"tierstore 0.3.230 listen=127.0.0.1:49152 mode=read-cache args=$*\"\necho second\nwhile :; do /bin/sleep 1; done";

/// Asserts that a node that prints its start line is started: its line and front, its standard
/// output copied to `tierstore.out` and its standard error to `tierstore.err` (made with their
/// directory); that a signal reaches it and is taken; that it runs until `SIGTERM`, which ends it
/// with status 0; and that a node still running when the check ends is killed.
#[test]
fn a_node_is_started_signalled_and_stopped() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-node");
    let program = script(dir.path(), "tierstore", NODE);
    let logs = dir.path().join("n/log");
    let mut mac = mac();
    assert_eq!(mac.ended(), None);
    let started = mac
        .start(
            Path::new(SH),
            &[&program, "--config", "/c.toml"],
            &logs,
            Duration::from_secs(60),
        )
        .unwrap();
    assert_eq!(
        started,
        Started {
            line: "tierstore 0.3.230 listen=127.0.0.1:49152 mode=read-cache args=--config /c.toml"
                .to_owned(),
            front: "127.0.0.1:49152".to_owned(),
            pid: mac.node.as_ref().unwrap().id(),
        }
    );
    assert_eq!(mac.ended(), None);
    mac.signal(Signal::Usr2).unwrap();
    while mac.tail(&logs.join("tierstore.err"), 1) != ["usr2"] {
        mac.pause(Duration::from_millis(10));
    }
    assert_eq!(mac.ended(), None);
    mac.signal(Signal::Term).unwrap();
    let exit = loop {
        if let Some(exit) = mac.ended() {
            break exit;
        }
        mac.pause(Duration::from_millis(10));
    };
    assert_eq!(exit, Exit::Code(0));
    assert_eq!(
        mac.tail(&logs.join("tierstore.out"), 5),
        [started.line.as_str(), "second"]
    );
    assert!(mac.signal(Signal::Term).is_err());

    let mut mac = self::mac();
    mac.start(Path::new(SH), &[&program], &logs, Duration::from_secs(60))
        .unwrap();
    let pid = mac.node.as_ref().unwrap().id();
    drop(mac);
    // Killed and reaped: no process has the id any more.
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    assert!(rustix::process::test_kill_process(pid).is_err());
}

/// Asserts that the node is started with an empty PATH, so that a node that runs a program by its
/// bare name (as 0.3.248 ran `sysctl` for the boot's identity) ends before its start line and
/// fails the check, naming the program it could not find.
#[test]
fn a_node_is_started_with_an_empty_path() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-path");
    let program = script(
        dir.path(),
        "tierstore",
        "echo \"tierstore 0.3.230 listen=127.0.0.1:49152 path=[$PATH]\"",
    );
    let logs = dir.path().join("log");
    let mut mac = mac();
    let started = mac
        .start(Path::new(SH), &[&program], &logs, Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        started.line,
        "tierstore 0.3.230 listen=127.0.0.1:49152 path=[]"
    );
    let bare = script(dir.path(), "bare", "sysctl -n kern.ostype");
    let said = mac
        .start(Path::new(SH), &[&bare], &logs, Duration::from_secs(60))
        .unwrap_err();
    assert!(
        said.starts_with(&format!("{SH} exited 127 before its start line: ")),
        "{said}"
    );
    assert!(said.contains("sysctl"), "{said}");
}

/// Asserts that a node killed by a signal is said to have ended by it, and that `SIGKILL` is
/// sent as asked.
#[test]
fn a_node_ended_by_a_signal_says_which() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-kill");
    let program = script(dir.path(), "tierstore", NODE);
    let mut mac = mac();
    mac.start(
        Path::new(SH),
        &[&program],
        dir.path(),
        Duration::from_secs(60),
    )
    .unwrap();
    mac.signal(Signal::Kill).unwrap();
    let exit = loop {
        if let Some(exit) = mac.ended() {
            break exit;
        }
        mac.pause(Duration::from_millis(10));
    };
    assert_eq!(exit, Exit::Signal(9));
}

/// Asserts that a start fails, naming why, for a program that cannot be started, one that ends
/// before its start line (with its status and the first line of its standard error), one that
/// is ended by a signal before it, one that closes its standard output and runs on (it is
/// killed), one that prints no start line within the bound (it is killed),
/// and logs that cannot be made; and that no signal can be sent with no node.
#[test]
fn a_start_that_fails_says_why() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-start");
    let logs = dir.path().join("log");
    let mut mac = mac();
    let none = dir.path().join("none");
    let said = mac
        .start(&none, &[], &logs, Duration::from_secs(60))
        .unwrap_err();
    assert!(
        said.starts_with(&format!("{} could not be started: ", none.display())),
        "{said}"
    );
    let ends = script(
        dir.path(),
        "ends",
        "echo 'tierstore: the file: unknown key' >&2\necho more >&2\nexit 2",
    );
    assert_eq!(
        mac.start(Path::new(SH), &[&ends], &logs, Duration::from_secs(60))
            .unwrap_err(),
        format!("{SH} exited 2 before its start line: tierstore: the file: unknown key")
    );
    let killed = script(dir.path(), "killed", "kill -9 $$");
    let quiet = TestDir::under(std::env::temp_dir(), "mac-check-start-quiet");
    assert_eq!(
        mac.start(
            Path::new(SH),
            &[&killed],
            quiet.path(),
            Duration::from_secs(60)
        )
        .unwrap_err(),
        format!("{SH} ended by signal 9 before its start line")
    );
    let closes = script(dir.path(), "closes", "exec >&-\nexec /bin/sleep 1000");
    assert_eq!(
        mac.start(
            Path::new(SH),
            &[&closes],
            quiet.path(),
            Duration::from_secs(60)
        )
        .unwrap_err(),
        format!("{SH} ended by signal 9 before its start line")
    );
    let silent = script(dir.path(), "silent", "exec /bin/sleep 1000");
    assert_eq!(
        mac.start(Path::new(SH), &[&silent], &logs, Duration::ZERO)
            .unwrap_err(),
        format!("{SH} printed no start line within 0s, and was killed")
    );
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    assert!(
        mac.start(Path::new(SH), &[&silent], &file, Duration::ZERO)
            .unwrap_err()
            .starts_with(&format!("{}: ", file.join("tierstore.out").display()))
    );
    assert_eq!(mac.ended(), None);
    assert_eq!(
        mac.signal(Signal::Usr2).unwrap_err(),
        "the node was not started"
    );
}

/// Asserts that the tail of a file is its last lines, all of a shorter one, and none of a file
/// that cannot be read.
#[test]
fn a_tail_is_the_last_lines() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-tail");
    let mut mac = mac();
    let path = dir.path().join("err");
    std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
    assert_eq!(mac.tail(&path, 2), ["two", "three"]);
    assert_eq!(mac.tail(&path, 20), ["one", "two", "three"]);
    assert!(mac.tail(&dir.path().join("none"), 2).is_empty());
}

/// Asserts the check's descriptor limit: raised to [`FILES`] as far as the hard limit lets it,
/// a higher soft limit (or none) kept, and the hard limit never changed.
#[test]
fn the_descriptor_limit_is_raised_as_far_as_the_hard_limit_lets_it() {
    let limit = |current, maximum| Rlimit { current, maximum };
    let both = |rlimit: Rlimit| (rlimit.current, rlimit.maximum);
    assert_eq!(both(raised(limit(Some(256), None))), (Some(FILES), None));
    assert_eq!(
        both(raised(limit(Some(256), Some(20_000)))),
        (Some(20_000), Some(20_000))
    );
    assert_eq!(
        both(raised(limit(Some(65_536), Some(1_048_576)))),
        (Some(65_536), Some(1_048_576))
    );
    assert_eq!(both(raised(limit(None, None))), (None, None));
}

/// Asserts that the connections held are open to the service, each at a descriptor numbered
/// 10240 or more, so that the check's own programs are started with numbers below it; that a
/// program still runs while they are held; and that letting them go closes them. Catches held
/// connections at the lowest free numbers, which would make every program the check starts
/// fail on macOS as the node's did.
///
/// A system that gives a process no descriptor numbered 10240 or more, whatever its limit (macOS
/// caps them at `kern.maxfilesperproc`, 10240 on a hosted runner, and `F_DUPFD` above it is
/// `EINVAL`), cannot hold them: there the test asserts that the check fails naming why, with none
/// held, and says on stderr that the holding itself was not run. The holding is run on Linux, and
/// by the check's own step on the Macs of the farm, whose limit lets the node hold more.
#[test]
fn connections_are_held_above_10240_and_let_go() {
    use std::io::Read as _;
    use std::os::fd::AsRawFd as _;
    let mut mac = mac();
    let hard = getrlimit(Resource::Nofile).maximum;
    assert!(
        hard.is_none_or(|most| most > 10_250),
        "the hard limit of descriptors, {hard:?}, leaves no room above 10240: raise it where the test runs"
    );
    let service = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = service.local_addr().unwrap().to_string();
    if let Err(refused) = rustix::io::fcntl_dupfd_cloexec(&service, HELD_FROM) {
        let failed = mac.hold_connections(&address, 3).unwrap_err();
        assert_eq!(
            failed,
            format!(
                "connection 1 of 3 to {address}: {refused} (the soft limit of the check's descriptors is {:?})",
                getrlimit(Resource::Nofile).current
            )
        );
        assert!(mac.held.is_empty());
        std::io::Write::write_all(
            &mut std::io::stderr(),
            format!(
                "skipped holding connections above 10240: this system gives no descriptor numbered {HELD_FROM} or more ({refused})\n"
            )
            .as_bytes(),
        )
        .unwrap();
        return;
    }
    mac.hold_connections(&address, 3).unwrap();
    assert_eq!(mac.held.len(), 3);
    assert!(
        mac.held.iter().all(|fd| fd.as_raw_fd() >= HELD_FROM),
        "{:?}",
        mac.held
    );
    let mut accepted: Vec<_> = (0..3).map(|_| service.accept().unwrap().0).collect();
    let ran = mac.run("/bin/echo", &["still"]).unwrap();
    assert_eq!(ran.stdout, "still\n");
    mac.let_go_connections();
    assert!(mac.held.is_empty());
    for stream in &mut accepted {
        let mut rest = Vec::new();
        assert_eq!(stream.read_to_end(&mut rest).unwrap(), 0);
    }
}

/// Asserts that the descriptors the check may hold are its soft limit as it stands after the
/// start, which raised it.
#[test]
fn the_descriptors_the_check_may_hold_are_its_soft_limit() {
    let mac = mac();
    assert_eq!(mac.descriptors(), getrlimit(Resource::Nofile).current);
}

/// Asserts that connections that cannot be made are an error naming the connection, the
/// address, why and the check's limit, with none held; and that an address that is not one is
/// named.
#[test]
fn connections_that_cannot_be_made_are_named() {
    let mut mac = mac();
    let dead = dead_addr().to_string();
    let refused = mac.hold_connections(&dead, 2).unwrap_err();
    assert!(
        refused.starts_with(&format!("connection 1 of 2 to {dead}: Connection refused")),
        "{refused}"
    );
    assert!(
        refused.ends_with(&format!(
            "(the soft limit of the check's descriptors is {:?})",
            getrlimit(Resource::Nofile).current
        )),
        "{refused}"
    );
    assert!(mac.held.is_empty());
    assert_eq!(
        mac.hold_connections("nowhere", 1).unwrap_err(),
        "the address nowhere: invalid socket address syntax"
    );
}
