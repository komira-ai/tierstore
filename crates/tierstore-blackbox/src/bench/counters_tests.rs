//! The series of `/metricz` the bench reports, and their change.

use super::*;

const TEXT: &str = r#"# HELP tierstore_cache_hits_total hits
# TYPE tierstore_cache_hits_total counter
tierstore_cache_hits_total{tier="local"} 12
tierstore_cache_misses_total 3
tierstore_s3_requests_total{op="get",status="200"} 7.5
tierstore_s3_request_seconds_bucket{le="0.1"} 4
tierstore_s3_request_seconds_sum 1.25
tierstore_fetch_upstream_bytes 100
tierstore_provider_preparing 0
tierstore_cache_nothing notanumber
justaword
"#;

/// Asserts which lines are series the bench reports: the cache's, the S3 front's and any whose
/// name has the upstream, with their labels in the key; not another family, a bucket, a comment, a
/// value that is no number or a line of one word.
#[test]
fn only_the_reported_families_are_parsed() {
    let series = parse(TEXT);
    let names: Vec<&str> = series.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "tierstore_cache_hits_total{tier=\"local\"}",
            "tierstore_cache_misses_total",
            "tierstore_fetch_upstream_bytes",
            "tierstore_s3_request_seconds_sum",
            "tierstore_s3_requests_total{op=\"get\",status=\"200\"}",
        ]
    );
    assert_eq!(
        series["tierstore_s3_requests_total{op=\"get\",status=\"200\"}"],
        7.5
    );
}

/// Asserts the change over a pass: a series that rose or fell is shown with its change, one that
/// did not move is not, a new one counts from 0, and one that is gone is not shown.
#[test]
fn a_delta_shows_the_series_that_moved() {
    let before = parse(
        "tierstore_cache_hits_total 5\ntierstore_cache_misses_total 2\ntierstore_cache_gone 1\n",
    );
    let after = parse(
        "tierstore_cache_hits_total 9\ntierstore_cache_misses_total 2\ntierstore_cache_fills_total 4\n",
    );
    assert_eq!(
        delta(&before, &after),
        [
            ("tierstore_cache_fills_total".to_owned(), 4.0),
            ("tierstore_cache_hits_total".to_owned(), 4.0),
        ]
    );
    assert_eq!(
        delta(&after, &before),
        [
            ("tierstore_cache_gone".to_owned(), 1.0),
            ("tierstore_cache_hits_total".to_owned(), -4.0),
        ]
    );
}

/// Asserts the line of a pass: whole numbers without decimals, others with three, `none` for no
/// change.
#[test]
fn the_counters_line_names_each_change() {
    assert_eq!(line("put-8m", &[]), "COUNTERS put-8m none");
    assert_eq!(
        line(
            "put-8m",
            &[("a{x=\"1\"}".to_owned(), 3.0), ("b".to_owned(), -0.5)]
        ),
        "COUNTERS put-8m a{x=\"1\"}=3 b=-0.500"
    );
}

/// Serves one answer with `status` and `body` to the first connection on a loopback listener of
/// a port of the system's choosing: the address, and the task that serves.
async fn serve_once(status: &str, body: &str) -> (String, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let answer = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let served = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut asked = Vec::new();
        let mut chunk = [0u8; 1024];
        while !asked.ends_with(b"\r\n\r\n") {
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "the request ended before its head did");
            asked.extend_from_slice(&chunk[..n]);
        }
        stream.write_all(answer.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        String::from_utf8(asked).unwrap()
    });
    (address, served)
}

/// Asserts that a `/metricz` answered 200 is fetched as the series of its text, by a GET of that
/// path.
#[tokio::test]
async fn a_metricz_answered_200_is_fetched_as_its_series() {
    let (address, served) = serve_once("200 OK", "tierstore_cache_hits_total 4\nother 1\n").await;
    let series = fetch(&address).await.unwrap();
    assert_eq!(series.len(), 1);
    assert_eq!(series["tierstore_cache_hits_total"], 4.0);
    assert!(
        served
            .await
            .unwrap()
            .starts_with("GET /metricz HTTP/1.1\r\n")
    );
}

/// Asserts that a `/metricz` answered with a status other than 200 is refused naming the request
/// and the status, and that an address nobody listens on is refused too.
#[tokio::test]
async fn a_metricz_answered_other_than_200_is_refused_naming_the_status() {
    let (address, served) = serve_once("404 Not Found", "nothing here").await;
    let refused = fetch(&address).await.unwrap_err();
    assert_eq!(
        refused,
        format!("GET http://{address}/metricz answered 404")
    );
    served.await.unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = listener.local_addr().unwrap().to_string();
    drop(listener);
    let refused = fetch(&closed).await.unwrap_err();
    assert!(
        refused.starts_with(&format!("GET http://{closed}/metricz: ")),
        "{refused}"
    );
}
