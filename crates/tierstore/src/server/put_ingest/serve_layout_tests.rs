//! The put ingest over the layout its prefixes make: a file in the directory of a prefix and one in
//! a put directory below a job's are stored, under other prefixes what is outside them is never
//! touched, and an abandoned put directory goes with what it holds but the put directories under
//! it, deepest first, never taking the directory of a prefix.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::UNIX_EPOCH;

use tierstore_testkit::dir::TestDir;

use super::testing::{Bench, commit, sha};
use super::{ABANDONED_MS, GRACE_MS, Report};

/// Sets the time the directory `dir` was last changed to the epoch.
fn set_epoch(dir: &Path) {
    let epoch = UNIX_EPOCH + std::time::Duration::from_secs(1);
    std::fs::File::open(dir)
        .unwrap()
        .set_modified(epoch)
        .unwrap();
}

/// The time the directory `dir` was last changed, in milliseconds since the epoch.
fn changed(dir: &Path) -> u64 {
    let changed = std::fs::metadata(dir).unwrap().modified().unwrap();
    u64::try_from(changed.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// The clock's milliseconds a day after the last change of every put directory under the prefix
/// `cas/b/` of `bench`'s root: each is abandoned then.
fn a_day_after_all(bench: &Bench) -> u64 {
    let mut last = 0;
    let mut dirs = vec![bench.root.join("cas/b")];
    while let Some(dir) = dirs.pop() {
        last = last.max(changed(&dir));
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    last + ABANDONED_MS + 1000
}

/// The reports of the ingest's start, up to and with `Watching`, that are not of a scan.
async fn reports_of_the_start(bench: &mut Bench) -> Vec<Report> {
    let mut reports = Vec::new();
    loop {
        match bench.next().await {
            Report::Watching => return reports,
            Report::Scanned => {}
            report => reports.push(report),
        }
    }
}

/// Asserts that a file committed directly in the directory of the prefix, `cas/b`, which the put
/// directory of Linux takes as a put directory too, is stored under `cas/b/<name>`, and that the
/// directory, emptied, is kept.
#[tokio::test]
async fn a_file_in_the_directory_of_the_prefix_is_stored_and_the_directory_kept() {
    let mut bench = Bench::new("ingest-layout-prefix-dir");
    let dir = bench.root.join("cas/b");
    std::fs::create_dir_all(&dir).unwrap();
    bench.start().await;
    let bytes = b"in the prefix's directory".to_vec();
    commit(&dir, "pack", &bytes, sha(&bytes));
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/pack".to_owned(),
            created: true
        }
    );
    assert_eq!(bench.object("cas/b/pack").await, Some(bytes));
    assert!(!dir.join("pack").exists());
    assert!(dir.is_dir());
    bench.stop().await;
}

/// Asserts that a file committed in a put directory two below a job's directory,
/// `cas/b/b1/n1/sub/deeper`, is stored under its path, and that its emptied directory is removed
/// while the directories above it are kept.
#[tokio::test]
async fn a_file_below_a_jobs_directory_is_stored_and_its_emptied_directory_removed() {
    let mut bench = Bench::new("ingest-layout-nested");
    let job = bench.job("b1", "n1");
    let deeper = job.join("sub/deeper");
    std::fs::create_dir_all(&deeper).unwrap();
    bench.start().await;
    let bytes = b"below the job's directory".to_vec();
    commit(&deeper, "pack", &bytes, sha(&bytes));
    let key = "cas/b/b1/n1/sub/deeper/pack";
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: key.to_owned(),
            created: true
        }
    );
    assert_eq!(bench.object(key).await, Some(bytes));
    assert!(!deeper.exists());
    assert!(job.join("sub").is_dir());
    bench.stop().await;
}

/// Asserts that, under the prefix `data/in/`, a pack committed in `data/in/x/y/z` is stored under
/// its path, and that a committed undeclared file in `cas/b/b1/n1`, outside the prefix, in a
/// directory last changed at the epoch, is never refused, removed or abandoned, past the grace and
/// a day.
#[tokio::test]
async fn under_other_prefixes_what_is_outside_them_is_never_touched() {
    let mut bench = Bench::new("ingest-layout-other-prefix");
    bench.prefixes = vec!["data/in/".to_owned()];
    let outside = bench.job("b1", "n1");
    std::fs::write(outside.join("pack"), b"outside").unwrap();
    set_epoch(&outside);
    let inside = bench.root.join("data/in/x/y/z");
    std::fs::create_dir_all(&inside).unwrap();
    bench.start().await;
    let bytes = b"inside the prefix".to_vec();
    commit(&inside, "pack", &bytes, sha(&bytes));
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "data/in/x/y/z/pack".to_owned(),
            created: true
        }
    );
    bench
        .clock
        .set(changed(&bench.root.join("data/in/x")) + GRACE_MS);
    std::fs::create_dir(bench.root.join("data/in/mark")).unwrap();
    bench.wait(|report| *report == Report::Scanned).await;
    assert!(bench.quiet());
    assert!(outside.join("pack").exists());
    assert_eq!(bench.object("cas/b/b1/n1/pack").await, None);
    bench.stop().await;
}

/// Asserts that an abandoned put directory with a younger put directory under it loses its own
/// files but keeps that directory, and is kept with it: nothing is reported abandoned.
#[tokio::test]
async fn an_abandoned_directory_keeps_a_younger_put_directory_under_it() {
    let mut bench = Bench::new("ingest-layout-young-child");
    let job = bench.job("b1", "n1");
    let young = job.join("sub");
    std::fs::create_dir(&young).unwrap();
    std::fs::write(young.join("live.part"), b"being written").unwrap();
    std::fs::write(job.join("stale.part"), b"never committed").unwrap();
    set_epoch(&job);
    bench.clock.set(changed(&young) + 1000);
    bench.spawn_on(bench.cache.clone());
    assert_eq!(reports_of_the_start(&mut bench).await, []);
    assert!(!job.join("stale.part").exists());
    assert!(young.join("live.part").exists());
    bench.stop().await;
}

/// Asserts that abandoned put directories nested in each other all go in one scan, deepest first,
/// each reported, with what they hold that is no put directory (a `.part` file, a link, whose
/// target is kept, and a directory whose name is not a component, with its file); and that the
/// directory of the prefix, as old, is kept.
#[tokio::test]
async fn nested_abandoned_directories_go_deepest_first_in_one_scan() {
    let mut bench = Bench::new("ingest-layout-nested-abandoned");
    let job = bench.job("b1", "n1");
    let sub = job.join("sub");
    std::fs::create_dir_all(sub.join("has space")).unwrap();
    std::fs::write(sub.join("has space/file"), b"x").unwrap();
    std::fs::write(sub.join("x.part"), b"never committed").unwrap();
    let elsewhere = TestDir::under(std::env::temp_dir(), "ingest-layout-link-target");
    let target = elsewhere.path().join("target");
    std::fs::write(&target, b"kept").unwrap();
    std::os::unix::fs::symlink(&target, job.join("link")).unwrap();
    bench.clock.set(a_day_after_all(&bench));
    bench.spawn_on(bench.cache.clone());
    let abandoned = |dir: &str| Report::Abandoned { dir: dir.into() };
    assert_eq!(
        reports_of_the_start(&mut bench).await,
        [
            abandoned("cas/b/b1/n1/sub"),
            abandoned("cas/b/b1/n1"),
            abandoned("cas/b/b1"),
        ]
    );
    assert!(!bench.root.join("cas/b/b1").exists());
    assert!(bench.root.join("cas/b").is_dir());
    assert!(target.exists());
    bench.stop().await;
}

/// Asserts that an abandoned put directory whose files cannot be removed (it is mode 0555) keeps
/// them and is kept, not reported, and that the ingest goes on. Skipped, with its reason said,
/// where the modes do not bind (a process that is root).
#[tokio::test]
async fn an_abandoned_directory_whose_files_cannot_be_removed_keeps_them() {
    let mut bench = Bench::new("ingest-layout-stuck-files");
    let job = bench.job("b1", "n1");
    std::fs::write(job.join("stale.part"), b"never committed").unwrap();
    std::fs::set_permissions(&job, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(job.join("probe"), b"x").is_ok() {
        tracing::warn!("skipped: this user can write in a directory of mode 0555");
        std::fs::set_permissions(&job, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    bench.clock.set(a_day_after_all(&bench));
    bench.spawn_on(bench.cache.clone());
    assert_eq!(reports_of_the_start(&mut bench).await, []);
    assert!(job.join("stale.part").exists());
    std::fs::set_permissions(&job, std::fs::Permissions::from_mode(0o755)).unwrap();
    bench.stop().await;
}
