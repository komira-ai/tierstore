//! The answers: header values, and the status and code of each failure of the store.

use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use http_body_util::BodyExt as _;
use hyper::StatusCode;
use hyper::body::Body as _;

use crate::{Error, Op, ReadBody};

use super::reply::{AnswerBody, S3Error, answer, header_text, header_value, streamed_answer};
use super::testing::{Rig, texts};

/// Asserts that printable ASCII is kept, including the space, and everything else becomes `?`.
#[test]
fn a_header_value_keeps_printable_ascii_and_nothing_else() {
    let date = "Fri, 15 Jan 2027 08:00:00 GMT";
    assert_eq!(header_text(date), date);
    assert_eq!(header_text("é\u{7f}\n~"), "???~");
}

/// Asserts that a text that is a header value is kept, and one that is not (a line break) is
/// answered as `?` instead of the header being dropped.
#[test]
fn a_text_that_cannot_be_a_header_value_is_answered_as_a_question_mark() {
    assert_eq!(header_value("a b"), "a b");
    assert_eq!(header_value("a\nb"), "?");
}

/// Asserts that an answer carries its status, its headers with the values made fit for a header,
/// and its body.
#[test]
fn an_answer_has_its_status_headers_and_body() {
    let etag = "\"é\"".to_owned();
    let headers = [("etag", etag), ("x-test", "a b".to_owned())];
    let body = Bytes::from_static(b"body");
    let made = answer(StatusCode::PARTIAL_CONTENT, &headers, body);
    assert_eq!(made.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(made.headers()["etag"], "\"?\"");
    assert_eq!(made.headers()["x-test"], "a b");
}

/// Converts an error of the store and checks the status, the code and the text for the client:
/// the text of the error when it names only the key, else the fixed `fixed`, with the text of
/// the error kept as the detail for the log.
fn check(error: Error, status: u16, code: &str, fixed: Option<&str>) {
    let text = error.to_string();
    let failed = S3Error::from(error);
    let want = StatusCode::from_u16(status).unwrap();
    assert_eq!(failed.kind(), (want, code));
    match fixed {
        Some(fixed) => {
            assert_eq!(failed.message(), fixed);
            assert_eq!(failed.detail(), Some(text.as_str()));
        }
        None => {
            assert_eq!(failed.message(), text);
            assert_eq!(failed.detail(), None);
        }
    }
}

/// Asserts the status and the S3 code of each failure of the store: a key that is not there,
/// one that is, a condition that does not hold, no room (507 with MinIO's code for a full drive),
/// a busy key, a reserved key, a part a completion
/// names wrongly, a body that is not its digest, an object too large, a call the store does not
/// do, a store that does not answer, an upstream that refused this server's key (the server's
/// failure, not the client's: no 403, and the store's own answer goes to the log only), and any
/// other failure.
#[test]
fn each_failure_of_the_store_has_its_status_and_code() {
    let k = || "k".to_owned();
    check(Error::NotFound(k()), 404, "NoSuchKey", None);
    check(Error::AlreadyExists(k()), 412, "PreconditionFailed", None);
    check(
        Error::PreconditionFailed(k()),
        412,
        "PreconditionFailed",
        None,
    );
    check(
        Error::Conflict(k()),
        409,
        "ConditionalRequestConflict",
        None,
    );
    check(
        Error::Full(k()),
        507,
        "XMinioStorageFull",
        Some("The store has no room for this request; delete objects to make room."),
    );
    check(
        Error::SlowDown(k()),
        503,
        "SlowDown",
        Some("The store cannot take this request now; retry."),
    );
    check(Error::Reserved(k()), 403, "AccessDenied", None);
    check(Error::InvalidKey(k()), 400, "KeyTooLongError", None);
    check(Error::InvalidSegment(k()), 400, "InvalidArgument", None);
    check(Error::InvalidPart(k()), 400, "InvalidPart", None);
    check(Error::BadDigest(k()), 400, "BadDigest", None);
    check(Error::TooLarge(k()), 400, "EntityTooLarge", None);
    check(
        Error::Unsupported(k()),
        501,
        "NotImplemented",
        Some("The store does not do this call."),
    );
    check(
        Error::Unavailable(k()),
        503,
        "ServiceUnavailable",
        Some("The store did not answer."),
    );
    check(
        Error::Denied("store answered 403 AccessDenied: no".to_owned()),
        500,
        "InternalError",
        Some("The upstream store refused this server's request."),
    );
    check(
        Error::Other(k()),
        500,
        "InternalError",
        Some("We encountered an internal error."),
    );
}

/// Asserts that a busy key is answered as a throttle is, with `Retry-After: 1`, and that the text
/// the client reads does not name the key or the reason, which go to the log.
#[test]
fn a_busy_key_is_answered_slowdown_with_retry_after() {
    let failed = S3Error::from(Error::SlowDown(
        "a lock outlasted lock_wait for k".to_owned(),
    ));
    assert_eq!(
        failed.detail(),
        Some("busy: a lock outlasted lock_wait for k")
    );
    let sent = failed.into_answer("/b/k", "ID");
    assert_eq!(sent.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(sent.headers()["retry-after"], "1");
}

/// Asserts that a store with no room is answered 507 `XMinioStorageFull` without `Retry-After`
/// (a retry succeeds only once room is made, so it is no throttle), with the store's own text for
/// the log only. Catches a full store answered as the
/// retryable 503 `SlowDown`, which a client that makes room when the store is full never sees.
#[test]
fn a_full_store_is_answered_507_without_retry_after() {
    let failed = S3Error::from(Error::Full("no writable volumes".to_owned()));
    assert_eq!(
        failed.detail(),
        Some("backend is full: no writable volumes")
    );
    let sent = failed.into_answer("/b/k", "ID");
    assert_eq!(sent.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert!(sent.headers().get("retry-after").is_none());
}

/// Asserts that a write the outbox refuses is answered `SlowDown` (503) with `Retry-After: 1`,
/// and that the client reads the outbox's reason as the message, whole, with nothing kept back
/// for the log.
#[test]
fn a_write_the_outbox_refuses_is_slowdown_with_its_reason() {
    let reason = "the outbox is full and the upstream refuses its copies: outbox_records: budget \
                  1, held 1 (1 in use), needed 1: every item that holds it is in use";
    let refused = S3Error::slow_down(reason);
    assert_eq!(refused.code(), "SlowDown");
    assert_eq!(refused.message(), reason);
    assert_eq!(refused.detail(), None);
    let sent = refused.into_answer("/b/wb/b", "ID");
    assert_eq!(sent.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(sent.headers()["retry-after"], "1");
}

/// Asserts that a request whose body stalled is `RequestTimeout` (400) with `Connection: close`
/// and the idle time in its text, that only it says so when asked, and that the answer sent
/// carries the header.
#[test]
fn a_request_that_stalled_is_a_timeout_that_closes_the_connection() {
    let stalled = S3Error::request_timeout(Duration::from_secs(30));
    assert_eq!(stalled.kind(), (StatusCode::BAD_REQUEST, "RequestTimeout"));
    assert!(stalled.message().contains("30s"), "{}", stalled.message());
    assert!(stalled.is_timeout());
    assert!(!S3Error::invalid("x").is_timeout());
    let sent = stalled.into_answer("/b/k", "ID");
    assert_eq!(sent.status(), StatusCode::BAD_REQUEST);
    assert_eq!(sent.headers()["connection"], "close");
}

/// Asserts the answers to a hash that does not match: the hash the signature covers is
/// `XAmzContentSHA256Mismatch`, any checksum header is `BadDigest` naming the header, and a
/// checksum header that is not a hash is `InvalidDigest` naming the header.
#[test]
fn a_hash_that_does_not_match_is_answered_by_the_header_it_was_claimed_in() {
    let payload = S3Error::mismatch("x-amz-content-sha256");
    let kind = (StatusCode::BAD_REQUEST, "XAmzContentSHA256Mismatch");
    assert_eq!(payload.kind(), kind);
    assert!(!payload.is_timeout());
    let bad = S3Error::mismatch("content-md5");
    assert_eq!(bad.kind(), (StatusCode::BAD_REQUEST, "BadDigest"));
    assert!(bad.message().contains("content-md5"));
    let invalid = S3Error::invalid_digest("x-amz-checksum-crc32");
    assert_eq!(invalid.kind(), (StatusCode::BAD_REQUEST, "InvalidDigest"));
    assert!(invalid.message().contains("x-amz-checksum-crc32"));
}

/// A body of the chunks and errors given, in order.
fn chunks(items: Vec<Result<&'static [u8], Error>>) -> ReadBody {
    let items = items
        .into_iter()
        .map(|item| item.map(Bytes::from_static))
        .collect::<Vec<_>>();
    stream::iter(items).boxed()
}

/// The frames of `body` to its end: the bytes of each, or the error that ended it.
async fn frames(mut body: AnswerBody) -> Vec<Result<Bytes, Error>> {
    let mut seen = Vec::new();
    while let Some(frame) = body.frame().await {
        seen.push(frame.map(|frame| frame.into_data().expect("data")));
    }
    seen
}

/// Asserts that a streamed answer gives its length to the connection (so a length header is
/// sent), gives the chunks as they are, skips an empty chunk, and ends cleanly after exactly
/// that many bytes. The end is the stream's own: `is_end_stream` is false until then.
#[tokio::test]
async fn a_streamed_answer_of_the_length_given_ends_cleanly() {
    let body = chunks(vec![Ok(b"abc"), Ok(b""), Ok(b"de")]);
    let made = streamed_answer(StatusCode::OK, &[], 5, body);
    let body = made.into_body();
    assert_eq!(body.size_hint().exact(), Some(5));
    assert!(!body.is_end_stream());
    let seen = frames(body).await;
    assert_eq!(
        seen,
        vec![
            Ok(Bytes::from_static(b"abc")),
            Ok(Bytes::from_static(b"de"))
        ]
    );
}

/// Asserts that a streamed answer whose stream ends before the length it gave, gives more bytes
/// than it gave, or ends with an error is an error of the body, which comes once and ends the
/// body: the connection is cut and the client cannot take the answer for whole. The last chunk of
/// the stream is held until the stream has ended well, so a body that fails after its last byte
/// never gives that byte (the connection would otherwise count the bytes and end the answer
/// before the error is read): the error is the only item where the last chunk would be.
#[tokio::test]
async fn a_streamed_answer_that_is_short_long_or_failed_ends_with_an_error() {
    let short = streamed_answer(StatusCode::OK, &[], 5, chunks(vec![Ok(b"abc")]));
    let seen = frames(short.into_body()).await;
    assert_eq!(seen.len(), 1);
    assert!(matches!(&seen[0], Err(Error::Other(text)) if text.contains("2 bytes short")));

    let long = streamed_answer(StatusCode::OK, &[], 2, chunks(vec![Ok(b"ab"), Ok(b"c")]));
    let seen = frames(long.into_body()).await;
    assert_eq!(seen.len(), 1);
    assert!(matches!(&seen[0], Err(Error::Other(text)) if text.contains("more bytes")));

    let failed = Error::Unavailable("gone".to_owned());
    let late = chunks(vec![Ok(b"ab"), Ok(b"cd"), Err(failed.clone()), Ok(b"ef")]);
    let seen = frames(streamed_answer(StatusCode::OK, &[], 6, late).into_body()).await;
    assert_eq!(
        seen,
        vec![Ok(Bytes::from_static(b"ab")), Err(failed.clone())]
    );

    let after = chunks(vec![Ok(b"ab"), Err(failed.clone())]);
    let seen = frames(streamed_answer(StatusCode::OK, &[], 2, after).into_body()).await;
    assert_eq!(seen, vec![Err(failed)]);
}

/// Asserts, through the S3 handler, how a store that refuses this server's own key (an answer 403,
/// `Error::Denied`) is answered: `InternalError` (500), not the client's `AccessDenied`, with the
/// fixed message, and with nothing of the store's answer (its status, code or text) in the body,
/// which the log alone gets.
#[tokio::test(start_paused = true)]
async fn a_store_that_refuses_this_servers_key_is_an_internal_error_without_its_words() {
    let rig = Rig::new(1 << 20).await;
    rig.put("d", b"x").await;
    let refused =
        Error::Denied("store answered 403 InvalidAccessKeyId: key k-secret-id".to_owned());
    rig.hot.fail_next_with(Op::Get, refused);
    let failed = rig.get("d", None).await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(failed.code(), "InternalError");
    let message = texts(&failed.body, "Message").concat();
    assert_eq!(message, "The upstream store refused this server's request.");
    for word in ["403", "InvalidAccessKeyId", "k-secret-id", "AccessDenied"] {
        assert!(!failed.body.contains(word), "{word}: {}", failed.body);
    }
}
