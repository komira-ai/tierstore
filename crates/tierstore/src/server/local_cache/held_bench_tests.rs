//! The store of the measurement (`server::local_cache::held_bench`): the sessions each entry is
//! held by, the holders its two reads find, one more session's hold and end, and the stores it
//! cannot make.
//!
//! Catches: a bench whose entries are held by fewer sessions than its shape says, or by a session
//! twice; a walk or a read of the kept bytes that misses a session; a late session that is counted
//! bytes it shares with the sessions of lower ids, or whose end leaves it held; a bench made in a
//! directory that cannot hold a store, with more descriptors than the process may open, or with
//! an entry the store refuses to open, that does not say so (or says it of another pack).

use tierstore_testkit::dir::TestDir;

use tierstore_fetch_api::entry::EntryError;

use super::{HeldBench, HeldBenchError, Shape, within_open_files};

/// Six entries of two groups, each held by two of three sessions.
const SMALL: Shape = Shape {
    entries: 6,
    sessions: 3,
    per_entry: 2,
    groups: 2,
};

#[test]
fn each_entry_is_held_by_its_share_of_the_sessions_in_turn() {
    assert_eq!(SMALL.sessions_of(0), vec![0, 1]);
    assert_eq!(SMALL.sessions_of(1), vec![2, 0]);
    assert_eq!(SMALL.sessions_of(2), vec![1, 2]);
    let more_than_there_are = Shape {
        per_entry: 5,
        ..SMALL
    };
    assert_eq!(more_than_there_are.sessions_of(4), vec![2, 0, 1]);
    let none = Shape {
        sessions: 0,
        ..SMALL
    };
    assert!(none.sessions_of(3).is_empty());
    assert_eq!(
        SMALL.descriptors(),
        6 * tierstore_entry::inproc::FDS_PER_ENTRY
    );
}

#[test]
fn a_bench_holds_its_entries_for_its_sessions_and_a_late_session_comes_and_goes() {
    let dir = TestDir::under(std::env::temp_dir(), "held-bench");
    let bench = HeldBench::build(dir.path(), SMALL, 4).expect("a bench");
    assert_eq!(bench.shape(), SMALL);
    assert!(format!("{bench:?}").contains("entries: 6"));
    // Session 2 holds entries 1, 2, 4 and 5, each with session 0 or 1: it is listed, and counted
    // nothing, so two sessions have bytes kept.
    assert_eq!((bench.walk(), bench.kept()), (3, 2));
    bench.hold_late(4).expect("the late hold");
    // The late session shares every group it holds with sessions of lower ids, the same.
    assert_eq!((bench.walk(), bench.kept()), (4, 2));
    assert_eq!(bench.end_late(10), 4);
    assert_eq!((bench.walk(), bench.kept()), (3, 2));
}

#[test]
fn a_bench_in_a_directory_that_cannot_hold_a_store_says_so() {
    let dir = TestDir::under(std::env::temp_dir(), "held-bench-file");
    let file = dir.path().join("a-file");
    std::fs::write(&file, b"not a directory").expect("a file");
    let refused = HeldBench::build(&file, SMALL, 1).expect_err("no store in a file");
    assert!(matches!(refused, HeldBenchError::Store(_)), "{refused}");
}

#[test]
fn more_descriptors_than_the_hard_limit_are_refused_with_the_numbers() {
    assert!(within_open_files(1_024, 1_024).is_ok());
    let refused = within_open_files(1_025, 1_024).expect_err("past the limit");
    assert_eq!(
        refused.to_string(),
        "the entries hold 1025 descriptors and the process may open 1024: raise its hard limit \
         of open files"
    );
}

#[test]
fn an_entry_the_store_refuses_to_open_is_named_with_the_stores_refusal() {
    let dir = TestDir::under(std::env::temp_dir(), "held-bench-too-large");
    // 2^28 groups of 16 cells is 2^32 cells, one more than a pack may have.
    let huge = Shape {
        entries: 1,
        sessions: 1,
        per_entry: 1,
        groups: 1 << 28,
    };
    let refused = HeldBench::build(dir.path(), huge, 2).unwrap_err();
    let text = refused.to_string();
    assert!(text.starts_with("an open of bench/00000000: "), "{text}");
    assert!(
        text.ends_with("a pack of 4503599627370496 bytes is too large"),
        "{text}"
    );
    assert!(
        matches!(
            &refused,
            HeldBenchError::Entry { what: "an open", source, .. }
                if matches!(**source, EntryError::TooLarge { size: 4_503_599_627_370_496, .. })
        ),
        "{refused:?}"
    );
}
