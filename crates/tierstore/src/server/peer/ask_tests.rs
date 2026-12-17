//! How the answers of the claimants decide a read: by rank, with a rank that has not answered
//! holding every rank after it until the deadline.

use futures::StreamExt as _;
use tierstore_testkit::port::dead_addr;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::{Answered, Question, Shape, Slot, Verdict, ask_one, decide, total_of};
use crate::server::ops::outbox_calls::testing::PEER_KEY;

fn tombstone() -> Slot {
    Slot::Decided(Some(Verdict::Tombstone))
}

fn is(verdict: Option<Verdict>, name: &str) -> bool {
    matches!(
        (verdict, name),
        (Some(Verdict::Nothing), "nothing")
            | (Some(Verdict::Unreachable), "unreachable")
            | (Some(Verdict::Tombstone), "tombstone")
            | (None, "undecided")
    )
}

/// Asserts that a decisive answer at a rank waits for every rank before it, and decides as soon
/// as they have answered that they have nothing or failed.
#[test]
fn a_decisive_rank_waits_for_the_ranks_before_it() {
    let mut slots = [Slot::Waiting, tombstone()];
    assert!(is(decide(&mut slots, false), "undecided"));
    let mut slots = [Slot::Nothing, tombstone()];
    assert!(is(decide(&mut slots, false), "tombstone"));
    let mut slots = [Slot::Failed, tombstone()];
    assert!(is(decide(&mut slots, false), "tombstone"));
    let mut slots = [tombstone(), Slot::Waiting];
    assert!(
        is(decide(&mut slots, false), "tombstone"),
        "the best rank needs no one"
    );
}

/// Asserts that at the deadline a rank that has not answered counts as failed, so that the best
/// decisive rank decides, and with none the verdict is unreachable; and that with none decisive
/// and every rank answered, the verdict is nothing when none failed.
#[test]
fn the_deadline_counts_a_waiting_rank_as_failed() {
    let mut slots = [Slot::Waiting, tombstone()];
    assert!(is(decide(&mut slots, true), "tombstone"));
    let mut slots = [Slot::Waiting, Slot::Nothing];
    assert!(is(decide(&mut slots, true), "unreachable"));
    let mut slots = [Slot::Nothing, Slot::Nothing];
    assert!(is(decide(&mut slots, false), "nothing"));
    let mut slots = [Slot::Nothing, Slot::Failed];
    assert!(is(decide(&mut slots, false), "unreachable"));
    assert!(is(decide(&mut [], false), "nothing"), "no one to ask");
}

/// Asserts that the size is the number after the slash of a `content-range`, in both forms.
#[test]
fn the_size_is_read_from_the_content_range() {
    assert_eq!(total_of("bytes 2-4/6"), Some(6));
    assert_eq!(total_of("bytes */6"), Some(6));
    assert_eq!(total_of("bytes 2-4/*"), None);
    assert_eq!(total_of("bytes 2-4"), None);
}

/// A peer that reads one request and writes `reply` as it is, then closes.
async fn fake(reply: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0u8; 1024];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                return;
            }
            seen.extend_from_slice(&chunk[..n]);
        }
        stream.write_all(reply.as_bytes()).await.unwrap();
        let _ = stream.shutdown().await;
    });
    at
}

const MODIFIED: &str = "Sun, 06 Nov 1994 08:49:37 GMT";

/// The answer of a peer that says `status` and the headers `extra`, with `body` of one length.
fn reply(status: &str, extra: &str, body: &str) -> &'static str {
    let text = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{body}",
        body.len()
    );
    Box::leak(text.into_boxed_str())
}

fn record_headers() -> String {
    format!("etag: \"abc\"\r\nlast-modified: {MODIFIED}\r\nx-tierstore-ack: disk\r\n")
}

async fn asked(at: &str, head: bool, range: Option<&str>) -> Result<Answered, String> {
    let question = Question {
        key: "wb/t1/a b",
        head,
        range,
    };
    ask_one(at, PEER_KEY, 1_700_000_000_000, &question).await
}

/// Asserts that a claimant's `200`, `206` and `416` with a record's headers are records of the
/// size they name, with their bodies, and that `404` with the header is a delete or nothing.
#[tokio::test]
async fn a_claimants_answers_are_read_as_records_deletes_and_nothing() {
    let headers = record_headers();
    let at = fake(reply("200 OK", &headers, "0123456789")).await;
    let Ok(Answered::Record(whole)) = asked(&at, false, None).await else {
        panic!("a record");
    };
    assert_eq!(
        (whole.tag.as_str(), whole.ack.as_str(), whole.size),
        ("abc", "disk", 10)
    );
    assert_eq!(whole.modified, 784_111_777_000);
    let Shape::Whole(mut body) = whole.shape else {
        panic!("the whole");
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(bytes, b"0123456789");

    let part_headers = format!("{headers}content-range: bytes 2-4/10\r\n");
    let at = fake(reply("206 Partial Content", &part_headers, "234")).await;
    let Ok(Answered::Record(part)) = asked(&at, false, Some("bytes=2-4")).await else {
        panic!("a part");
    };
    assert_eq!(part.size, 10);
    assert!(matches!(part.shape, Shape::Part { len: 3, ref range, .. } if range == "bytes 2-4/10"));

    let past_headers = format!("{headers}content-range: bytes */10\r\n");
    let at = fake(reply("416 Range Not Satisfiable", &past_headers, "")).await;
    let Ok(Answered::Record(past)) = asked(&at, false, Some("bytes=10-")).await else {
        panic!("a refusal");
    };
    assert!((past.size, matches!(past.shape, Shape::Unsatisfiable)) == (10, true));

    let at = fake(reply(
        "404 Not Found",
        "x-tierstore-peer: tombstone\r\n",
        "",
    ))
    .await;
    assert!(matches!(
        asked(&at, true, None).await,
        Ok(Answered::Tombstone)
    ));
    let at = fake(reply("404 Not Found", "x-tierstore-peer: none\r\n", "")).await;
    assert!(matches!(
        asked(&at, false, None).await,
        Ok(Answered::Nothing)
    ));
}

/// Asserts that every other answer is a failure of the ask, with words that say why: another
/// status, a `404` that does not say which, a record with a header missing, a `206` or a `416`
/// with no `content-range` or with no size in it, a peer that does not speak HTTP, and an
/// address nobody listens on.
#[tokio::test]
async fn any_other_answer_is_a_failed_ask() {
    let headers = record_headers();
    let at = fake(reply("500 Internal Server Error", "", "")).await;
    let why = asked(&at, false, None).await.err().unwrap();
    assert!(why.contains("500"), "{why}");
    let at = fake(reply("404 Not Found", "", "")).await;
    let why = asked(&at, false, None).await.err().unwrap();
    assert!(why.contains("404"), "{why}");
    let bare = reply("200 OK", "etag: \"abc\"\r\n", "x");
    let why = asked(&fake(bare).await, false, None).await.err().unwrap();
    assert!(why.contains("lacks what a record has"), "{why}");
    let no_range = reply("206 Partial Content", &headers, "x");
    assert!(asked(&fake(no_range).await, false, None).await.is_err());
    let no_size = format!("{headers}content-range: bytes 0-0/*\r\n");
    let starred = reply("206 Partial Content", &no_size, "x");
    assert!(asked(&fake(starred).await, false, None).await.is_err());
    let no_total = reply("416 Range Not Satisfiable", &headers, "");
    assert!(asked(&fake(no_total).await, false, None).await.is_err());
    let garbage = fake("not http at all\r\n\r\n").await;
    assert!(asked(&garbage, false, None).await.is_err());

    // A port held for the whole test binary, so that no other test's listener answers on it.
    let at = dead_addr().to_string();
    let why = asked(&at, false, None).await.err().unwrap();
    assert!(why.starts_with("connecting: "), "{why}");
}

/// Asserts that a claimant address that makes no request (a claim object's `peer` with a line
/// break in it) fails the ask before anything is connected to, with the signer's words.
#[tokio::test]
async fn an_address_that_makes_no_request_is_a_failed_ask() {
    let why = asked("node-a\n:7000", false, None).await.err().unwrap();
    assert_eq!(why, "not a request: failed to parse header value");
}
