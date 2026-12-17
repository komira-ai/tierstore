//! The parts of the crash pass that need no node: its plan line, the read of the node's log, the
//! wait for the line of the write role, the lines it prints, and its fills against loopback S3
//! services of `objstore-s3` standing for the node and the upstream. The whole pass against a
//! node that stands in for tierstore is in `tests/bench_integration.rs`.

use std::io::Write as _;

use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;

use super::*;

fn store_of(fake: &FakeS3) -> Arc<S3Store> {
    Arc::new(fake.store(Capabilities {
        conditional_put: false,
        object_lock: false,
    }))
}

fn crash() -> Crash {
    Crash {
        objects: vec![3, 7],
        object_bytes: 100,
        lanes: 2,
        settle: Duration::from_secs(35),
        wait: Duration::from_secs(600),
    }
}

fn append(path: &std::path::Path, text: &str) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn seen(at_ms: u64, line: &str) -> Seen {
    Seen {
        at: Duration::from_millis(at_ms),
        line: line.to_owned(),
    }
}

/// The lines a node says of a restart after a crash, as the node of this commit says them.
const READY_LINE: &str = "tierstore: start: ready 95 ms after the start began (opening the local cache 40 ms, starting the read path 5 ms)";
const DEFERRED_LINE: &str = "tierstore: local cache at /c: a fill ran since the saved index was written; read-only on it until the first tick of the lock reads the directory";
const ROLE_LINE: &str = "tierstore: local cache at /c: took the lock, read-write";

/// Asserts the plan line names every tunable of the pass, the sizes in their order.
#[test]
fn the_plan_line_names_every_tunable() {
    assert_eq!(
        crash().plan_line(),
        "PLAN pass=crash crash_objects=3,7 crash_object_bytes=100 crash_lanes=2 crash_settle_secs=35 crash_wait_secs=600"
    );
}

/// Asserts that a tail reads only what was written after it was made, and only whole lines: a
/// line without its end waits for it. A log that is not there yet is read from its start once it
/// is, and one that cannot be read gives nothing.
#[test]
fn a_tail_reads_the_whole_lines_written_after_it_was_made() {
    let dir = TestDir::under(std::env::temp_dir(), "bench-crash-tail");
    let log = dir.path().join("tierstore.err");
    append(&log, "before the kill\n");
    let mut tail = Tail::at_end(log.clone());
    assert!(tail.read().is_empty());
    append(&log, "first\nsec");
    assert_eq!(tail.read(), ["first"]);
    assert!(tail.read().is_empty());
    append(&log, "ond\nthird\n");
    assert_eq!(tail.read(), ["second", "third"]);

    let later = dir.path().join("later.err");
    let mut tail = Tail::at_end(later.clone());
    assert!(tail.read().is_empty());
    append(&later, "one\n");
    assert_eq!(tail.read(), ["one"]);

    let mut directory = Tail::at_end(dir.path().to_owned());
    assert!(directory.read().is_empty());
}

/// Asserts that the watch gives every line the node said up to its line of the write role, that
/// one last, and nothing after it.
#[tokio::test]
async fn the_watch_ends_at_the_line_of_the_write_role() {
    let dir = TestDir::under(std::env::temp_dir(), "bench-crash-watch");
    let log = dir.path().join("tierstore.err");
    append(&log, "the run before\n");
    let tail = Tail::at_end(log.clone());
    append(
        &log,
        &format!("{DEFERRED_LINE}\n{READY_LINE}\n{ROLE_LINE}\nafter\n"),
    );
    let seen = watch(tail, Stopwatch::start(), Duration::from_secs(600)).await;
    let lines: Vec<&str> = seen.iter().map(|seen| seen.line.as_str()).collect();
    assert_eq!(lines, [DEFERRED_LINE, READY_LINE, ROLE_LINE]);
}

/// Asserts that a watch whose node never says it took the write role ends once its reads are made
/// with what the node did say, and that such a restart still prints those lines and its summary
/// and fails saying what it waited for and how long; one that took the role passes.
#[tokio::test]
async fn a_restart_without_the_write_role_prints_what_was_said_and_fails_naming_the_line() {
    let dir = TestDir::under(std::env::temp_dir(), "bench-crash-watch-none");
    let log = dir.path().join("tierstore.err");
    let tail = Tail::at_end(log.clone());
    append(&log, &format!("{READY_LINE}\n"));
    let read = watch(tail, Stopwatch::start(), Duration::ZERO).await;
    let lines: Vec<&str> = read.iter().map(|one| one.line.as_str()).collect();
    assert_eq!(lines, [READY_LINE]);

    let said = [seen(100, READY_LINE)];
    let (lines, passed) = restart_lines(3, &said, Duration::from_secs(600));
    assert_eq!(
        lines,
        [log_lines(3, &said), vec![summary(3, &said)]].concat()
    );
    assert_eq!(lines.len(), 2);
    assert_eq!(
        passed,
        Err(
            "the node did not say \"took the lock, read-write\" within 600 s of the kill"
                .to_owned()
        )
    );

    let took = [seen(100, READY_LINE), seen(300, ROLE_LINE)];
    let (lines, passed) = restart_lines(3, &took, Duration::from_secs(600));
    assert_eq!(lines.len(), 3);
    assert_eq!(passed, Ok(()));
}

/// Asserts the lines of a restart after a crash: each line of the node with the time it was read,
/// and the summary: deferred, what the node said its start took, when its ready line and its line
/// of the write role were read, and the time between them.
#[test]
fn a_restart_after_a_crash_prints_its_lines_and_a_summary() {
    let seen = [
        seen(60, DEFERRED_LINE),
        seen(100, READY_LINE),
        seen(300, ROLE_LINE),
    ];
    assert_eq!(
        log_lines(3, &seen),
        [
            format!("LOG objects=3 at_ms=60 {DEFERRED_LINE}"),
            format!("LOG objects=3 at_ms=100 {READY_LINE}"),
            format!("LOG objects=3 at_ms=300 {ROLE_LINE}"),
        ]
    );
    assert_eq!(
        summary(3, &seen),
        "CRASH objects=3 deferred=yes ready_ms=95 seen_ready_ms=100 seen_write_role_ms=300 write_role_after_ready_ms=200"
    );
}

/// Asserts the summary of a restart that said neither the deferral, a ready line that reads, nor
/// the write role: `deferred=no` and `n/a` for each figure; and of one whose write role came with
/// no ready line before it.
#[test]
fn a_summary_says_what_the_node_did_not_say() {
    let unsaid = [
        seen(5, "tierstore: start: ready soon ms after the start began"),
        seen(6, "tierstore: start: ready 5 ms"),
    ];
    assert_eq!(
        summary(7, &unsaid),
        "CRASH objects=7 deferred=no ready_ms=n/a seen_ready_ms=n/a seen_write_role_ms=n/a write_role_after_ready_ms=n/a"
    );
    assert_eq!(
        summary(7, &[seen(40, ROLE_LINE)]),
        "CRASH objects=7 deferred=no ready_ms=n/a seen_ready_ms=n/a seen_write_role_ms=40 write_role_after_ready_ms=n/a"
    );
    assert!(log_lines(7, &[]).is_empty());
}

/// Asserts that a fill writes each object of its range into the upstream and reads it through
/// the node with its bytes, the lanes sharing the range, and that a node that does not have an
/// object fails the fill, naming the read.
#[tokio::test]
async fn a_fill_writes_each_object_upstream_and_reads_it_through_the_node() {
    let fake = FakeS3::start().await;
    let store = store_of(&fake);
    fill(&store, &store, (2, 7), &crash()).await.unwrap();
    for i in 0..7 {
        let key = client::key(&name(i)).unwrap();
        let read = client::get(&store, &key, data::seed_of(&name(i)), 100).await;
        assert_eq!(read.is_ok(), i >= 2, "{i}");
    }

    let empty = FakeS3::start().await;
    let failed = fill(&store_of(&empty), &store, (0, 3), &crash())
        .await
        .unwrap_err();
    assert!(failed.starts_with("GET cas/bench/crash/"), "{failed}");
    assert_eq!(last_name(1), "cas/bench/crash/last/1");
}
