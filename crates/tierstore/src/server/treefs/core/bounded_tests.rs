//! The bounds of the core's maps: the directories known and the read counts kept stay at their
//! bounds and say each clear.

use super::{KnownDirs, ReadCounts};

/// Asserts that the directories known never pass the bound: the directory that would pass it
/// clears the map and is its only entry, each clear is counted, a directory already known is
/// kept without a clear, and a directory noted again has its new path.
#[test]
fn known_dirs_stay_at_the_bound_and_count_each_clear() {
    let dirs = KnownDirs::default();
    dirs.limit_to(4);
    for ino in 0..12_u64 {
        dirs.note(ino, format!("a/{ino}"));
        assert!(dirs.len() <= 4, "{} directories after {ino}", dirs.len());
    }
    // 12 directories into a map of 4: cleared before the 5th and the 9th.
    assert_eq!(dirs.cleared(), 2);
    assert_eq!(dirs.len(), 4);
    assert_eq!(dirs.get(11), Some("a/11".to_owned()));
    assert_eq!(dirs.get(3), None);

    dirs.note(11, "b/11".to_owned());
    dirs.note_if_new(11, "c/11");
    assert_eq!(dirs.get(11), Some("b/11".to_owned()));
    assert_eq!(dirs.cleared(), 2);
    dirs.note_if_new(20, "c/20");
    assert_eq!(dirs.cleared(), 3);
    assert_eq!(dirs.len(), 1);
    assert_eq!(dirs.get(20), Some("c/20".to_owned()));
}

/// Asserts that the read counts never pass the bound, count each clear, count a tree read twice
/// before a clear as read twice, and say a tree whose count was cleared as read once.
#[test]
fn read_counts_stay_at_the_bound_and_a_cleared_tree_counts_from_one() {
    let counts = ReadCounts::default();
    counts.limit_to(4);
    assert_eq!((counts.add(1), counts.add(1)), (1, 2));
    for number in 2..=12_u64 {
        let _ = counts.add(number);
        assert!(counts.len() <= 4, "{} counts after {number}", counts.len());
    }
    assert_eq!(counts.cleared(), 2);
    // At the bound, a tree the map counts already is counted on, and nothing is cleared.
    assert_eq!(counts.len(), 4);
    assert_eq!(counts.add(12), 2);
    assert_eq!(counts.cleared(), 2);
    assert_eq!(counts.get(1), 0);
    assert_eq!(counts.add(1), 1);
    assert_eq!(counts.add(1), 2);
}
