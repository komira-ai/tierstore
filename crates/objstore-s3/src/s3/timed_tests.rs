//! The buckets a request's time is counted in, and the operation a request is counted under.

use super::*;

fn key() -> ObjectKey {
    ObjectKey::new("k").unwrap()
}

fn q(pairs: &[&'static str]) -> Vec<(&'static str, String)> {
    pairs.iter().map(|name| (*name, String::new())).collect()
}

/// Asserts that a time is counted in the first bucket whose bound it does not pass (a time equal
/// to a bound in that bound's bucket, a nanosecond more in the next), that a time past every bound
/// is counted in the total alone, that the counts by bucket add up, and that the times add up to
/// the sum; and that the times of one operation are not another's.
#[test]
fn a_request_time_falls_in_the_first_bucket_whose_bound_it_does_not_pass() {
    let times = Times::default();
    let first = REQUEST_BOUNDS[0];
    let past = REQUEST_BOUNDS[REQUEST_BOUNDS.len() - 1] + Duration::from_nanos(1);
    for took in [first, first + Duration::from_nanos(1), past, Duration::ZERO] {
        times.record(RequestOp::Get, took);
    }
    times.record(RequestOp::Session, REQUEST_BOUNDS[4]);
    let get = times.of(RequestOp::Get);
    let mut at_most = [3; REQUEST_BOUNDS.len()];
    at_most[0] = 2;
    assert_eq!(
        get,
        OpTimes {
            at_most,
            count: 4,
            sum: first + first + Duration::from_nanos(1) + past,
        }
    );
    let session = times.of(RequestOp::Session);
    assert_eq!(session.at_most[3], 0);
    assert_eq!(session.at_most[4], 1);
    assert_eq!((session.count, session.sum), (1, REQUEST_BOUNDS[4]));
    assert_eq!(times.of(RequestOp::Put), OpTimes::default());
}

/// Asserts the outcome of each answer's status class and of no answer, and the name of each
/// outcome in the order of [`Outcome::ALL`].
#[test]
fn each_status_class_has_its_outcome() {
    use reqwest::StatusCode;
    let cases = [
        (None, Outcome::Failed),
        (Some(StatusCode::OK), Outcome::Success),
        (Some(StatusCode::PARTIAL_CONTENT), Outcome::Success),
        (Some(StatusCode::NOT_MODIFIED), Outcome::Redirect),
        (Some(StatusCode::NOT_FOUND), Outcome::ClientError),
        (Some(StatusCode::PRECONDITION_FAILED), Outcome::ClientError),
        (Some(StatusCode::SERVICE_UNAVAILABLE), Outcome::ServerError),
        (Some(StatusCode::SWITCHING_PROTOCOLS), Outcome::Other),
    ];
    for (status, outcome) in cases {
        assert_eq!(Outcome::of(status), outcome, "{status:?}");
    }
    let names = Outcome::ALL.map(Outcome::name);
    assert_eq!(names, ["2xx", "3xx", "4xx", "5xx", "other", "failed"]);
    for (at, outcome) in Outcome::ALL.into_iter().enumerate() {
        assert_eq!(outcome as usize, at);
    }
}

/// Asserts that the bounds rise, from a millisecond to a minute.
#[test]
fn the_bounds_rise_from_a_millisecond_to_a_minute() {
    assert!(REQUEST_BOUNDS.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(REQUEST_BOUNDS[0], Duration::from_millis(1));
    assert_eq!(
        REQUEST_BOUNDS[REQUEST_BOUNDS.len() - 1],
        Duration::from_secs(60)
    );
}

/// Asserts the operation each request of the store is counted under: a GET of an object, of the
/// bucket (a listing), a HEAD, a PUT, a DELETE, and every call of a multipart upload by its query
/// (`uploads` or `uploadId`, whatever the method), a POST without either among them.
#[test]
fn each_request_is_counted_under_its_operation() {
    let owned = key();
    let k = Some(&owned);
    let cases = [
        (Method::GET, k, q(&[]), RequestOp::Get),
        (
            Method::GET,
            None,
            q(&["list-type", "prefix"]),
            RequestOp::List,
        ),
        (Method::HEAD, k, q(&[]), RequestOp::Head),
        (Method::PUT, k, q(&[]), RequestOp::Put),
        (Method::PUT, None, q(&[]), RequestOp::Put),
        (Method::DELETE, k, q(&[]), RequestOp::Delete),
        (Method::POST, k, q(&["uploads"]), RequestOp::Multipart),
        (
            Method::PUT,
            k,
            q(&["partNumber", "uploadId"]),
            RequestOp::Multipart,
        ),
        (Method::POST, k, q(&["uploadId"]), RequestOp::Multipart),
        (Method::DELETE, k, q(&["uploadId"]), RequestOp::Multipart),
        (Method::GET, k, q(&["uploadId"]), RequestOp::Multipart),
        (Method::GET, None, q(&["uploads"]), RequestOp::Multipart),
        (Method::POST, k, q(&[]), RequestOp::Multipart),
    ];
    for (method, key, query, op) in cases {
        assert_eq!(
            RequestOp::of(&method, key, &query),
            op,
            "{method} {query:?}"
        );
    }
}

/// Asserts the name of each operation, in the order of [`RequestOp::ALL`].
#[test]
fn each_operation_has_its_name() {
    let names = RequestOp::ALL.map(RequestOp::name);
    let expected = [
        "get",
        "head",
        "put",
        "copy",
        "delete",
        "list",
        "multipart",
        "session",
    ];
    assert_eq!(names, expected);
    for (at, op) in RequestOp::ALL.into_iter().enumerate() {
        assert_eq!(op as usize, at);
    }
}
