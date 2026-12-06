//! What the file system reports of the commits of its put directory, as the cache counts and
//! renders it: the families at zero before any report, and a commit counted under its outcome
//! with each of its parts in the bucket of its span.

use super::{CommitOutcome, PutCommit};
use crate::server::local_cache::testing::Rig;

/// The lines of the cache's `/metricz` text that hold `name`.
fn lines(rig: &Rig, name: &str) -> Vec<String> {
    rig.cache
        .metrics()
        .lines()
        .filter(|line| line.contains(name))
        .map(str::to_owned)
        .collect()
}

/// The value of the series `series` in the cache's text.
fn value(rig: &Rig, series: &str) -> String {
    let prefix = format!("{series} ");
    rig.cache
        .metrics()
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_owned))
        .unwrap_or_else(|| panic!("no {series}"))
}

/// Asserts that before any report both families have their `# TYPE` lines and a count of each
/// outcome (and part) at zero, in the order they are rendered.
#[test]
fn the_families_are_at_zero_before_a_report() {
    let rig = Rig::new("commits-none");
    let typed = lines(&rig, "# TYPE tierstore_fs_put_commit");
    assert_eq!(
        typed,
        [
            "# TYPE tierstore_fs_put_commit_seconds histogram",
            "# TYPE tierstore_fs_put_commit_part_seconds histogram",
        ]
    );
    let counts: Vec<String> = lines(&rig, "tierstore_fs_put_commit")
        .into_iter()
        .filter(|line| line.contains("_count{"))
        .collect();
    let mut want = Vec::new();
    for outcome in ["ok", "failed"] {
        want.push(format!(
            "tierstore_fs_put_commit_seconds_count{{outcome=\"{outcome}\"}} 0"
        ));
    }
    for part in ["wait", "hash", "upload", "record"] {
        for outcome in ["ok", "failed"] {
            want.push(format!(
                "tierstore_fs_put_commit_part_seconds_count{{part=\"{part}\",outcome=\"{outcome}\"}} 0"
            ));
        }
    }
    assert_eq!(counts, want);
}

/// Asserts that a commit is counted under its outcome, in the bucket of its span, with its sum in
/// seconds, and each of its parts under the part's label in the bucket of its own span: a commit of
/// 300 ms (no wait, 20 ms of hash, 270 ms of upload, 10 ms of record) and a failed one of 7 ms.
/// Catches parts rendered in the wrong order or under the other outcome.
#[test]
fn a_commit_is_counted_with_its_parts_under_its_outcome() {
    let rig = Rig::new("commits-one");
    rig.cache.put_committed(PutCommit {
        outcome: CommitOutcome::Ok,
        ms: 300,
        parts: [0, 20, 270, 10],
    });
    rig.cache.put_committed(PutCommit {
        outcome: CommitOutcome::Failed,
        ms: 7,
        parts: [0, 1, 5, 1],
    });
    let commit = "tierstore_fs_put_commit_seconds";
    assert_eq!(
        value(&rig, &format!("{commit}_count{{outcome=\"ok\"}}")),
        "1"
    );
    assert_eq!(
        value(&rig, &format!("{commit}_sum{{outcome=\"ok\"}}")),
        "0.3"
    );
    let ok = format!("{commit}_bucket{{outcome=\"ok\",");
    assert_eq!(value(&rig, &format!("{ok}le=\"0.25\"}}")), "0");
    assert_eq!(value(&rig, &format!("{ok}le=\"0.5\"}}")), "1");
    assert_eq!(
        value(&rig, &format!("{commit}_count{{outcome=\"failed\"}}")),
        "1"
    );
    let part = "tierstore_fs_put_commit_part_seconds";
    let sum = |name: &str, outcome: &str| {
        value(
            &rig,
            &format!("{part}_sum{{part=\"{name}\",outcome=\"{outcome}\"}}"),
        )
    };
    assert_eq!(sum("wait", "ok"), "0");
    assert_eq!(sum("hash", "ok"), "0.02");
    assert_eq!(sum("upload", "ok"), "0.27");
    assert_eq!(sum("record", "ok"), "0.01");
    assert_eq!(sum("upload", "failed"), "0.005");
    let upload = format!("{part}_bucket{{part=\"upload\",outcome=\"ok\",");
    assert_eq!(value(&rig, &format!("{upload}le=\"0.25\"}}")), "0");
    assert_eq!(value(&rig, &format!("{upload}le=\"0.5\"}}")), "1");
}
