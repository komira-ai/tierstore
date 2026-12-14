use super::*;
use crate::clock::StepClock;
use clap::Parser as _;
use tierstore_testkit::dir::TestDir;

#[derive(clap::Parser)]
struct Wrap {
    #[command(flatten)]
    held: Args,
}

/// The flags of the verb with `extra` after the two required ones.
fn args(extra: &[&str]) -> Args {
    let mut argv = vec!["held", "--out", "o", "--scratch", "s"];
    argv.extend_from_slice(extra);
    Wrap::parse_from(argv).held
}

/// A store of six entries, each held by two of three sessions, two groups each.
fn small(scratch: &Path, reads: &str) -> Args {
    let mut a = args(&[
        "--entries",
        "6",
        "--sessions",
        "3",
        "--per-entry",
        "2",
        "--groups",
        "2",
        "--threads",
        "2",
        "--late-packs",
        "4",
        "--reads",
        reads,
    ]);
    a.scratch = scratch.to_path_buf();
    a
}

#[test]
fn the_defaults_are_a_busy_nodes_store() {
    let a = args(&[]);
    assert_eq!(
        a.shape(),
        Shape {
            entries: 57_000,
            sessions: 200,
            per_entry: 8,
            groups: 4,
        }
    );
    assert_eq!((a.threads, a.reads, a.late_packs), (64, 20, 1_000));
}

#[test]
fn each_step_is_timed_on_the_store_and_the_store_is_removed() {
    let d = TestDir::under(std::env::temp_dir(), "held-verb");
    let clock = StepClock::new(Duration::from_millis(1), 1_000_000);
    let rows = verb(&small(d.path(), "3"), &clock).unwrap();
    let steps: Vec<(&str, &str, u64)> = rows
        .iter()
        .map(|r| (r.step.as_str(), r.locks.as_str(), r.found))
        .collect();
    assert_eq!(
        steps,
        vec![
            ("walk", "ledger, map of entries", 3),
            ("kept", "ledger", 2),
            ("hold", "ledger, map of entries", 4),
            ("end", "ledger, map of entries", 4),
        ]
    );
    for r in &rows {
        // The step clock moves 1 ms a read, and a step reads it twice.
        let ms = r.ms.unwrap();
        assert_eq!((ms.n, ms.p50, ms.max), (3, 1.0, 1.0), "{r:?}");
        assert_eq!((r.entries, r.sessions, r.per_entry, r.groups), (6, 3, 2, 2));
        assert_eq!(r.group_bytes, 16 << 20);
    }
    assert!(!d.path().join("held-run").exists());
    let md = tables(&rows)[0].markdown();
    assert!(
        md.contains("| walk | ledger, map of entries | 6 | 3 | 2 | 2 | 3 | 3 | 1.000 |"),
        "{md}"
    );
}

#[test]
fn no_read_summarises_nothing() {
    let d = TestDir::under(std::env::temp_dir(), "held-verb-none");
    let clock = StepClock::new(Duration::from_millis(1), 1_000_000);
    let rows = verb(&small(d.path(), "0"), &clock).unwrap();
    assert!(rows.iter().all(|r| r.ms.is_none()));
    let md = tables(&rows)[0].markdown();
    assert!(
        md.contains("| kept | ledger | 6 | 3 | 2 | 2 | 0 | 0 |  |"),
        "{md}"
    );
}

#[test]
fn a_store_that_cannot_be_made_is_an_error_and_leaves_nothing() {
    let d = TestDir::under(std::env::temp_dir(), "held-verb-file");
    let file = d.path().join("a-file");
    std::fs::write(&file, b"not a directory").unwrap();
    let clock = StepClock::new(Duration::from_millis(1), 1_000_000);
    let refused = verb(&small(&file, "1"), &clock).unwrap_err();
    assert!(refused.to_string().starts_with("the store: "), "{refused}");
}
