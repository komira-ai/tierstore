//! The first-read benchmark (`examples/first_read_bench.rs`), run small: every shape on both paths,
//! against the in-process S3 service and against an endpoint named by flags. It asserts what the
//! run reads and prints, never how long it took.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

#[path = "../examples/first_read_bench.rs"]
#[expect(
    dead_code,
    reason = "the example's main, which runs it from the command line"
)]
mod bench;

use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;

const SCRATCH: &str = env!("CARGO_TARGET_TMPDIR");

/// Runs the benchmark with `args`: what it printed, and the message of the error it stopped on.
async fn run(args: &[&str]) -> (String, Result<(), String>) {
    let mut out = Vec::new();
    let result = bench::run(args.iter().map(ToString::to_string), &mut out).await;
    (
        String::from_utf8(out).unwrap(),
        result.map_err(|e| e.to_string()),
    )
}

/// The rows of the table `out` printed for each path, and the lines of its summary.
fn rows(out: &str) -> (Vec<&str>, Vec<&str>, Vec<&str>) {
    let direct = out.lines().filter(|l| l.contains("| direct |")).collect();
    let through = out
        .lines()
        .filter(|l| l.contains("| through tierstore |"))
        .collect();
    let summary = out.lines().filter(|l| l.starts_with("- ")).collect();
    (direct, through, summary)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_small_run_reads_every_shape_on_both_paths_and_prints_the_table() {
    let dir = TestDir::under(SCRATCH, "first-read-bench-run");
    let path = dir.path().to_str().unwrap();
    let args = [
        "--dir",
        path,
        "--runs",
        "2",
        "--scale",
        "1024",
        "--first-byte-ms",
        "1",
        "--mib-per-s",
        "1000",
    ];
    let (out, result) = run(&args).await;
    result.unwrap();
    let (direct, through, summary) = rows(&out);
    assert_eq!(direct.len(), 4, "{out}");
    assert_eq!(through.len(), 4, "{out}");
    assert_eq!(summary.len(), 4, "{out}");
    for shape in ["4 KiB", "256 KiB range of 8 MiB", "8 MiB", "64 MiB"] {
        assert!(
            direct
                .iter()
                .any(|row| row.starts_with(&format!("| {shape} |"))),
            "{out}"
        );
        assert!(through.iter().any(|row| row.contains(" | 2 | ")), "{out}");
        assert!(
            summary
                .iter()
                .any(|line| line.starts_with(&format!("- {shape}: "))),
            "{out}"
        );
    }
    // Every read through the cache left its object kept.
    assert!(dir.path().join("cache/obj").is_dir());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_against_an_endpoint_puts_reads_and_deletes_its_objects() {
    let fake = FakeS3::start().await;
    let dir = TestDir::under(SCRATCH, "first-read-bench-endpoint");
    let credentials = dir.path().join("credentials");
    std::fs::write(&credentials, "fake-key\nfake-secret\n").unwrap();
    let args = [
        "--dir",
        dir.path().to_str().unwrap(),
        "--runs",
        "1",
        "--scale",
        "4096",
        "--endpoint",
        fake.endpoint(),
        "--bucket",
        "tierstore-fake",
        "--credentials",
        credentials.to_str().unwrap(),
        "--region",
        "us-east-1",
        "--prefix",
        "bench/",
    ];
    let (out, result) = run(&args).await;
    result.unwrap();
    assert_eq!(rows(&out).1.len(), 4, "{out}");
    let puts = fake
        .requests()
        .iter()
        .filter(|r| r.starts_with("PUT /tierstore-fake/bench/"))
        .count();
    let deletes = fake
        .requests()
        .iter()
        .filter(|r| r.starts_with("DELETE /tierstore-fake/bench/"))
        .count();
    assert_eq!((puts, deletes), (8, 8));
}

#[tokio::test]
async fn a_bad_flag_or_a_bad_credentials_file_is_refused() {
    let dir = TestDir::under(SCRATCH, "first-read-bench-flags");
    let path = dir.path().to_str().unwrap();
    let one_line = dir.path().join("one-line");
    std::fs::write(&one_line, "fake-key\n").unwrap();
    let one_line = one_line.to_str().unwrap();
    let cases: [(&[&str], &str); 7] = [
        (&[], "--dir is needed"),
        (&["--dir"], "--dir needs a value"),
        (&["--dir", path, "--runs", "0"], "--dir is needed"),
        (
            &["--dir", path, "--runs", "many"],
            "--runs: not a number: many",
        ),
        (&["--dir", path, "--runs"], "--runs needs a value"),
        (&["--dir", path, "--bogus"], "unknown flag --bogus"),
        (
            &["--dir", path, "--endpoint", "http://127.0.0.1:9"],
            "--endpoint needs --bucket",
        ),
    ];
    for (args, said) in cases {
        let (_, result) = run(args).await;
        let error = result.unwrap_err();
        assert!(error.contains(said), "{args:?}: {error}");
    }
    let args = [
        "--dir",
        path,
        "--endpoint",
        "http://127.0.0.1:9",
        "--bucket",
        "b",
        "--credentials",
        one_line,
    ];
    let error = run(&args).await.1.unwrap_err();
    assert!(error.contains("two lines"), "{error}");
}
