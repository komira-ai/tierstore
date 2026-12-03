//! The passes against loopback S3 services of `objstore-s3` standing for both arms, with the
//! sizes of a test.

use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;

use super::*;
use crate::bench::procfs;

fn store_of(fake: &FakeS3) -> Arc<S3Store> {
    Arc::new(fake.store(Capabilities {
        conditional_put: false,
        object_lock: false,
    }))
}

fn plan() -> Plan {
    Plan {
        put_count: 3,
        miss_count: 3,
        objects: 4,
        readers: 3,
        hit_rounds: 2,
        object_bytes: 300_000,
    }
}

fn probes(fake: &FakeS3) -> Probes {
    Probes {
        node_pid: Some(std::process::id()),
        fake_pid: Some(std::process::id()),
        metrics: fake.endpoint().trim_start_matches("http://").to_owned(),
        control: None,
        device: procfs::device_of(&std::env::temp_dir()).ok(),
        hz: 100,
    }
}

/// A cache directory with three data files in two directories.
fn cache(dir: &TestDir) -> PathBuf {
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(cache.join("sub")).unwrap();
    for (name, len) in [("a", 20_000), ("b", 30_000), ("sub/c", 1)] {
        std::fs::write(cache.join(name), vec![7u8; len]).unwrap();
    }
    cache
}

fn lines_of(out: Vec<u8>) -> Vec<String> {
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Asserts a whole run against one service as both arms: every pass prints its rows, the
/// counts of the rows are those of the plan (the two arms of the paired passes, each read of the
/// 16-reader passes, each file of the disk pass), the check reads the PUTs back, and every pass
/// has its five report lines, the upstream's counts and the counters unavailable since no control
/// socket is given and the service has no counters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_prints_every_pass_with_its_rows_and_report() {
    let fake = FakeS3::start().await;
    let dir = TestDir::under(std::env::temp_dir(), "bench-passes");
    let t = Targets {
        node: store_of(&fake),
        direct: store_of(&fake),
        plan: plan(),
        cache: cache(&dir),
    };
    let mut out = Vec::new();
    run_all(&t, &probes(&fake), &mut out).await.unwrap();
    let lines = lines_of(out);
    let rows: Vec<&str> = lines
        .iter()
        .filter(|line| line.starts_with("ROW "))
        .map(|line| line.split(" p50_ms=").next().unwrap())
        .collect();
    assert_eq!(
        rows,
        [
            "ROW put-8m arm=node n=3",
            "ROW put-8m arm=direct n=3",
            "ROW miss-8m arm=node n=3",
            "ROW miss-8m arm=direct n=3",
            "ROW c16-miss arm=node n=4",
            "ROW c16-miss arm=direct n=4",
            "ROW c16-hit-warm arm=node n=8",
            "ROW c16-hit-cold arm=node n=8",
            "ROW disk-c16 arm=disk n=3",
            "ROW c16-direct arm=direct n=8",
        ]
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("PAIR put-8m n=3 node_minus_direct_p50_ms="))
    );
    assert!(lines.iter().any(|l| l.starts_with("PAIR miss-8m n=3 ")));
    assert!(lines.contains(
        &"CHECK put-8m 3 objects put through the node read back from the upstream with their bytes".to_owned()
    ));
    for pass in [
        "put-8m",
        "miss-8m",
        "c16-miss",
        "c16-miss-direct",
        "c16-hit-warm",
        "c16-hit-cold",
        "disk-c16",
        "c16-direct",
    ] {
        for kind in ["COUNTERS", "UPSTREAM", "CPU", "THREADS", "DISK"] {
            let prefix = format!("{kind} {pass} ");
            let found = lines.iter().filter(|l| l.starts_with(&prefix)).count();
            assert_eq!(found, 1, "{prefix}");
        }
    }
    assert!(lines.contains(&"UPSTREAM put-8m unavailable".to_owned()));
}

/// Asserts that a paired pass with no iteration has no rows and no pair line, and that a
/// 16-reader pass of no round has no row.
#[tokio::test]
async fn a_pass_of_no_work_has_no_row() {
    assert!(Pair::default().lines("put-8m", 8).is_empty());
    let fake = FakeS3::start().await;
    let dir = TestDir::under(std::env::temp_dir(), "bench-passes-none");
    let t = Targets {
        node: store_of(&fake),
        direct: store_of(&fake),
        plan: plan(),
        cache: cache(&dir),
    };
    let objects = Arc::new(Vec::new());
    assert!(
        lanes_pass(&t, "c16-miss", Arm::Node, &objects, 0, false)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Asserts that the arm that goes first alternates by iteration, and each arm names itself.
#[test]
fn the_arm_that_goes_first_alternates() {
    assert_eq!(Arm::order(0), [Arm::Node, Arm::Direct]);
    assert_eq!(Arm::order(1), [Arm::Direct, Arm::Node]);
    assert_eq!(Arm::order(2), [Arm::Node, Arm::Direct]);
    assert_eq!((Arm::Node.name(), Arm::Direct.name()), ("node", "direct"));
}

/// Asserts that a node that does not forward its PUTs is caught by the read-back from the
/// upstream, and a node that has not the objects the upstream has by the miss pass, each naming
/// the key; and that the pass that failed is named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_answers_wrong_fails_the_run_naming_the_request() {
    let (node, upstream) = (FakeS3::start().await, FakeS3::start().await);
    let t = Targets {
        node: store_of(&node),
        direct: store_of(&upstream),
        plan: plan(),
        cache: PathBuf::new(),
    };
    let mut out = Vec::new();
    let refused = run_all(&t, &probes(&node), &mut out).await.unwrap_err();
    assert!(
        refused.starts_with("GET cas/bench/put/node/0: "),
        "{refused}"
    );
    let printed = lines_of(out);
    assert!(printed.iter().any(|l| l.starts_with("ROW put-8m arm=node")));

    let objects = t.seed("miss", 2).await.unwrap();
    let mut out = Vec::new();
    let refused = sampled("miss-8m", &probes(&node), &mut out, miss_pass(&t, &objects))
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("miss-8m: GET cas/bench/miss/"),
        "{refused}"
    );
    assert!(out.is_empty());
}

/// Asserts that readers that fail (an object that is not there, bytes that are not the seed's)
/// fail the round with the first reason, whatever lanes fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_round_in_which_readers_fail_fails_with_a_reason() {
    let fake = FakeS3::start().await;
    let store = store_of(&fake);
    let t = Targets {
        node: Arc::clone(&store),
        direct: Arc::clone(&store),
        plan: plan(),
        cache: PathBuf::new(),
    };
    let mut objects = t.seed("c16", 4).await.unwrap();
    let ok = round(&store, &Arc::new(objects.clone()), 2, 300_000)
        .await
        .unwrap();
    assert_eq!(ok.0.len(), 4);
    objects[0].1 ^= 1;
    objects[1].0 = client::key("cas/bench/c16/none").unwrap();
    let refused = round(&store, &Arc::new(objects), 4, 300_000)
        .await
        .unwrap_err();
    assert!(
        refused.contains("the byte at ") || refused.contains("cas/bench/c16/none"),
        "{refused}"
    );
}

/// Asserts the eviction of a cache directory: every regular file of it and of its directories is
/// counted with its bytes; a directory that is not there is named; and the disk pass refuses a
/// cache with no file, and one that is not there.
#[tokio::test]
async fn the_cache_directory_is_evicted_and_read() {
    let dir = TestDir::under(std::env::temp_dir(), "bench-evict");
    let cache = cache(&dir);
    assert_eq!(evict(&cache).await.unwrap(), (3, 50_001));
    let missing = dir.path().join("missing");
    assert!(
        evict(&missing)
            .await
            .unwrap_err()
            .starts_with(&format!("{}: ", missing.display()))
    );
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let fake = FakeS3::start().await;
    let mut t = Targets {
        node: store_of(&fake),
        direct: store_of(&fake),
        plan: plan(),
        cache: empty,
    };
    let refused = disk_pass(&t).await.unwrap_err();
    assert!(refused.ends_with("holds no file to read"), "{refused}");
    t.cache = missing.clone();
    assert!(
        disk_pass(&t)
            .await
            .unwrap_err()
            .starts_with(&format!("{}: ", missing.display()))
    );
    t.cache = cache;
    let row = disk_pass(&t).await.unwrap();
    assert_eq!(row.len(), 1);
    assert!(row[0].starts_with("ROW disk-c16 arm=disk n=3 "), "{row:?}");
}

/// Asserts that a file is read whole in reads of any size up to the buffer, a file that is not
/// there is named and a read that fails (a directory) is named.
#[test]
fn a_file_is_read_whole() {
    let dir = TestDir::under(std::env::temp_dir(), "bench-read");
    let big = dir.path().join("big");
    std::fs::write(&big, vec![1u8; DISK_READ + 3]).unwrap();
    assert_eq!(read_file(&big).unwrap(), DISK_READ as u64 + 3);
    let none = dir.path().join("none");
    assert!(
        read_file(&none)
            .unwrap_err()
            .starts_with(&format!("{}: ", none.display()))
    );
    assert!(
        read_file(dir.path())
            .unwrap_err()
            .starts_with(&format!("{}: ", dir.path().display()))
    );
}

/// A writer that fails its writes, or only its flush.
struct Broken {
    flush_only: bool,
}

impl Write for Broken {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.flush_only {
            Ok(bytes.len())
        } else {
            Err(std::io::Error::other("full"))
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("stuck"))
    }
}

/// Asserts that a report that cannot be written is an error saying so, whether it is a line or the
/// flush that fails.
#[test]
fn a_report_that_cannot_be_written_is_an_error() {
    let lines = ["x".to_owned()];
    assert_eq!(
        emit(&mut Broken { flush_only: false }, &lines).unwrap_err(),
        "the report: full"
    );
    assert_eq!(
        emit(&mut Broken { flush_only: true }, &lines).unwrap_err(),
        "the report: stuck"
    );
}

/// Asserts that a cache directory's symlinks are not counted as files, only the regular files
/// under it and its directories, each with its size.
#[test]
fn a_symlink_in_the_cache_directory_is_not_a_file() {
    let dir = TestDir::under(std::env::temp_dir(), "bench-symlink");
    let cache = cache(&dir);
    std::os::unix::fs::symlink(cache.join("a"), cache.join("link")).unwrap();
    std::os::unix::fs::symlink(cache.join("sub"), cache.join("sub-link")).unwrap();
    let files = files_under(&cache).unwrap();
    assert_eq!(
        files,
        [
            (cache.join("a"), 20_000),
            (cache.join("b"), 30_000),
            (cache.join("sub/c"), 1)
        ]
    );
}

/// Asserts that a file is dropped from the page cache by the advice given, that a file that is
/// not there is an error naming it, and that advice the kernel refuses is an error naming the
/// file and the reason, in full.
#[test]
fn a_file_is_evicted_with_the_advice_and_its_failures_are_named() {
    let dir = TestDir::under(std::env::temp_dir(), "bench-evict-file");
    let path = dir.path().join("data");
    std::fs::write(&path, b"bytes").unwrap();
    evict_file(&path, drop_pages).unwrap();
    let none = dir.path().join("none");
    assert_eq!(
        evict_file(&none, drop_pages).unwrap_err(),
        format!(
            "evicting {}: No such file or directory (os error 2)",
            none.display()
        )
    );
    assert_eq!(
        evict_file(&path, |_| Err(rustix::io::Errno::INVAL)).unwrap_err(),
        format!(
            "evicting {}: Invalid argument (os error 22)",
            path.display()
        )
    );
}

/// Asserts that work that ended without an outcome (a task that was cancelled, a thread that
/// panicked) is an error saying what ended, and that the outcome of work that finished, its
/// value or its own error, is passed on.
#[tokio::test]
async fn work_that_ended_without_an_outcome_is_an_error_naming_it() {
    let cancelled = tokio::spawn(std::future::pending::<Result<u32, String>>());
    cancelled.abort();
    let why = joined(cancelled, "a reader").await.unwrap_err();
    assert!(
        why.starts_with("a reader ended: task ") && why.ends_with(" was cancelled"),
        "{why}"
    );
    let panicked =
        tokio::task::spawn_blocking(|| -> Result<u32, String> { panic!("the thread failed") });
    let why = joined(panicked, "the eviction").await.unwrap_err();
    assert!(
        why.starts_with("the eviction ended: task ") && why.contains(" panicked"),
        "{why}"
    );
    let done = tokio::spawn(async { Ok::<_, String>(5u32) });
    assert_eq!(joined(done, "a reader").await, Ok(5));
    let failed = tokio::spawn(async { Err::<u32, _>("no".to_owned()) });
    assert_eq!(joined(failed, "a reader").await, Err("no".to_owned()));
}
