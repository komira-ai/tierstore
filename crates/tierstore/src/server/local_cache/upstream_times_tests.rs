//! The text of the times of the upstream's client on `/metricz`: the wait in full, the wait of
//! each class in full, the series of each operation and outcome that has requests and of no
//! other, and an upstream that is not an S3 store.

use super::*;

/// The times of `samples` (in milliseconds), as the pools count them: each in the first bucket
/// whose bound it does not pass.
fn times(samples: &[u64]) -> OpTimes {
    let mut times = OpTimes::default();
    for millis in samples {
        let took = Duration::from_millis(*millis);
        let first = REQUEST_BOUNDS.iter().take_while(|b| took > **b).count();
        for at_most in &mut times.at_most[first..] {
            *at_most += 1;
        }
        times.count += 1;
        times.sum += took;
    }
    times
}

/// The bounds of the buckets as the text writes them, `+Inf` last.
const LE: [&str; 20] = [
    "0.001", "0.002", "0.003", "0.005", "0.007", "0.01", "0.015", "0.02", "0.025", "0.05", "0.1",
    "0.25", "0.5", "1", "2.5", "5", "10", "30", "60", "+Inf",
];

/// The lines of the wait of `class` when no request of it took a connection: every bucket, the
/// sum and the count at 0.
fn no_wait_of(class: &str) -> String {
    let name = "tierstore_upstream_class_connection_wait_seconds";
    let mut lines: String = LE
        .iter()
        .map(|le| format!("{name}_bucket{{class=\"{class}\",le=\"{le}\"}} 0\n"))
        .collect();
    lines.push_str(&format!(
        "{name}_sum{{class=\"{class}\"}} 0\n{name}_count{{class=\"{class}\"}} 0\n"
    ));
    lines
}

/// Asserts the text of the waits in full, word for word, for two requests, one of demand that
/// found a connection free and one of metadata that waited 2 s: the wait in all, unlabelled, and
/// the wait of each class, labelled, prepare and background at 0; with no answer or held time
/// yet, the other two families show their `# TYPE` lines alone.
#[test]
fn the_wait_is_a_histogram_of_every_request_that_took_a_connection() {
    let shown = Shown {
        wait: times(&[0, 2_000]),
        class_waits: [times(&[2_000]), times(&[0]), times(&[]), times(&[])],
        ..Shown::default()
    };
    let b = "tierstore_upstream_connection_wait_seconds_bucket";
    let c = "tierstore_upstream_class_connection_wait_seconds_bucket";
    let m = "class=\"metadata\"";
    let d = "class=\"demand\"";
    assert_eq!(
        text(&shown),
        format!(
            "# TYPE tierstore_upstream_connection_wait_seconds histogram\n\
             {b}{{le=\"0.001\"}} 1\n{b}{{le=\"0.002\"}} 1\n{b}{{le=\"0.003\"}} 1\n\
             {b}{{le=\"0.005\"}} 1\n{b}{{le=\"0.007\"}} 1\n{b}{{le=\"0.01\"}} 1\n\
             {b}{{le=\"0.015\"}} 1\n{b}{{le=\"0.02\"}} 1\n{b}{{le=\"0.025\"}} 1\n\
             {b}{{le=\"0.05\"}} 1\n{b}{{le=\"0.1\"}} 1\n{b}{{le=\"0.25\"}} 1\n\
             {b}{{le=\"0.5\"}} 1\n{b}{{le=\"1\"}} 1\n{b}{{le=\"2.5\"}} 2\n{b}{{le=\"5\"}} 2\n\
             {b}{{le=\"10\"}} 2\n{b}{{le=\"30\"}} 2\n{b}{{le=\"60\"}} 2\n{b}{{le=\"+Inf\"}} 2\n\
             tierstore_upstream_connection_wait_seconds_sum 2\n\
             tierstore_upstream_connection_wait_seconds_count 2\n\
             # TYPE tierstore_upstream_class_connection_wait_seconds histogram\n\
             {c}{{{m},le=\"0.001\"}} 0\n{c}{{{m},le=\"0.002\"}} 0\n{c}{{{m},le=\"0.003\"}} 0\n\
             {c}{{{m},le=\"0.005\"}} 0\n{c}{{{m},le=\"0.007\"}} 0\n{c}{{{m},le=\"0.01\"}} 0\n\
             {c}{{{m},le=\"0.015\"}} 0\n{c}{{{m},le=\"0.02\"}} 0\n{c}{{{m},le=\"0.025\"}} 0\n\
             {c}{{{m},le=\"0.05\"}} 0\n{c}{{{m},le=\"0.1\"}} 0\n{c}{{{m},le=\"0.25\"}} 0\n\
             {c}{{{m},le=\"0.5\"}} 0\n{c}{{{m},le=\"1\"}} 0\n{c}{{{m},le=\"2.5\"}} 1\n\
             {c}{{{m},le=\"5\"}} 1\n{c}{{{m},le=\"10\"}} 1\n{c}{{{m},le=\"30\"}} 1\n\
             {c}{{{m},le=\"60\"}} 1\n{c}{{{m},le=\"+Inf\"}} 1\n\
             tierstore_upstream_class_connection_wait_seconds_sum{{{m}}} 2\n\
             tierstore_upstream_class_connection_wait_seconds_count{{{m}}} 1\n\
             {c}{{{d},le=\"0.001\"}} 1\n{c}{{{d},le=\"0.002\"}} 1\n{c}{{{d},le=\"0.003\"}} 1\n\
             {c}{{{d},le=\"0.005\"}} 1\n{c}{{{d},le=\"0.007\"}} 1\n{c}{{{d},le=\"0.01\"}} 1\n\
             {c}{{{d},le=\"0.015\"}} 1\n{c}{{{d},le=\"0.02\"}} 1\n{c}{{{d},le=\"0.025\"}} 1\n\
             {c}{{{d},le=\"0.05\"}} 1\n{c}{{{d},le=\"0.1\"}} 1\n{c}{{{d},le=\"0.25\"}} 1\n\
             {c}{{{d},le=\"0.5\"}} 1\n{c}{{{d},le=\"1\"}} 1\n{c}{{{d},le=\"2.5\"}} 1\n\
             {c}{{{d},le=\"5\"}} 1\n{c}{{{d},le=\"10\"}} 1\n{c}{{{d},le=\"30\"}} 1\n\
             {c}{{{d},le=\"60\"}} 1\n{c}{{{d},le=\"+Inf\"}} 1\n\
             tierstore_upstream_class_connection_wait_seconds_sum{{{d}}} 0\n\
             tierstore_upstream_class_connection_wait_seconds_count{{{d}}} 1\n\
             {prepare}{background}\
             # TYPE tierstore_upstream_request_seconds histogram\n\
             # TYPE tierstore_upstream_connection_held_seconds histogram\n",
            prepare = no_wait_of("prepare"),
            background = no_wait_of("background"),
        )
    );
}

/// Asserts that each operation and outcome with requests has its series, labelled, and no other:
/// a GET answered 2xx in 50 ms and a HEAD answered 4xx in 3 ms; a GET that held its connection
/// 40 s, past the bound of 30 s.
#[test]
fn each_operation_and_outcome_with_requests_has_its_series() {
    let shown = Shown {
        wait: times(&[0, 0]),
        answers: vec![
            (RequestOp::Get, Outcome::Success, times(&[50])),
            (RequestOp::Head, Outcome::ClientError, times(&[3])),
        ],
        held: vec![(RequestOp::Get, times(&[40_000]))],
        ..Shown::default()
    };
    let text = text(&shown);
    for line in [
        "tierstore_upstream_request_seconds_bucket{op=\"get\",outcome=\"2xx\",le=\"0.025\"} 0\n",
        "tierstore_upstream_request_seconds_bucket{op=\"get\",outcome=\"2xx\",le=\"0.05\"} 1\n",
        "tierstore_upstream_request_seconds_sum{op=\"get\",outcome=\"2xx\"} 0.05\n",
        "tierstore_upstream_request_seconds_count{op=\"get\",outcome=\"2xx\"} 1\n",
        "tierstore_upstream_request_seconds_bucket{op=\"head\",outcome=\"4xx\",le=\"0.003\"} 1\n",
        "tierstore_upstream_request_seconds_count{op=\"head\",outcome=\"4xx\"} 1\n",
        "tierstore_upstream_connection_held_seconds_bucket{op=\"get\",le=\"30\"} 0\n",
        "tierstore_upstream_connection_held_seconds_bucket{op=\"get\",le=\"60\"} 1\n",
        "tierstore_upstream_connection_held_seconds_sum{op=\"get\"} 40\n",
        "tierstore_upstream_connection_held_seconds_count{op=\"get\"} 1\n",
    ] {
        assert!(text.contains(line), "{line} in {text}");
    }
    let labelled = text.lines().filter(|line| line.contains("op=\"")).count();
    assert_eq!(labelled, 3 * (REQUEST_BOUNDS.len() + 3), "{text}");
}

/// Asserts that an upstream that is not an S3 store shows the four families, the waits in all and
/// of each class at 0, and no operation.
#[test]
fn an_upstream_that_is_not_s3_shows_the_families_and_a_wait_of_none() {
    let text = render(None);
    assert_eq!(
        text.lines().filter(|l| l.starts_with("# TYPE")).count(),
        4,
        "{text}"
    );
    let series: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
    assert_eq!(series.len(), 5 * (REQUEST_BOUNDS.len() + 3), "{text}");
    assert!(
        series.iter().all(|line| {
            (line.starts_with("tierstore_upstream_connection_wait_seconds")
                || line.starts_with("tierstore_upstream_class_connection_wait_seconds"))
                && line.ends_with(" 0")
        }),
        "{text}"
    );
    for class in ["metadata", "demand", "prepare", "background"] {
        assert!(text.contains(&no_wait_of(class)), "{class} in {text}");
    }
}

/// Asserts that the times of a store's pools reach the families as they are: a store that has
/// sent nothing shows a wait of none and no operation.
#[test]
fn the_times_of_a_client_are_shown_as_they_are() {
    let config = objstore_s3::s3::S3Config {
        endpoint: "http://192.0.2.1:9300".to_owned(),
        region: "us-east-1".to_owned(),
        bucket: "tierstore".to_owned(),
        addressing: objstore_s3::s3::Addressing::Path,
        ca_pem: None,
        credentials: objstore_s3::s3::Credentials::new("k", "s"),
        capabilities: objstore_s3::Capabilities::default(),
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(60),
        min_body_rate: None,
    };
    let store = objstore_s3::s3::S3Store::new(config).unwrap();
    let text = render(Some(&store.connections()));
    assert!(
        text.contains("tierstore_upstream_connection_wait_seconds_count 0\n"),
        "{text}"
    );
    for class in ["metadata", "demand", "prepare", "background"] {
        assert!(text.contains(&no_wait_of(class)), "{class} in {text}");
    }
    assert!(!text.contains("op=\""), "{text}");
}
