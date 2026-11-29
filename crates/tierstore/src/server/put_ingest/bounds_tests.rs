//! The bounds of what the put ingest holds: the ledger's names, the queue of files waiting for a
//! put, and what a whole scan reads. Each test drives its path past the bound and asserts the
//! count held, by the structure and by the gauge, and what the caller is told at the bound.

use tierstore_testkit::dir::TestDir;

use super::bounds::Bounds;
use super::ledger::{FileId, Ledger, Verdict};
use super::names::JobDir;
use super::scan::scan_within;
use super::testing::{Bench, commit, sha};
use super::{Ended, MOST_PUTS, PutIngest, Run};
use crate::TreeDigest;

/// The directory of `build` and `job_name`.
fn dir(build: &str, job_name: &str) -> JobDir {
    JobDir::new(build, job_name).unwrap()
}

/// The digest of `text`.
fn digest(text: &str) -> TreeDigest {
    TreeDigest::of(text.as_bytes())
}

/// A ledger that holds at most `per_job` names of a directory and `names` in all.
fn ledger(per_job: usize, names: usize) -> Ledger {
    Ledger::within(&Bounds {
        per_job,
        names,
        ..Bounds::default()
    })
}

/// Asserts that a directory holds at most its bound of names in the ledger, declared and waiting
/// together: a declaration past it is not recorded (and counted), a file with no declaration past
/// it is told to wait (and counted), a name already held is still changed, another directory has
/// its own bound, and a name that goes frees its place.
#[test]
fn a_directory_holds_at_most_its_bound_of_names_in_the_ledger() {
    let mut ledger = ledger(3, 100);
    let d = dir("b1", "n1");
    for name in ["a", "b"] {
        assert!(!ledger.declare(&d, name, digest(name)));
    }
    assert_eq!(
        ledger.verdict(&(d.clone(), "c".to_owned()), 0),
        Verdict::Wait
    );
    assert_eq!(ledger.sizes(), (2, 1));
    assert_eq!(ledger.skipped(), 0);
    // The directory is full now: a declaration of a new name is not recorded.
    assert!(!ledger.declare(&d, "d", digest("d")));
    assert_eq!(ledger.sizes(), (2, 1));
    assert_eq!(ledger.skipped(), 1);
    // A committed file with no declaration, past the bound, waits and is not recorded.
    let late: FileId = (d.clone(), "e".to_owned());
    assert_eq!(ledger.verdict(&late, 0), Verdict::Wait);
    assert_eq!(ledger.sizes(), (2, 1));
    assert_eq!(ledger.skipped(), 2);
    // A name already held is changed in place, and its waiting file found.
    assert!(!ledger.declare(&d, "a", digest("a2")));
    assert!(ledger.declare(&d, "c", digest("c")));
    assert_eq!(ledger.sizes(), (3, 0));
    assert_eq!(ledger.skipped(), 2);
    // Another directory has its own bound.
    assert!(!ledger.declare(&dir("b1", "n2"), "a", digest("a")));
    assert_eq!(ledger.sizes(), (4, 0));
    // A name that goes frees its place.
    let id: FileId = (d.clone(), "a".to_owned());
    assert_eq!(ledger.verdict(&id, 0), Verdict::Store(digest("a2")));
    ledger.done(&id, true);
    assert!(!ledger.declare(&d, "d", digest("d")));
    assert_eq!(ledger.sizes(), (4, 0));
    assert_eq!(ledger.skipped(), 2);
}

/// Asserts that the ledger holds at most its bound of names over all directories, and that every
/// name it does not record is counted.
#[test]
fn the_ledger_holds_at_most_its_bound_of_names_over_all_directories() {
    let mut ledger = ledger(10, 5);
    for n in 0..40 {
        let d = dir("b1", &format!("n{n}"));
        let _ = ledger.declare(&d, "pack", sha(b"x"));
        let (declared, undeclared) = ledger.sizes();
        assert!(declared + undeclared <= 5, "{declared} {undeclared}");
    }
    assert_eq!(ledger.sizes(), (5, 0));
    assert_eq!(ledger.skipped(), 35);
    let id: FileId = (dir("b1", "n39"), "other".to_owned());
    assert_eq!(ledger.verdict(&id, 0), Verdict::Wait);
    assert_eq!(ledger.sizes(), (5, 0));
    assert_eq!(ledger.skipped(), 36);
}

/// Asserts that, with every put slot taken, the queue holds at most its bound of files, that the
/// files past it are counted on the gauge and left on disk (none removed), and that a file
/// already queued is not counted again.
#[tokio::test]
async fn the_queue_holds_at_most_its_bound_while_every_put_is_running() {
    let bench = Bench::new("ingest-bound-queue");
    let bounds = Bounds {
        queued: 4,
        ..Bounds::default()
    };
    let ingest = PutIngest::new(bench.cache.clone(), bench.root.clone()).within(bounds);
    let mut run = Run::new(&ingest, Ledger::within(&bounds));
    for _ in 0..MOST_PUTS {
        let _ = run.puts.spawn(std::future::pending::<Ended>());
    }
    let job = bench.job("b1", "n1");
    let ids: Vec<FileId> = (0..10)
        .map(|n| {
            let name = format!("pack{n}");
            commit(&job, &name, b"bytes", sha(b"bytes"));
            (dir("b1", "n1"), name)
        })
        .collect();
    for id in &ids {
        run.consider(id.clone());
        assert!(run.queue.len() <= 4);
    }
    // The same file again is queued once.
    run.consider(ids[0].clone());
    let gauges = bench.cache.ingest_gauges();
    assert_eq!(run.queue.len(), 4);
    assert_eq!(gauges.queue(), (4, 6));
    assert!(
        ids.iter().all(|(_, name)| job.join(name).exists()),
        "no file is removed"
    );
    // The metrics text names the same sizes.
    let text = bench.cache.metrics();
    assert!(text.contains("\ntierstore_put_ingest_queued 4\n"), "{text}");
    assert!(
        text.contains("\ntierstore_put_ingest_queue_full_total 6\n"),
        "{text}"
    );
}

/// Asserts that a whole scan holds at most its bound of directories, of the names of one
/// directory and of names in all, and says it stopped.
#[test]
fn a_scan_stops_at_its_bounds_and_says_so() {
    let dir_root = TestDir::under(std::env::temp_dir(), "ingest-bound-scan");
    let root = dir_root.path();
    for n in 1..=5 {
        std::fs::create_dir_all(root.join(format!("cas/b/b1/n{n}"))).unwrap();
    }
    let all = scan_within(root, &Bounds::default());
    assert!(!all.truncated);
    assert_eq!(all.jobs.len(), 5);

    // Directories: a build and its jobs count together.
    let found = scan_within(
        root,
        &Bounds {
            dirs: 3,
            ..Bounds::default()
        },
    );
    assert!(found.truncated);
    assert_eq!(found.jobs.len() + found.builds.len(), 3);

    // The names of one directory.
    let crowded = root.join("cas/b/b1/n1");
    for n in 0..10 {
        std::fs::write(crowded.join(format!("pack{n}")), b"x").unwrap();
    }
    let found = scan_within(
        root,
        &Bounds {
            per_job: 4,
            ..Bounds::default()
        },
    );
    assert!(found.truncated);
    let job = &found.jobs[&dir("b1", "n1")];
    assert_eq!(job.committed.len() + job.declared.len(), 4);

    // The names in all.
    for n in 2..=3 {
        for m in 0..3 {
            std::fs::write(root.join(format!("cas/b/b1/n{n}/pack{m}")), b"x").unwrap();
        }
    }
    let found = scan_within(
        root,
        &Bounds {
            names: 6,
            ..Bounds::default()
        },
    );
    assert!(found.truncated);
    let held: usize = found
        .jobs
        .values()
        .map(|job| job.committed.len() + job.declared.len())
        .sum();
    assert_eq!(held, 6);
}

/// Asserts that a whole scan that stopped at its bound forgets nothing of the ledger (a directory
/// it did not read keeps its declarations), counts itself and the directories it held on the
/// gauges, and that a complete scan after it forgets the directory that is gone.
#[tokio::test]
async fn a_truncated_scan_forgets_nothing_of_the_ledger() {
    let bench = Bench::new("ingest-bound-truncated");
    for n in 1..=4 {
        let _ = bench.job("b1", &format!("n{n}"));
    }
    let cut = PutIngest::new(bench.cache.clone(), bench.root.clone()).within(Bounds {
        dirs: 3,
        ..Bounds::default()
    });
    let mut run = Run::new(&cut, Ledger::default());
    let gone = dir("b9", "n9");
    let _ = run.ledger.declare(&gone, "pack", sha(b"a"));
    run.scan().await;
    assert_eq!(run.ledger.sizes(), (1, 0));
    let gauges = bench.cache.ingest_gauges();
    assert_eq!(gauges.scan(), (3, 1));
    assert_eq!(gauges.ledger(), (1, 0, 0));

    let ledger = std::mem::take(&mut run.ledger);
    let whole = PutIngest::new(bench.cache.clone(), bench.root.clone());
    let mut run = Run::new(&whole, ledger);
    run.scan().await;
    assert_eq!(run.ledger.sizes(), (0, 0));
    assert_eq!(gauges.scan(), (5, 1));
    assert_eq!(gauges.ledger(), (0, 0, 0));
}
