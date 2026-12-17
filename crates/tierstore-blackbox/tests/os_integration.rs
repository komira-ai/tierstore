//! What the rig asks of the operating system, of this crate's `fake-s3` program as the process
//! it starts and stops: the start line, `/proc/<pid>/status`, the signals, the logs; and the
//! size of the test's own file system; the limit of open files. Its name ends in `_integration`: it reads `/proc`.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use tierstore_blackbox::os::{self, OsError, Process};
use tierstore_testkit::dir::TestDir;

/// The time a program of the tests is given for its start line, and to end after SIGTERM: bounds
/// that only a hung program reaches.
const WAIT: Duration = Duration::from_secs(60);

/// A scratch directory with room for a socket, and the socket's path.
fn scratch(name: &str) -> (TestDir, PathBuf) {
    let temp = std::env::temp_dir();
    TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        name,
        "c.sock",
    )
}

fn fake(control: &Path) -> Command {
    let mut command = Command::new(support::FAKE_S3);
    command.arg("--control").arg(control);
    command
}

/// The names in the directory of `path`, sorted, or why they cannot be read: what a failed
/// connection to a control socket is reported with.
fn listing(path: &Path) -> String {
    let dir = path.parent().unwrap_or(path);
    let names = std::fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<String>>>()
    });
    match names {
        Ok(mut names) => {
            names.sort();
            format!("{} holds {names:?}", dir.display())
        }
        Err(error) => format!("{}: {error}", dir.display()),
    }
}

/// Sends `stop` to the fake at `control`, and waits for `process` to end. A connection that
/// fails names the socket and what its directory holds.
fn stop(control: &Path, process: &mut Process) {
    let mut stream = UnixStream::connect(control).unwrap_or_else(|error| {
        panic!(
            "the control socket {}: {error}; {}",
            control.display(),
            listing(control)
        )
    });
    stream.write_all(b"stop\n").unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert_eq!(answer, "ok\n");
    while process.alive() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Asserts that a program counts as started at its start line, whose address it names; that it
/// runs with a pid and a resident memory read from /proc; that its standard output is in its log
/// as it came; and that SIGTERM ends it.
#[test]
fn a_program_starts_at_its_start_line_and_ends_at_sigterm() {
    let (dir, control) = scratch("os-start");
    let mut process = Process::start(fake(&control), "fake-s3", dir.path(), WAIT).unwrap();
    assert!(
        process.line().starts_with("fake-s3 listen=127.0.0.1:"),
        "{}",
        process.line()
    );
    assert!(
        process
            .line()
            .contains(&format!("listen={} ", process.listen()))
    );
    assert!(process.pid() > 0);
    assert!(process.alive());
    let resident = process.resident_bytes().unwrap();
    assert!(resident > 0, "{resident}");
    let out = std::fs::read_to_string(dir.path().join("fake-s3.out")).unwrap();
    assert_eq!(out, format!("{}\n", process.line()));
    let ended = process.terminate(WAIT).unwrap();
    assert_eq!(ended.signal(), Some(15));
}

/// Asserts that SIGKILL ends a program, and that a program the rig drops is killed with it.
#[test]
fn a_program_is_killed_and_none_outlives_the_rig() {
    let (dir, control) = scratch("os-kill");
    let process = Process::start(fake(&control), "fake-s3", dir.path(), WAIT).unwrap();
    assert_eq!(process.kill().unwrap().signal(), Some(9));

    std::fs::remove_file(&control).unwrap();
    let dropped = Process::start(fake(&control), "fake-s3", dir.path(), WAIT).unwrap();
    let proc = PathBuf::from(format!("/proc/{}", dropped.pid()));
    assert!(proc.exists());
    drop(dropped);
    assert!(!proc.exists());
}

/// Asserts that a program that ended has no resident memory to read and takes no SIGTERM, each
/// failure naming what was asked.
#[test]
fn a_program_that_ended_has_no_memory_and_takes_no_signal() {
    let (dir, control) = scratch("os-ended");
    let mut process = Process::start(fake(&control), "fake-s3", dir.path(), WAIT).unwrap();
    stop(&control, &mut process);
    let pid = process.pid();
    let unread = process.resident_bytes().unwrap_err().to_string();
    assert!(
        unread.starts_with(&format!("/proc/{pid}/status: ")),
        "{unread}"
    );
    let refused = process.terminate(WAIT).unwrap_err().to_string();
    assert!(refused.starts_with("SIGTERM to fake-s3: "), "{refused}");
}

/// Asserts that a program that ends before its start line is an error naming how it ended, with
/// its standard error in its log; that one that cannot be started, or whose log cannot be
/// opened, says so.
#[test]
fn a_program_that_does_not_start_says_why() {
    let (dir, _) = scratch("os-unstarted");
    let control = dir.path().join("no-such-dir").join("c.sock");
    let ended = Process::start(fake(&control), "fake-s3", dir.path(), WAIT).unwrap_err();
    assert!(matches!(&ended, OsError::Ended { .. }), "{ended}");
    let said = format!(
        "fake-s3 ended before it printed its start line (exit status: 1); see fake-s3.err: \
         fake-s3: the control socket {}: ",
        control.display()
    );
    assert!(ended.to_string().starts_with(&said), "{ended}");
    let err = std::fs::read_to_string(dir.path().join("fake-s3.err")).unwrap();
    assert!(
        err.starts_with(&format!(
            "fake-s3: the control socket {}: ",
            control.display()
        )),
        "{err}"
    );

    let missing = Command::new(dir.path().join("no-such-program"));
    let refused = Process::start(missing, "none", dir.path(), WAIT)
        .unwrap_err()
        .to_string();
    assert!(
        refused.starts_with("none could not be started: "),
        "{refused}"
    );

    let logs = dir.path().join("no-logs");
    let refused = Process::start(fake(&control), "fake-s3", &logs, WAIT)
        .unwrap_err()
        .to_string();
    assert!(
        refused.starts_with(&format!("{}: ", logs.join("fake-s3.out").display())),
        "{refused}"
    );
}

/// Asserts that a program started at an address its starter chose runs at once, with that
/// address and no start line, its standard output in its log as it comes; and that one that
/// cannot be started, or whose log cannot be opened, says so.
#[test]
fn a_program_started_at_an_address_has_it_and_no_start_line() {
    let (dir, control) = scratch("os-start-at");
    let mut process =
        Process::start_at(fake(&control), "fake-s3", dir.path(), "127.0.0.1:9").unwrap();
    assert_eq!(process.listen(), "127.0.0.1:9");
    assert_eq!(process.line(), "");
    // Nothing waited for the program: its log has its start line once it serves, and its
    // control socket is there from then on.
    let log = dir.path().join("fake-s3.out");
    let printed = || std::fs::read_to_string(&log).unwrap_or_default();
    let mut looks = 0;
    while !printed().ends_with('\n') {
        looks += 1;
        assert!(looks < 6000, "fake-s3 printed nothing: {}", printed());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        printed().starts_with("fake-s3 listen=127.0.0.1:"),
        "{}",
        printed()
    );
    stop(&control, &mut process);

    let missing = Command::new(dir.path().join("no-such-program"));
    let refused = Process::start_at(missing, "none", dir.path(), "127.0.0.1:9")
        .unwrap_err()
        .to_string();
    assert!(
        refused.starts_with("none could not be started: "),
        "{refused}"
    );

    let logs = dir.path().join("no-logs");
    let refused = Process::start_at(fake(&control), "fake-s3", &logs, "127.0.0.1:9")
        .unwrap_err()
        .to_string();
    assert!(
        refused.starts_with(&format!("{}: ", logs.join("fake-s3.out").display())),
        "{refused}"
    );
}

/// Asserts that the size of the test's file system is read, that of a path that is not there is
/// an error naming it, and that a fill that cannot make its file says so (a fill of a real disk
/// is the case `disk-full`, on a disk of its own).
#[test]
fn the_size_of_a_disk_is_read_and_a_fill_says_why_it_cannot() {
    let (dir, _) = scratch("os-disk");
    assert!(os::disk_bytes(dir.path()).unwrap() > 0);
    let missing = dir.path().join("none");
    let refused = os::disk_bytes(&missing).unwrap_err().to_string();
    assert!(
        refused.starts_with(&format!("statvfs of {}: ", missing.display())),
        "{refused}"
    );
    let ballast = missing.join("ballast");
    let refused = os::fill(&ballast).unwrap_err().to_string();
    assert!(
        refused.starts_with(&format!("filling {}: ", ballast.display())),
        "{refused}"
    );
}

/// Asserts that only a line with a `listen=` word is a start line: a program that prints other
/// lines and ends (the driver's `--help`) ended before its start line, with its status, and its
/// lines are in its log.
#[test]
fn a_line_without_an_address_is_no_start_line() {
    let (dir, _) = scratch("os-no-line");
    let mut help = Command::new(support::DRIVER);
    help.arg("--help");
    let ended = Process::start(help, "driver", dir.path(), WAIT).unwrap_err();
    assert_eq!(
        ended.to_string(),
        "driver ended before it printed its start line (exit status: 0); see driver.err"
    );
    let out = std::fs::read_to_string(dir.path().join("driver.out")).unwrap();
    assert!(out.contains("--small-disk"), "{out}");
}

/// A shell that leaves a `cat` in the background, which holds the shell's standard output open
/// until the input the test gives it is closed, prints `line` and ends with 0.
fn held(line: &str) -> Command {
    let mut shell = Command::new("/bin/sh");
    shell
        .arg("-c")
        .arg(format!("exec 3<&0; cat <&3 & echo '{line}'"));
    shell
}

/// Asserts that a program is seen to end by its exit, not by the close of its standard output: a
/// program whose output another process still holds open (a background `cat` it left, which ends
/// only when the test closes its input) and which ends after a line with no address ended before
/// its start line, with its status, its line in its log; and that one that so ends right after
/// its start line is started all the same.
#[test]
fn a_program_that_ends_while_another_holds_its_output_is_seen_to_end() {
    let (dir, _) = scratch("os-held");
    let (input, holding) = std::io::pipe().unwrap();
    let ended = Process::start_with_stdin(
        held("usage: no address here"),
        "held",
        dir.path(),
        WAIT,
        input.into(),
    )
    .unwrap_err();
    assert_eq!(
        ended.to_string(),
        "held ended before it printed its start line (exit status: 0); see held.err"
    );
    let out = std::fs::read_to_string(dir.path().join("held.out")).unwrap();
    assert_eq!(out, "usage: no address here\n");
    drop(holding);

    let (input, holding) = std::io::pipe().unwrap();
    let started = Process::start_with_stdin(
        held("listen=127.0.0.1:1 held"),
        "started",
        dir.path(),
        WAIT,
        input.into(),
    )
    .unwrap();
    assert_eq!(started.line(), "listen=127.0.0.1:1 held");
    assert_eq!(started.listen(), "127.0.0.1:1");
    drop(holding);
}

/// Asserts that a program that closes its standard output and runs on has not ended: it is killed
/// when its time is up, and named, whatever that time (the shell's own `read` waits on the input
/// the test gives it, which stays open, so it never ends by itself; no program it runs looks at the
/// closed output, as a `cat` that checks its output at start would).
#[test]
fn a_program_that_closes_its_output_and_runs_on_is_killed_at_its_time() {
    let (dir, _) = scratch("os-closed");
    let mut closed = Command::new("/bin/sh");
    closed.arg("-c").arg("exec >&-; read line");
    let (input, holding) = std::io::pipe().unwrap();
    let waited = Duration::from_millis(200);
    let refused =
        Process::start_with_stdin(closed, "closed", dir.path(), waited, input.into()).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "closed printed no start line within 200ms, and was killed; see closed.err"
    );
    drop(holding);
}

/// Asserts that a program given no time for its start line, or none to end after SIGTERM, is
/// dealt with all the same: started, or killed and named; and ended, by the SIGTERM or by the
/// SIGKILL that follows it. Which of the two comes first is the machine's, not the test's.
#[test]
fn a_program_given_no_time_is_killed_and_named() {
    let (dir, control) = scratch("os-no-time");
    match Process::start(fake(&control), "fake-s3", dir.path(), Duration::ZERO) {
        Ok(started) => drop(started),
        Err(refused) => assert_eq!(
            refused.to_string(),
            "fake-s3 printed no start line within 0ns, and was killed; see fake-s3.err"
        ),
    }
    std::fs::remove_file(&control).ok();
    let process = Process::start(fake(&control), "fake-s3", dir.path(), WAIT).unwrap();
    let ended = process.terminate(Duration::ZERO).unwrap();
    assert!([Some(9), Some(15)].contains(&ended.signal()), "{ended:?}");
}

/// Asserts that a program that does not end after SIGTERM within its grace is killed (SIGKILL)
/// and ended by it. The fake is started with SIGTERM ignored (a shell sets it so and `exec`s the
/// fake, which keeps an ignored signal ignored), so only the SIGKILL can end it.
#[test]
fn a_program_that_ignores_sigterm_is_killed() {
    let (dir, control) = scratch("os-deaf");
    let mut deaf = Command::new("sh");
    deaf.arg("-c")
        .arg("trap '' TERM; exec \"$0\" \"$@\"")
        .arg(support::FAKE_S3)
        .arg("--control")
        .arg(&control);
    let process = Process::start(deaf, "fake-s3", dir.path(), WAIT).unwrap();
    let ended = process.terminate(Duration::ZERO).unwrap();
    assert_eq!(ended.signal(), Some(9), "{ended:?}");
}

/// Asserts that a wait for a program to end by itself gives none while it runs, with no signal
/// sent; gives its status once it has ended of its own accord (a fake-s3 told to `stop` ends
/// with 0); and that a program started with a standard input of the caller's reads it.
#[test]
fn a_program_is_waited_for_without_being_signalled_and_reads_the_input_it_is_given() {
    let (dir, control) = scratch("os-ended");
    let mut process = Process::start(fake(&control), "fake-s3", dir.path(), WAIT).unwrap();
    assert!(process.ended().is_none());
    assert!(process.alive());
    let mut stream = UnixStream::connect(&control).unwrap();
    stream.write_all(b"stop\n").unwrap();
    let status = loop {
        if let Some(status) = process.ended() {
            break status;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "{status}");

    let mut cat = Command::new("/bin/sh");
    cat.arg("-c")
        .arg("read word; echo \"listen=127.0.0.1:1 read=$word\"");
    let input = dir.path().join("input");
    std::fs::write(&input, b"given\n").unwrap();
    let stdin = std::process::Stdio::from(std::fs::File::open(&input).unwrap());
    let mut reader = Process::start_with_stdin(cat, "reader", dir.path(), WAIT, stdin).unwrap();
    assert_eq!(reader.line(), "listen=127.0.0.1:1 read=given");
    let status = loop {
        if let Some(status) = reader.ended() {
            break status;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success());
}

/// Asserts that the soft limit of open files is raised to the hard one, which a program the rig
/// starts inherits, and that a soft limit above the hard one is refused with what was asked.
#[test]
fn the_open_files_are_raised_to_the_hard_limit_and_past_it_refused() {
    let hard = rustix::process::getrlimit(rustix::process::Resource::Nofile).maximum;
    assert_eq!(os::open_files(None).unwrap(), hard);
    let limits = Command::new("/bin/sh")
        .args(["-c", "ulimit -Sn; ulimit -Hn"])
        .output()
        .unwrap();
    let both = String::from_utf8(limits.stdout).unwrap();
    let mut lines = both.lines();
    assert_eq!(lines.next(), lines.next(), "{both}");
    let above = hard.unwrap() + 1;
    let refused = os::open_files(Some(above)).unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!(
            "the soft limit of open files to Some({above}) of {hard:?}: Invalid argument (os error 22)"
        )
    );
    assert_eq!(
        rustix::process::getrlimit(rustix::process::Resource::Nofile).current,
        hard
    );
}
