use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tierstore::{DirBackend, Error as TierError, FaultyBackend, MemoryBackend, Op};
use tierstore_testkit::dir::TestDir;

use super::{HotPutArgs, calls_table, nearest_rank, puts, run, run_over, table};
use crate::Error;
use crate::clock::{Clock, MachineClock, SteppingClock};
use crate::hotput_floor::facts;
use crate::hotput_timing::Class;

const HOUR: Duration = Duration::from_secs(3600);

fn args(dir: &Path, runs: u64) -> HotPutArgs {
    HotPutArgs {
        dir: dir.to_path_buf(),
        runs,
        size: 64,
        cold_head_ms: 0,
    }
}

fn stepping() -> Arc<dyn Clock> {
    Arc::new(SteppingClock::default())
}

fn scratch(name: &str) -> TestDir {
    TestDir::under(std::env::temp_dir(), name)
}

/// Asserts the percentiles by nearest rank: of 1..=10 the 50th is the 5th value, the 90th the 9th
/// and the 99th the 10th; of one sample every percentile is it; of none, 0.
#[test]
fn percentiles_are_nearest_rank() {
    let ten: Vec<u64> = (1..=10).collect();
    assert_eq!(nearest_rank(&ten, 50), 5);
    assert_eq!(nearest_rank(&ten, 90), 9);
    assert_eq!(nearest_rank(&ten, 99), 10);
    assert_eq!(nearest_rank(&[7], 50), 7);
    assert_eq!(nearest_rank(&[], 99), 0);
}

/// Asserts the text of a table: the name to the left, the numbers to the right under their
/// headers, unsorted samples sorted, and a name with no samples as zeros.
#[test]
fn a_table_has_a_row_for_each_name() {
    let rows = vec![
        ("put".to_owned(), vec![30, 10, 20, 1000]),
        ("object-publish".to_owned(), vec![]),
    ];
    let expected = "\
name            count  p50_us  p90_us  p99_us  max_us
put                 4      20    1000    1000    1000
object-publish      0       0       0       0       0
";
    assert_eq!(table(&rows), expected);
}

/// Asserts that the calls of each class are one number when every put made as many and a range
/// when they differ.
#[test]
fn calls_per_put_are_a_number_or_a_range() {
    let per_put = vec![
        vec![2, 1, 1, 0, 0, 1, 0, 1, 0],
        vec![2, 1, 1, 0, 0, 1, 1, 1, 0],
    ];
    let expected = "\
class           calls_per_put
hot-head                    2
entry-create                1
object                      1
object-stage                0
object-publish              0
entry-advance               1
hot-other                 0-1
cold-head                   1
cold-other                  0
";
    assert_eq!(calls_table(&per_put), expected);
}

/// Asserts what one put makes of the tiers, on a real directory hot tier: two hot HEADs, the
/// entry's creation, the object (written in one call, or staged and published), the entry's
/// landing and one cold HEAD, and nothing else; the same for every put. This is the measured
/// path: the wrapper saw these calls.
#[tokio::test]
async fn one_put_makes_the_calls_of_the_entries_format() {
    let dir = scratch("readbench-hotput-calls");
    let hot = DirBackend::open(dir.path()).unwrap();
    let measured = puts(&args(dir.path(), 4), &stepping(), Arc::new(hot), Some(HOUR))
        .await
        .unwrap();
    assert_eq!(measured.per_put.len(), 4);
    for put in &measured.per_put {
        let at = |class: Class| Class::ALL.iter().position(|c| *c == class).unwrap();
        assert_eq!(put[at(Class::HotHead)], 2);
        assert_eq!(put[at(Class::EntryCreate)], 1);
        assert_eq!(put[at(Class::Object)] + put[at(Class::ObjectStage)], 1);
        assert_eq!(put[at(Class::ObjectPublish)], put[at(Class::ObjectStage)]);
        assert_eq!(put[at(Class::EntryAdvance)], 1);
        assert_eq!(put[at(Class::HotOther)], 0);
        assert_eq!(put[at(Class::ColdHead)], 1);
        assert_eq!(put[at(Class::ColdOther)], 0);
    }
    // The objects are in the directory the tier is on.
    assert!(std::fs::read_dir(dir.path()).unwrap().count() > 0);
}

/// Asserts that a cold HEAD that waits is still one cold HEAD per put (the delay is the tier's,
/// the count is the proxy's).
#[tokio::test]
async fn a_cold_head_that_waits_is_still_one_call() {
    let mut a = args(Path::new("unused"), 2);
    a.cold_head_ms = 1;
    let measured = puts(&a, &stepping(), Arc::new(MemoryBackend::new()), Some(HOUR))
        .await
        .unwrap();
    let cold = Class::ALL
        .iter()
        .position(|c| *c == Class::ColdHead)
        .unwrap();
    assert_eq!(
        measured.per_put.iter().map(|p| p[cold]).collect::<Vec<_>>(),
        [1, 1]
    );
}

/// Asserts the whole text of a run under a stepping clock, which reads ten microseconds later at
/// each reading: every timed call is ten microseconds, and a put, which reads the clock twice for
/// each of its calls and once either side, is ten times one more than twice its calls.
#[tokio::test]
async fn a_run_under_a_stepping_clock_prints_the_exact_table() {
    let dir = scratch("readbench-hotput-exact");
    let a = args(dir.path(), 3);
    let floor = dir.path().join("floor");
    std::fs::create_dir(&floor).unwrap();
    let measured = puts(&a, &stepping(), Arc::new(MemoryBackend::new()), Some(HOUR))
        .await
        .unwrap();
    let one = measured.per_put[0].clone();
    assert!(measured.per_put.iter().all(|put| *put == one));
    let calls: usize = one.iter().sum();
    let put_us = 10 * (2 * calls + 1);

    let mut out = Vec::new();
    run_over(
        &a,
        stepping(),
        Arc::new(MemoryBackend::new()),
        &floor,
        Some(HOUR),
        &mut out,
    )
    .await
    .unwrap();

    let header = |w: usize| {
        format!(
            "{:<w$}  {:>5}  {:>6}  {:>6}  {:>6}  {:>6}\n",
            "name", "count", "p50_us", "p90_us", "p99_us", "max_us"
        )
    };
    let row = |w: usize, name: &str, count: usize, us: u64| {
        format!("{name:<w$}  {count:>5}  {us:>6}  {us:>6}  {us:>6}  {us:>6}\n")
    };
    let mut floor_rows = header(24);
    for name in [
        "create+write+fsync file",
        "hard_link+fsync dir",
        "rename over+fsync dir",
        "fsync dir, nothing dirty",
    ] {
        floor_rows.push_str(&row(24, name, 3, 10));
    }
    let mut put_rows = header(14);
    put_rows.push_str(&row(14, "put", 3, u64::try_from(put_us).unwrap()));
    let mut calls_rows = format!("{:<14}  {:>13}\n", "class", "calls_per_put");
    for (class, n) in Class::ALL.iter().zip(&one) {
        let us = if *n == 0 { 0 } else { 10 };
        put_rows.push_str(&row(14, class.name(), 3 * n, us));
        calls_rows.push_str(&format!("{:<14}  {:>13}\n", class.name(), n));
    }
    let expected = format!(
        "hot-put: 3 puts of 64 bytes in {dir}, cold HEAD waits 0 ms\n{facts}\n\n\
         floor: raw calls in {floor}, 3 runs each, 64 bytes\n{floor_rows}\n\
         proxy put: 3 puts of new keys, one at a time, after 10 warm-up puts\n{put_rows}\n\
         calls of each class in one put\n{calls_rows}",
        dir = dir.path().display(),
        facts = facts(dir.path()),
        floor = floor.display(),
    );
    assert_eq!(String::from_utf8(out).unwrap(), expected);
}

/// Asserts that a hot tier that is down is an error that names the step, and that a hot tier that
/// refuses the entries of a put fails the put, naming it.
#[tokio::test]
async fn a_hot_tier_that_fails_is_an_error() {
    let a = args(Path::new("unused"), 1);
    let down = Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())));
    down.set_down(true);
    let error = puts(&a, &stepping(), down, Some(HOUR)).await.err().unwrap();
    assert!(
        matches!(
            error,
            Error::ReadPath {
                what: "write the format object",
                ..
            }
        ),
        "{error}"
    );

    let refusing = Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())));
    for _ in 0..50 {
        refusing.fail_next_on(
            Op::Put,
            "_entries/",
            TierError::Unavailable("no".to_owned()),
        );
    }
    let error = puts(&a, &stepping(), refusing, Some(HOUR))
        .await
        .err()
        .unwrap();
    assert!(
        matches!(error, Error::ReadPath { what: "put", .. }),
        "{error}"
    );
}

/// Asserts that a run over a directory that cannot hold the floor's files is an error, and the
/// partial text before it is the header and the file system.
#[tokio::test]
async fn a_floor_directory_that_does_not_exist_is_an_error() {
    let dir = scratch("readbench-hotput-nofloor");
    let a = args(dir.path(), 1);
    let mut out = Vec::new();
    let missing = dir.path().join("missing");
    let result = run_over(
        &a,
        stepping(),
        Arc::new(MemoryBackend::new()),
        &missing,
        None,
        &mut out,
    )
    .await;
    assert!(matches!(result, Err(Error::Io { what: "create", .. })));
    assert!(
        String::from_utf8(out)
            .unwrap()
            .starts_with("hot-put: 1 puts of 64 bytes in ")
    );
}

/// Asserts the refusals of the command line: no `--dir`, `--runs` that is not a number, `--runs 0`
/// (and nothing is made), and a directory whose `floor` is taken or that is a file.
#[tokio::test]
async fn the_flags_are_refused() {
    let dir = scratch("readbench-hotput-flags");
    let path = dir.path().display().to_string();
    let go = |args: Vec<String>| async move {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = crate::cli::run(&args, &mut out, &mut err).await;
        (code, String::from_utf8(err).unwrap())
    };
    let strings = |parts: &[&str]| parts.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();

    let (code, err) = go(strings(&["hot-put"])).await;
    assert_eq!(code, 2);
    assert!(err.contains("--dir"), "{err}");

    let (code, err) = go(vec![
        "hot-put".into(),
        "--dir".into(),
        path.clone(),
        "--runs".into(),
        "many".into(),
    ])
    .await;
    assert_eq!(code, 2);
    assert!(err.contains("invalid value 'many'"), "{err}");

    let (code, err) = go(vec![
        "hot-put".into(),
        "--dir".into(),
        path.clone(),
        "--runs".into(),
        "0".into(),
    ])
    .await;
    assert_eq!(code, 2);
    assert_eq!(err, "readbench: --runs must be at least 1\n");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    std::fs::create_dir(dir.path().join("floor")).unwrap();
    let (code, err) = go(vec![
        "hot-put".into(),
        "--dir".into(),
        path.clone(),
        "--runs".into(),
        "1".into(),
    ])
    .await;
    assert_eq!(code, 1);
    assert!(err.contains("create") && err.contains("floor"), "{err}");

    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let (code, err) = go(vec![
        "hot-put".into(),
        "--dir".into(),
        file.display().to_string(),
        "--runs".into(),
        "1".into(),
    ])
    .await;
    assert_eq!(code, 1);
    assert!(err.contains("create"), "{err}");
}

/// Runs the real thing with the real clock on a directory and prints the table to the error
/// stream, so that the output of the farm's test run shows real numbers. It asserts only the
/// names of the rows and their counts, never a time.
#[tokio::test]
#[expect(
    clippy::disallowed_macros,
    reason = "the table is the output of the farm's run of this test, not an operator message"
)]
async fn the_real_run_prints_its_table() {
    let dir = scratch("readbench-hotput-real");
    let a = HotPutArgs {
        size: 4096,
        ..args(dir.path(), 200)
    };
    let mut out = Vec::new();
    run(&a, MachineClock::shared(), &mut out).await.unwrap();
    let text = String::from_utf8(out).unwrap();
    eprintln!("{text}");
    let counts = |name: &str| -> Vec<String> {
        text.lines()
            .filter(|line| line.split_whitespace().next() == Some(name))
            .filter_map(|line| line.split_whitespace().nth(1).map(str::to_owned))
            .collect()
    };
    for floor in ["hard_link+fsync", "rename", "fsync"] {
        assert_eq!(counts(floor).len(), 1, "{floor}");
    }
    assert_eq!(counts("put"), ["200"]);
    // The class names are in the two tables of the proxy: the timings and the calls.
    for class in Class::ALL {
        assert_eq!(counts(class.name()).len(), 2, "{}", class.name());
    }
    assert_eq!(counts("hot-head")[0], "400");
    assert_eq!(counts("entry-create")[0], "200");
    assert_eq!(counts("entry-advance")[0], "200");
    assert_eq!(counts("cold-head")[0], "200");
    assert!(dir.path().join("hot").is_dir() && dir.path().join("floor").is_dir());
}
