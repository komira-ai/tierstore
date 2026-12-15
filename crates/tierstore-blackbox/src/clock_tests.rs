//! The clock of the rig.

use super::*;

/// Asserts that the date a request is signed at is a date of this century in seconds, not the 0
/// of a clock before 1970.
#[test]
fn the_wall_clock_reads_seconds_since_1970() {
    // 2026-09-01T00:00:00Z.
    assert!(unix_seconds() >= 1_788_220_800);
}
