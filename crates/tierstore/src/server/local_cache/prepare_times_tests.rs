//! The times of the provider's preparations on `/metricz`: both families typed and every step
//! shown at zero before any sample, in the order a preparation takes them; a sample in the first
//! bucket whose bound it is at or under (a bound itself included), one over the last bound in
//! `+Inf` alone; the sum to the millisecond; and each step and the whole apart.

use super::{BOUNDS_MS, PREPARE, PrepareTimes, STEP, Step};

/// The series of one histogram named `name`, with `label` (`step="turn"`, or empty), whose
/// cumulative buckets are `below` (one for each bound), whose count is `count` and whose sum is
/// `sum` seconds.
fn series(name: &str, label: &str, below: [u64; BOUNDS_MS.len()], count: u64, sum: &str) -> String {
    let les = [
        "0.001", "0.002", "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5",
        "10", "30", "60",
    ];
    let comma = if label.is_empty() { "" } else { "," };
    let mut text = String::new();
    for (le, below) in les.iter().zip(below) {
        text.push_str(&format!(
            "{name}_bucket{{{label}{comma}le=\"{le}\"}} {below}\n"
        ));
    }
    text.push_str(&format!(
        "{name}_bucket{{{label}{comma}le=\"+Inf\"}} {count}\n"
    ));
    let braced = if label.is_empty() {
        String::new()
    } else {
        format!("{{{label}}}")
    };
    text.push_str(&format!("{name}_sum{braced} {sum}\n"));
    text.push_str(&format!("{name}_count{braced} {count}\n"));
    text
}

/// The whole text for the whole's histogram `whole` and each step's `steps`, as `series` gives
/// them.
fn expected(whole: String, steps: [String; Step::ALL.len()]) -> String {
    let mut text = format!("# TYPE {PREPARE} histogram\n{whole}# TYPE {STEP} histogram\n");
    for step in steps {
        text.push_str(&step);
    }
    text
}

/// A histogram of no sample, of `step` (or the whole if none).
fn empty(step: Option<&str>) -> String {
    match step {
        Some(step) => series(STEP, &format!("step=\"{step}\""), [0; 15], 0, "0"),
        None => series(PREPARE, "", [0; 15], 0, "0"),
    }
}

/// Asserts the names, and the text before any sample: both families typed, the whole and every
/// step, in the order a preparation takes them, at zero.
#[test]
fn every_step_is_shown_at_zero_before_a_sample() {
    assert_eq!(PREPARE, "tierstore_prepare_seconds");
    assert_eq!(STEP, "tierstore_prepare_step_seconds");
    let names: Vec<&str> = Step::ALL.iter().map(|step| step.name()).collect();
    assert_eq!(
        names,
        [
            "turn",
            "sidecar",
            "list",
            "parse",
            "place",
            "size",
            "roots",
            "open",
            "open_admit",
            "open_holders",
            "open_turn",
            "open_packs",
        ]
    );
    let steps: Vec<String> = names.iter().map(|name| empty(Some(name))).collect();
    assert_eq!(
        PrepareTimes::default().render(),
        expected(empty(None), steps.try_into().expect("every step"))
    );
}

/// Asserts each sample lands in the first bucket whose bound it is at or under: 0 and 1 ms in the
/// first, 2 ms (a bound) in the second, 3 ms in the third, 60 s (the last bound) in the last, and
/// 60.001 s in `+Inf` alone; the sum is to the millisecond; the samples of a step are its own,
/// and the whole's apart from every step's.
#[test]
fn a_sample_is_in_the_first_bucket_at_or_over_it_and_each_family_apart() {
    let times = PrepareTimes::default();
    for ms in [0, 1, 2, 3, 60_000, 60_001] {
        times.step(Step::List, ms);
    }
    times.placed(25);
    let mut list = [0; 15];
    for (bucket, below) in list.iter_mut().enumerate() {
        *below = match bucket {
            0 => 2,
            1 => 3,
            2..=13 => 4,
            _ => 5,
        };
    }
    let mut whole = [1; 15];
    whole[..4].fill(0);
    let steps = [
        empty(Some("turn")),
        empty(Some("sidecar")),
        series(STEP, "step=\"list\"", list, 6, "120.007"),
        empty(Some("parse")),
        empty(Some("place")),
        empty(Some("size")),
        empty(Some("roots")),
        empty(Some("open")),
        empty(Some("open_admit")),
        empty(Some("open_holders")),
        empty(Some("open_turn")),
        empty(Some("open_packs")),
    ];
    assert_eq!(
        times.render(),
        expected(series(PREPARE, "", whole, 1, "0.025"), steps)
    );
}
