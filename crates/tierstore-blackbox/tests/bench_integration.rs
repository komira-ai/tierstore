//! The passthrough bench, from outside: its flags and exit statuses, and a run in which this
//! crate's `fake-s3` is the upstream and stands in for the node (a service that takes PUTs but
//! forwards none, so the bench finds the first wrong answer and says so). Its name ends in
//! `_integration`: the bench reads `/proc` of the processes it starts.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Parser as _;
use tierstore_blackbox::bench::{Args, Programs, run};
use tierstore_blackbox::live::NodeCommand;
use tierstore_testkit::dir::TestDir;

const BENCH: &str = env!("CARGO_BIN_EXE_tierstore-bench");

fn scratch(name: &str) -> (TestDir, PathBuf) {
    let temp = std::env::temp_dir();
    TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        name,
        "node/provider.sock",
    )
}

/// The node `fake-s3` stands in for: a fake S3 service on a control socket of its own.
fn stand_in(dir: &Path) -> NodeCommand {
    let control = dir.join("node.sock");
    Box::new(move |_file: &Path| {
        let mut command = Command::new(support::FAKE_S3);
        command.arg("--control").arg(&control);
        command
    })
}

/// A node that stands in for tierstore across a crash: each start says on its standard error the
/// lines of a start after a crash (the deferral, the ready line, the write role), then prints a
/// start line whose address is the upstream's (read from the node file), so that its front is
/// `fake-s3` itself and holds what the pass writes there, and waits to be killed.
const CRASH_STAND_IN: &str = r#"
a=$(sed -n 's|^endpoint *= *"http://\(.*\)"$|\1|p' "$1")
echo "tierstore: local cache at /c: a fill ran since the saved index was written; read-only on it until the first tick of the lock reads the directory" >&2
echo "tierstore: start: ready 95 ms after the start began (opening the local cache 40 ms, starting the read path 5 ms)" >&2
echo "tierstore: local cache at /c: took the lock, read-write" >&2
echo "stand-in listen=$a"
exec sleep 600
"#;

fn crash_stand_in() -> NodeCommand {
    Box::new(|file: &Path| {
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(CRASH_STAND_IN)
            .arg("crash-stand-in")
            .arg(file);
        command
    })
}

fn args(extra: &[&str]) -> Args {
    let tunables = [
        "--put-count",
        "2",
        "--miss-count",
        "2",
        "--objects",
        "2",
        "--readers",
        "2",
        "--hit-rounds",
        "1",
        "--object-mib",
        "1",
    ];
    let flags = [
        "tierstore-bench",
        "--tierstore",
        "x",
        "--fake-s3",
        "x",
        "--scratch",
        "x",
    ];
    Args::try_parse_from(flags.iter().chain(&tunables).chain(extra)).unwrap()
}

fn programs(dir: &Path) -> Programs {
    Programs {
        tierstore: PathBuf::from("unused"),
        fake_s3: PathBuf::from(support::FAKE_S3),
        scratch: dir.to_owned(),
    }
}

/// Asserts the exit statuses of the program: 2 for flags that are refused (a pass that is not one
/// included) and for none, 0 for `--help`, which names the heap pass's flags, and 1 for a root
/// whose scratch directory cannot be made, naming it.
#[test]
fn the_program_refuses_flags_with_status_2_and_a_bad_root_with_1() {
    let none = Command::new(BENCH).output().unwrap();
    assert_eq!(none.status.code(), Some(2));
    let wrong = Command::new(BENCH)
        .args(["--put-count", "0", "/root"])
        .output()
        .unwrap();
    assert_eq!(wrong.status.code(), Some(2));
    let refused = Command::new(BENCH)
        .args(["--pass", "other", "/root"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let help = Command::new(BENCH).arg("--help").output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("--upstream-delay-ms <UPSTREAM_DELAY_MS>"));
    for flag in [
        "--pass <PASS>",
        "--heap-minutes <HEAP_MINUTES>",
        "--heap-idle-secs <HEAP_IDLE_SECS>",
        "--sample-secs <SAMPLE_SECS>",
        "--heap-readers <HEAP_READERS>",
        "--crash-objects <CRASH_OBJECTS>",
        "--crash-object-bytes <CRASH_OBJECT_BYTES>",
        "--crash-lanes <CRASH_LANES>",
        "--crash-settle-secs <CRASH_SETTLE_SECS>",
        "--crash-wait-secs <CRASH_WAIT_SECS>",
    ] {
        assert!(help.contains(flag), "{flag}: {help}");
    }

    let (dir, _) = scratch("bench-root");
    let file = dir.path().join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let refused = Command::new(BENCH).arg(&file).output().unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let said = String::from_utf8(refused.stderr).unwrap();
    assert!(
        said.starts_with(&format!(
            "tierstore-bench: {}: ",
            file.join("var/tmp/tierstore-bench").display()
        )),
        "{said}"
    );
}

/// Asserts that a run with a node that does not forward its PUTs prints the header (host,
/// scratch, the node's start line, the upstream's delay, the plan), the rows of the PUT pass with
/// the samples of the machine and the upstream's request counts read from `fake-s3`, and ends
/// with the first wrong answer: the PUT the node took is not in the upstream. Once with an answer
/// delay and once without.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_against_a_node_that_forwards_nothing_says_which_answer_is_wrong() {
    for (delay, name) in [("1", "bench-delay"), ("0", "bench-nodelay")] {
        let (dir, _) = scratch(name);
        let mut out = Vec::new();
        let refused = run(
            &programs(dir.path()),
            &args(&["--upstream-delay-ms", delay]),
            stand_in(dir.path()),
            &mut out,
        )
        .await
        .unwrap_err();
        assert!(
            refused.starts_with("GET cas/bench/put/node/0: "),
            "{refused}"
        );
        let printed = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = printed.lines().collect();
        assert!(
            lines[0].starts_with("HOST available_parallelism="),
            "{printed}"
        );
        assert!(
            lines[1].starts_with(&format!("SCRATCH {} size_bytes=", dir.path().display())),
            "{printed}"
        );
        assert!(
            lines[2].starts_with("NODE fake-s3 listen=127.0.0.1:"),
            "{printed}"
        );
        assert_eq!(
            lines[3],
            format!("UPSTREAM fake-s3 answer_delay_ms={delay}")
        );
        assert_eq!(
            lines[4],
            "PLAN put_count=2 miss_count=2 objects=2 readers=2 hit_rounds=1 object_mib=1"
        );
        for prefix in [
            "ROW put-8m arm=node n=2 ",
            "ROW put-8m arm=direct n=2 ",
            "PAIR put-8m n=2 ",
        ] {
            assert!(
                lines.iter().any(|l| l.starts_with(prefix)),
                "{prefix}: {printed}"
            );
        }
        assert!(
            printed.contains("UPSTREAM put-8m get=0 ") && printed.contains(" put=2 post=0 "),
            "{printed}"
        );
        assert!(printed.contains("COUNTERS put-8m none\n"), "{printed}");
        let cpu = lines.iter().find(|l| l.starts_with("CPU put-8m ")).unwrap();
        assert!(
            cpu.contains(" node_cpu_s=") && !cpu.contains("n/a"),
            "{cpu}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("THREADS put-8m node ")),
            "{printed}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("DISK put-8m node_read_bytes=")),
            "{printed}"
        );
    }
}

/// Asserts that the heap pass against a node that forwards nothing prints its header (the heap
/// plan line from the flags) and ends at the wait for a warm cache with the first read the node
/// cannot answer, naming the request and the pass, before any sample.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_heap_run_against_a_node_that_forwards_nothing_fails_at_the_warm_up() {
    let (dir, _) = scratch("bench-heap");
    let mut out = Vec::new();
    let refused = run(
        &programs(dir.path()),
        &args(&["--pass", "heap", "--heap-minutes", "0"]),
        stand_in(dir.path()),
        &mut out,
    )
    .await
    .unwrap_err();
    assert!(
        refused.starts_with("heap: warm-up: GET cas/bench/heap/0: "),
        "{refused}"
    );
    let printed = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(
        lines[4],
        "PLAN pass=heap objects=2 object_mib=1 heap_minutes=0 heap_idle_secs=15 sample_secs=5 heap_readers=64,256,512,128"
    );
    assert_eq!(lines.len(), 5, "{printed}");
}

/// Asserts that the crash pass, against a node that stands in for tierstore across a crash, prints
/// its plan, and for each size, in order, the fill, the node's lines of its restart, each with the
/// time it was read, and the summary of the restart; and that it reads the object filled before
/// each kill through the restarted node.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_run_prints_each_restart_after_its_fill() {
    let (dir, _) = scratch("bench-crash");
    let mut out = Vec::new();
    run(
        &programs(dir.path()),
        &args(&[
            "--pass",
            "crash",
            "--crash-objects",
            "3,5",
            "--crash-object-bytes",
            "100",
            "--crash-lanes",
            "2",
            "--crash-settle-secs",
            "0",
            "--crash-wait-secs",
            "60",
        ]),
        crash_stand_in(),
        &mut out,
    )
    .await
    .unwrap();
    let printed = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(
        lines[4],
        "PLAN pass=crash crash_objects=3,5 crash_object_bytes=100 crash_lanes=2 crash_settle_secs=0 crash_wait_secs=60",
        "{printed}"
    );
    let rest: Vec<String> = lines[5..]
        .iter()
        .map(|line| {
            // The times are the machine's: each is replaced by `T`.
            line.split(' ')
                .map(|word| match word.split_once('=') {
                    Some((name, _)) if name.ends_with("_ms") && !name.starts_with("ready") => {
                        format!("{name}=T")
                    }
                    _ => word.to_owned(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let mut expected = Vec::new();
    for objects in [3, 5] {
        expected.extend([
            format!("FILL objects={objects} fill_ms=T"),
            format!("LOG objects={objects} at_ms=T tierstore: local cache at /c: a fill ran since the saved index was written; read-only on it until the first tick of the lock reads the directory"),
            format!("LOG objects={objects} at_ms=T tierstore: start: ready 95 ms after the start began (opening the local cache 40 ms, starting the read path 5 ms)"),
            format!("LOG objects={objects} at_ms=T tierstore: local cache at /c: took the lock, read-write"),
            format!("CRASH objects={objects} deferred=yes ready_ms=95 seen_ready_ms=T seen_write_role_ms=T write_role_after_ready_ms=T"),
        ]);
    }
    assert_eq!(rest, expected, "{printed}");
}

/// Asserts that a run that cannot start says why: an upstream program that is not there, and a
/// plan too big for the scratch's cache even cut to its least.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_cannot_start_says_why() {
    let (dir, _) = scratch("bench-cannot");
    let mut missing = programs(dir.path());
    missing.fake_s3 = dir.path().join("no-fake");
    let mut out = Vec::new();
    let refused = run(&missing, &args(&[]), stand_in(dir.path()), &mut out)
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("fake-s3 could not be started: "),
        "{refused}"
    );
    assert!(out.is_empty());

    let big = Args::try_parse_from([
        "tierstore-bench",
        "--tierstore",
        "x",
        "--fake-s3",
        "x",
        "--scratch",
        "x",
        "--object-mib",
        "64",
        "--objects",
        "64",
    ])
    .unwrap();
    let refused = run(&programs(dir.path()), &big, stand_in(dir.path()), &mut out)
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("the scratch is too small: "),
        "{refused}"
    );
}

/// Asserts that the program, given programs and a scratch, reports a node that ends before its
/// start line (`fake-s3` given as the node, which refuses `--config`) as a `FAIL` line on its
/// standard output with the reason, and exits 1.
#[test]
fn a_node_that_does_not_start_fails_the_program_with_the_reason() {
    let (dir, _) = scratch("bench-main");
    let ran = Command::new(BENCH)
        .arg("--tierstore")
        .arg(support::FAKE_S3)
        .arg("--fake-s3")
        .arg(support::FAKE_S3)
        .arg("--scratch")
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(ran.status.code(), Some(1));
    let said = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(
        said,
        "FAIL tierstore ended before it printed its start line (exit status: 2); see tierstore.err: error: unexpected argument '--config' found\n"
    );
}
