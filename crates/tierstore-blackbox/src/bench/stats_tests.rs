//! The percentiles, the rate and the lines of a row.

use super::*;

/// Asserts the nearest-rank percentile: the least value that the share of the values lie at or
/// below, whatever the order they came in, with a single value for every percentile.
#[test]
fn a_percentile_is_the_nearest_rank() {
    let ten: Vec<f64> = (1..=10).map(f64::from).collect();
    assert_eq!(percentile(&ten, 50.0), 5.0);
    assert_eq!(percentile(&ten, 90.0), 9.0);
    assert_eq!(percentile(&ten, 99.0), 10.0);
    assert_eq!(percentile(&ten, 0.0), 1.0);
    assert_eq!(percentile(&[7.0], 99.0), 7.0);
    let summary = Summary::of(&[9.0, 1.0, 5.0, 3.0, 7.0]).unwrap();
    assert_eq!(
        summary,
        Summary {
            n: 5,
            p50: 5.0,
            p90: 9.0,
            p99: 9.0,
            max: 9.0
        }
    );
    assert_eq!(Summary::of(&[]), None);
}

/// Asserts the milliseconds of a duration.
#[test]
fn a_duration_is_given_in_milliseconds() {
    assert_eq!(ms(Duration::from_micros(2500)), 2.5);
}

/// Asserts the line of a row: its fields in order with their decimals, the rate in MiB a second
/// over the wall time, and a rate of 0 for a wall time of 0.
#[test]
fn a_row_prints_its_fields_and_its_rate() {
    let mut row = Row {
        pass: "put-8m",
        arm: "node",
        summary: Summary::of(&[10.0, 20.0, 30.0, 40.0]).unwrap(),
        wall_ms: 1000.0,
        bytes: 32 << 20,
    };
    assert_eq!(row.mib_s(), 32.0);
    assert_eq!(
        row.to_string(),
        "ROW put-8m arm=node n=4 p50_ms=20.00 p90_ms=40.00 p99_ms=40.00 max_ms=40.00 wall_ms=1000.0 mib_s=32.0"
    );
    row.wall_ms = 0.0;
    assert_eq!(row.mib_s(), 0.0);
}

/// Asserts that the paired line holds the p50 of the per-pair difference, node less direct, and
/// that no pair gives no line.
#[test]
fn a_pair_line_holds_the_median_difference() {
    assert_eq!(
        pair_line("miss-8m", &[30.0, 25.0, 50.0], &[20.0, 20.0, 40.0]).unwrap(),
        "PAIR miss-8m n=3 node_minus_direct_p50_ms=10.00"
    );
    assert_eq!(pair_line("miss-8m", &[], &[]), None);
}
