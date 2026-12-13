//! The S3 store's conditional write, HEAD, whole-object read and stamped listing against a
//! scripted HTTP server on loopback: what each request carries, and how each answer is read.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::{Addressing, Credentials, ObjectHead, S3Config, S3Store};
use objstore_s3::{BodyStream, Capabilities, KeyPrefix, ObjectKey, ObjectStoreError, PageSize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serves `responses` in order, one per connection, and records each request head.
async fn script(responses: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        for resp in responses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let head_end = loop {
                let n = sock.read(&mut chunk).await.unwrap();
                assert!(n > 0, "client closed before sending a request");
                buf.extend_from_slice(&chunk[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
            let body_len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            while buf.len() < head_end + body_len {
                let n = sock.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
            }
            log.lock().unwrap().push(head);
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
        }
    });
    (endpoint, seen)
}

/// An answer with `headers` and a body whose length it states.
fn answer(status: &str, headers: &[&str], body: &str) -> String {
    let mut s = format!(
        "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    for h in headers {
        s.push_str(h);
        s.push_str("\r\n");
    }
    s.push_str("\r\n");
    s.push_str(body);
    s
}

/// The answer to a HEAD: exactly `headers`, and no body.
fn head_answer(status: &str, headers: &[&str]) -> String {
    let mut s = format!("HTTP/1.1 {status}\r\nconnection: close\r\n");
    for h in headers {
        s.push_str(h);
        s.push_str("\r\n");
    }
    s.push_str("\r\n");
    s
}

fn store(endpoint: String) -> S3Store {
    store_with(endpoint, Capabilities::default())
}

fn store_with(endpoint: String, capabilities: Capabilities) -> S3Store {
    S3Store::new(S3Config {
        endpoint,
        region: "us-east-1".into(),
        bucket: "test-bucket".into(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new("AKIDEXAMPLE", "secret"),
        capabilities,
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(5),
        min_body_rate: None,
    })
    .unwrap()
}

fn key() -> ObjectKey {
    ObjectKey::new("cas/seg-1").unwrap()
}

/// The status and code of a `Service` error.
fn service(error: &ObjectStoreError) -> (u16, &str) {
    match error {
        ObjectStoreError::Service { status, code, .. } => (*status, code.as_str()),
        other => panic!("expected Service, got {other:?}"),
    }
}

const LENGTH: &str = "content-length: 7";
const ETAG: &str = "etag: \"abc\"";
const MODIFIED: &str = "last-modified: Sun, 06 Nov 1994 08:49:37 GMT";
const NO_SUCH_KEY: &str = "<Error><Code>NoSuchKey</Code></Error>";
const FAILED: &str = "<Error><Code>PreconditionFailed</Code><Message>m</Message></Error>";

/// Asserts that a replace is a PUT carrying `If-Match` with the tag as given, signed with
/// the other headers and with no `If-None-Match`, and that it gives the `ETag` of the answer.
#[tokio::test]
async fn a_put_if_match_sends_the_tag_and_reads_the_new_one() {
    let replaced = answer("200 OK", &["etag: \"new\""], "");
    let (endpoint, seen) = script(vec![replaced]).await;
    let s = store(endpoint);
    let got = s
        .put_if_match(&key(), Bytes::from("abc"), "\"old\"")
        .await
        .unwrap();
    assert_eq!(got, "\"new\"");

    let heads = seen.lock().unwrap();
    let put = heads[0].to_ascii_lowercase();
    assert!(
        put.starts_with("put /test-bucket/cas/seg-1 http/1.1\r\n"),
        "{put}"
    );
    assert!(put.contains("\r\nif-match: \"old\"\r\n"), "{put}");
    assert!(!put.contains("if-none-match"), "{put}");
    assert!(
        put.contains("signedheaders=host;if-match;x-amz-content-sha256;x-amz-date"),
        "{put}"
    );
}

/// Asserts that a replace is refused as the answer says: 412 is a `Service` error with its
/// status and code, 404 is `NotFound` naming the key, an `OK` without an `ETag` is a
/// `Protocol` error, and any other status is a `Service` error.
#[tokio::test]
async fn a_put_if_match_that_fails_is_typed() {
    let (endpoint, _) = script(vec![
        answer("412 Precondition Failed", &[], FAILED),
        answer("404 Not Found", &[], NO_SUCH_KEY),
        answer("200 OK", &[], ""),
        answer("500 Internal Server Error", &[], ""),
    ])
    .await;
    let s = store(endpoint);
    let mut errors = Vec::new();
    for _ in 0..4 {
        let k = key();
        let put = s.put_if_match(&k, Bytes::from("abc"), "\"old\"");
        errors.push(put.await.unwrap_err());
    }
    assert_eq!(service(&errors[0]), (412, "PreconditionFailed"));
    assert!(
        matches!(&errors[1], ObjectStoreError::NotFound(k) if *k == key()),
        "{:?}",
        errors[1]
    );
    assert!(
        matches!(&errors[2], ObjectStoreError::Protocol(why) if why.contains("no ETag")),
        "{:?}",
        errors[2]
    );
    assert_eq!(service(&errors[3]).0, 500);
}

const CONDITIONAL: Capabilities = Capabilities {
    conditional_put: true,
    object_lock: false,
};

/// Asserts that a create-only stub on a store that claims conditional puts is a PUT of no bytes
/// carrying `If-None-Match: *` and the metadata `x-amz-meta-tierstore-stub` as given, signed with
/// them and with no `If-Match`, and that it gives the `ETag` of the answer.
#[tokio::test]
async fn a_create_only_stub_sends_if_none_match_and_the_stub_metadata_and_no_bytes() {
    let created = answer("200 OK", &["etag: \"stub\""], "");
    let (endpoint, seen) = script(vec![created]).await;
    let s = store_with(endpoint, CONDITIONAL);
    let got = s.put_stub(&key(), "tag=t;token=w", None).await.unwrap();
    assert_eq!(got, "\"stub\"");

    let heads = seen.lock().unwrap();
    let put = heads[0].to_ascii_lowercase();
    assert!(
        put.starts_with("put /test-bucket/cas/seg-1 http/1.1\r\n"),
        "{put}"
    );
    assert!(put.contains("\r\nif-none-match: *\r\n"), "{put}");
    assert!(
        put.contains("\r\nx-amz-meta-tierstore-stub: tag=t;token=w\r\n"),
        "{put}"
    );
    assert!(put.contains("\r\ncontent-length: 0\r\n"), "{put}");
    assert!(!put.contains("if-match"), "{put}");
    assert!(
        put.contains(
            "signedheaders=host;if-none-match;x-amz-content-sha256;x-amz-date;x-amz-meta-tierstore-stub"
        ),
        "{put}"
    );
}

/// Asserts that a create-only stub on a store that does not claim conditional puts is refused as
/// `Unsupported` without a request, since without the header it would replace the object.
#[tokio::test]
async fn a_create_only_stub_is_unsupported_where_conditional_puts_are_not_claimed() {
    let (endpoint, seen) = script(Vec::new()).await;
    let s = store(endpoint);
    let err = s.put_stub(&key(), "tag=t", None).await.unwrap_err();
    assert!(matches!(err, ObjectStoreError::Unsupported(_)), "{err}");
    assert!(seen.lock().unwrap().is_empty());
}

/// Asserts that a stub in place of the object with a tag is a PUT of no bytes carrying `If-Match`
/// with the tag as given and the stub metadata, with no `If-None-Match`, and that it needs no
/// claim of conditional puts.
#[tokio::test]
async fn a_stub_on_a_tag_sends_if_match_and_the_stub_metadata() {
    let replaced = answer("200 OK", &["etag: \"stub\""], "");
    let (endpoint, seen) = script(vec![replaced]).await;
    let s = store(endpoint);
    let got = s.put_stub(&key(), "tag=t", Some("\"old\"")).await.unwrap();
    assert_eq!(got, "\"stub\"");

    let heads = seen.lock().unwrap();
    let put = heads[0].to_ascii_lowercase();
    assert!(put.contains("\r\nif-match: \"old\"\r\n"), "{put}");
    assert!(!put.contains("if-none-match"), "{put}");
    assert!(
        put.contains("\r\nx-amz-meta-tierstore-stub: tag=t\r\n"),
        "{put}"
    );
    assert!(put.contains("\r\ncontent-length: 0\r\n"), "{put}");
}

/// Asserts that a stub is refused as the answer says: on a tag 412 is a `Service` error with its
/// status and code and 404 is `NotFound`; create-only 412 is `AlreadyExists`; an `OK` without an
/// `ETag` is a `Protocol` error.
#[tokio::test]
async fn a_stub_that_fails_is_typed() {
    let (endpoint, _) = script(vec![
        answer("412 Precondition Failed", &[], FAILED),
        answer("404 Not Found", &[], NO_SUCH_KEY),
        answer("412 Precondition Failed", &[], FAILED),
        answer("200 OK", &[], ""),
    ])
    .await;
    let s = store_with(endpoint, CONDITIONAL);
    let old = Some("\"old\"");
    let wrong = s.put_stub(&key(), "tag=t", old).await.unwrap_err();
    assert_eq!(service(&wrong), (412, "PreconditionFailed"));
    let absent = s.put_stub(&key(), "tag=t", old).await.unwrap_err();
    assert!(
        matches!(&absent, ObjectStoreError::NotFound(k) if *k == key()),
        "{absent:?}"
    );
    let exists = s.put_stub(&key(), "tag=t", None).await.unwrap_err();
    assert!(
        matches!(&exists, ObjectStoreError::AlreadyExists(k) if *k == key()),
        "{exists:?}"
    );
    let bare = s.put_stub(&key(), "tag=t", None).await.unwrap_err();
    assert!(
        matches!(&bare, ObjectStoreError::Protocol(why) if why.contains("no ETag")),
        "{bare:?}"
    );
}

/// Asserts that a HEAD gives the metadata `x-amz-meta-tierstore-stub` as the store sends it in
/// `stub`, and none for an answer without it.
#[tokio::test]
async fn a_head_gives_the_stub_metadata_where_the_object_has_it() {
    let stub = head_answer(
        "200 OK",
        &[
            "content-length: 0",
            ETAG,
            MODIFIED,
            "x-amz-meta-tierstore-stub: tag=t;token=w",
        ],
    );
    let plain = head_answer("200 OK", &[LENGTH, ETAG, MODIFIED]);
    let (endpoint, _) = script(vec![stub, plain]).await;
    let s = store(endpoint);
    let first = s.head(&key()).await.unwrap();
    assert_eq!(first.size, 0);
    assert_eq!(first.stub.as_deref(), Some("tag=t;token=w"));
    assert_eq!(s.head(&key()).await.unwrap().stub, None);
}

/// A body of the three bytes `abc`.
fn abc() -> BodyStream {
    let chunks = vec![Ok::<_, ObjectStoreError>(Bytes::from_static(b"abc"))];
    futures::stream::iter(chunks).boxed()
}

/// Asserts that a streamed put that writes a generation is one PUT carrying the metadata
/// `x-amz-meta-tierstore-generation` as a decimal number, signed with it, and `If-None-Match: *`
/// without a tag or `If-Match` with the tag as given and no `If-None-Match`, and that it gives
/// the `ETag` of the answer; and that an answer without an `ETag` is a `Protocol` error.
/// Catches: a generation sent unsigned, and a condition sent beside the wrong tag header.
#[tokio::test]
async fn a_put_with_a_generation_sends_it_as_metadata_beside_its_condition() {
    let created = answer("200 OK", &["etag: \"first\""], "");
    let replaced = answer("200 OK", &["etag: \"second\""], "");
    let bare = answer("200 OK", &[], "");
    let (endpoint, seen) = script(vec![created, replaced, bare]).await;
    let s = store_with(endpoint, CONDITIONAL);
    let first = s.put_stream_generation(&key(), 3, abc(), None, 12).await;
    assert_eq!(first.unwrap(), "\"first\"");
    let tag = Some("\"first\"");
    let second = s.put_stream_generation(&key(), 3, abc(), tag, 13).await;
    assert_eq!(second.unwrap(), "\"second\"");
    let third = s.put_stream_generation(&key(), 3, abc(), tag, 14).await;
    let third = third.unwrap_err();
    assert!(
        matches!(&third, ObjectStoreError::Protocol(why) if why.contains("no ETag")),
        "{third:?}"
    );

    let heads = seen.lock().unwrap();
    let create = heads[0].to_ascii_lowercase();
    assert!(
        create.starts_with("put /test-bucket/cas/seg-1 http/1.1\r\n"),
        "{create}"
    );
    assert!(create.contains("\r\nif-none-match: *\r\n"), "{create}");
    assert!(
        create.contains("\r\nx-amz-meta-tierstore-generation: 12\r\n"),
        "{create}"
    );
    assert!(!create.contains("if-match"), "{create}");
    let signed = create.split("signedheaders=").nth(1).unwrap();
    let signed = signed.split(',').next().unwrap();
    let name = "x-amz-meta-tierstore-generation";
    assert!(signed.split(';').any(|n| n == name), "{name} in {signed}");
    let swap = heads[1].to_ascii_lowercase();
    assert!(swap.contains("\r\nif-match: \"first\"\r\n"), "{swap}");
    assert!(!swap.contains("if-none-match"), "{swap}");
    assert!(
        swap.contains("\r\nx-amz-meta-tierstore-generation: 13\r\n"),
        "{swap}"
    );
}

/// Asserts that a HEAD gives the metadata `x-amz-meta-tierstore-generation` as a number in
/// `generation`, and none for an answer without it, for one whose text is not a number, and for
/// one whose number does not fit 64 bits.
/// Catches: a generation that is read from the wrong header, and one that is made up for text
/// that is no number.
#[tokio::test]
async fn a_head_gives_the_generation_as_a_number_where_the_object_has_one() {
    let with = |value: &str| {
        let meta = format!("x-amz-meta-tierstore-generation: {value}");
        head_answer("200 OK", &[LENGTH, ETAG, MODIFIED, meta.as_str()])
    };
    let answers = vec![
        with("7"),
        with("18446744073709551615"),
        with("seven"),
        with("-1"),
        with("18446744073709551616"),
        head_answer("200 OK", &[LENGTH, ETAG, MODIFIED]),
    ];
    let (endpoint, _) = script(answers).await;
    let s = store(endpoint);
    let mut generations = Vec::new();
    for _ in 0..6 {
        generations.push(s.head(&key()).await.unwrap().generation);
    }
    assert_eq!(
        generations,
        [Some(7), Some(u64::MAX), None, None, None, None]
    );
}

/// Asserts that a HEAD is a HEAD of the key, and reads the size from `Content-Length`, the
/// tag from `ETag` as sent (quotes included) and the time from `Last-Modified`.
#[tokio::test]
async fn a_head_reads_the_size_the_tag_and_the_time_from_the_headers() {
    let found = head_answer("200 OK", &[LENGTH, ETAG, MODIFIED]);
    let (endpoint, seen) = script(vec![found]).await;
    let s = store(endpoint);
    let head = s.head(&key()).await.unwrap();
    let want = ObjectHead {
        size: 7,
        etag: "\"abc\"".to_owned(),
        modified_millis: 784_111_777_000,
        write_token: None,
        stub: None,
        generation: None,
    };
    assert_eq!(head, want);
    let heads = seen.lock().unwrap();
    assert!(
        heads[0].starts_with("HEAD /test-bucket/cas/seg-1 HTTP/1.1\r\n"),
        "{}",
        heads[0]
    );
}

/// Asserts that a HEAD is `NotFound` for 404, a `Service` error for another status, and a
/// `Protocol` error naming what is wrong when the answer has no size, no tag, no time of
/// last write or a time that is not one.
#[tokio::test]
async fn a_head_that_fails_or_is_incomplete_is_typed() {
    let (endpoint, _) = script(vec![
        head_answer("404 Not Found", &[]),
        head_answer("500 Internal Server Error", &[]),
        head_answer("200 OK", &[ETAG, MODIFIED]),
        head_answer("200 OK", &[LENGTH, MODIFIED]),
        head_answer("200 OK", &[LENGTH, ETAG]),
        head_answer("200 OK", &[LENGTH, ETAG, "last-modified: yesterday"]),
    ])
    .await;
    let s = store(endpoint);
    let mut errors = Vec::new();
    for _ in 0..6 {
        errors.push(s.head(&key()).await.unwrap_err());
    }
    assert!(
        matches!(&errors[0], ObjectStoreError::NotFound(k) if *k == key()),
        "{:?}",
        errors[0]
    );
    assert_eq!(service(&errors[1]).0, 500);
    let whys = [
        "missing or bad Content-Length",
        "no ETag",
        "missing or bad Last-Modified",
        "missing or bad Last-Modified",
    ];
    for (error, why) in errors[2..].iter().zip(whys) {
        let want = format!("HEAD of cas/seg-1: {why}");
        assert!(
            matches!(error, ObjectStoreError::Protocol(m) if *m == want),
            "{error:?}"
        );
    }
}

/// Asserts that a HEAD sent on a connection that closes before the answer is sent again,
/// that it gives up after the sends of a ranged read (three) with the transport error, and
/// that an answer that is not a transport failure is not sent again.
#[tokio::test]
async fn a_head_is_sent_again_after_a_transport_failure_and_only_then() {
    let (endpoint, seen) = script(vec![
        String::new(),
        head_answer("200 OK", &[LENGTH, ETAG, MODIFIED]),
    ])
    .await;
    let s = store(endpoint);
    let head = s.head(&key()).await.expect("one dropped connection");
    assert_eq!(head.size, 7);
    assert_eq!(seen.lock().unwrap().len(), 2);

    let (endpoint, seen) = script(vec![String::new(); 3]).await;
    let err = store(endpoint).head(&key()).await.unwrap_err();
    assert!(matches!(err, ObjectStoreError::Transport(_)), "{err}");
    assert_eq!(seen.lock().unwrap().len(), 3);

    let (endpoint, seen) = script(vec![head_answer("404 Not Found", &[])]).await;
    store(endpoint).head(&key()).await.unwrap_err();
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// Asserts that a whole-object read and a stamped listing are each sent again after a
/// connection that closes before the answer and then give the answer, and that a replace on
/// such a connection is sent once and fails with the transport error.
#[tokio::test]
async fn reads_are_sent_again_after_a_transport_failure_and_a_replace_is_not() {
    let hello = answer("200 OK", &[], "hello");
    let (endpoint, seen) = script(vec![String::new(), hello]).await;
    let got = store(endpoint).get_all(&key()).await.unwrap();
    assert_eq!(got, "hello");
    assert_eq!(seen.lock().unwrap().len(), 2);

    let page = "<ListBucketResult><IsTruncated>false</IsTruncated>\
                <Contents><Key>p/a</Key><Size>1</Size>\
                <LastModified>2009-10-12T17:50:30.000Z</LastModified><ETag>\"e1\"</ETag></Contents>\
                </ListBucketResult>";
    let page = answer("200 OK", &[], page);
    let (endpoint, seen) = script(vec![String::new(), page]).await;
    let s = store(endpoint);
    let prefix = KeyPrefix::new("p/").unwrap();
    let size = PageSize::new(3).unwrap();
    let listed = s.list_stamped(&prefix, None, size).await.unwrap();
    assert_eq!(listed.objects.len(), 1);
    assert_eq!(seen.lock().unwrap().len(), 2);

    let (endpoint, seen) = script(vec![String::new()]).await;
    let s = store(endpoint);
    let k = key();
    let put = s.put_if_match(&k, Bytes::from("x"), "\"t\"");
    let err = put.await.unwrap_err();
    assert!(matches!(err, ObjectStoreError::Transport(_)), "{err}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// Asserts that a whole-object read is a GET with no `Range` that gives the body, that 404
/// is `NotFound`, and that another status is a `Service` error.
#[tokio::test]
async fn a_whole_object_read_sends_no_range_and_is_typed_when_it_fails() {
    let (endpoint, seen) = script(vec![
        answer("200 OK", &[], "hello"),
        answer("404 Not Found", &[], NO_SUCH_KEY),
        answer("500 Internal Server Error", &[], ""),
    ])
    .await;
    let s = store(endpoint);
    assert_eq!(s.get_all(&key()).await.unwrap(), "hello");
    let missing = s.get_all(&key()).await.unwrap_err();
    assert!(matches!(&missing, ObjectStoreError::NotFound(k) if *k == key()));
    let failed = s.get_all(&key()).await.unwrap_err();
    assert_eq!(service(&failed).0, 500);

    let heads = seen.lock().unwrap();
    let first = heads[0].to_ascii_lowercase();
    assert!(
        first.starts_with("get /test-bucket/cas/seg-1 http/1.1\r\n"),
        "{first}"
    );
    assert!(!first.contains("\r\nrange:"), "{first}");
}

/// Asserts that a stamped listing is the ListObjectsV2 request of a plain listing, reads the
/// time of last write of each object, and is a `Protocol` error when an object has none.
#[tokio::test]
async fn a_stamped_listing_sends_a_list_request_and_reads_the_times() {
    let page = "<ListBucketResult><IsTruncated>false</IsTruncated>\
                <Contents><Key>p/a</Key><Size>1</Size>\
                <LastModified>2009-10-12T17:50:30.000Z</LastModified><ETag>\"e1\"</ETag></Contents>\
                </ListBucketResult>";
    let untimed = "<ListBucketResult><IsTruncated>false</IsTruncated>\
                   <Contents><Key>p/a</Key><Size>1</Size></Contents></ListBucketResult>";
    let (endpoint, seen) = script(vec![
        answer("200 OK", &[], page),
        answer("200 OK", &[], untimed),
    ])
    .await;
    let s = store(endpoint);
    let prefix = KeyPrefix::new("p/").unwrap();
    let size = PageSize::new(3).unwrap();
    let listed = s.list_stamped(&prefix, None, size).await.unwrap();
    assert_eq!(listed.next, None);
    assert_eq!(listed.objects.len(), 1);
    assert_eq!(listed.objects[0].key.as_str(), "p/a");
    assert_eq!(listed.objects[0].size, 1);
    assert_eq!(listed.objects[0].modified_millis, 1_255_369_830_000);
    assert_eq!(listed.objects[0].etag, "\"e1\"");

    let err = s.list_stamped(&prefix, None, size).await.unwrap_err();
    assert!(matches!(err, ObjectStoreError::Protocol(_)), "{err}");

    let heads = seen.lock().unwrap();
    assert!(
        heads[0].starts_with("GET /test-bucket?list-type=2&max-keys=3&prefix=p%2F HTTP/1.1"),
        "{}",
        heads[0]
    );
}

const CONFLICT: &str = "<Error><Code>ConditionalRequestConflict</Code><Message>m</Message></Error>";

/// The store of a service that claims conditional puts.
fn conditional(endpoint: String) -> S3Store {
    let capabilities = Capabilities {
        conditional_put: true,
        object_lock: false,
    };
    store_with(endpoint, capabilities)
}

/// Asserts that a tagged create is a PUT carrying `If-None-Match: *` and no `If-Match`, both
/// signed as the request is, and gives the `ETag` of the answer; that a 412 is `AlreadyExists`
/// naming the key; and that a store that does not claim conditional puts is refused before any
/// request.
#[tokio::test]
async fn a_tagged_create_sends_if_none_match_and_gives_the_etag() {
    let created = answer("200 OK", &["etag: \"new\""], "");
    let refused = answer("412 Precondition Failed", &[], FAILED);
    let (endpoint, seen) = script(vec![created, refused]).await;
    let s = conditional(endpoint);
    let tag = s.put_new_tagged(&key(), Bytes::from("abc")).await.unwrap();
    assert_eq!(tag, "\"new\"");
    let again = s.put_new_tagged(&key(), Bytes::from("abc")).await;
    assert!(matches!(again, Err(ObjectStoreError::AlreadyExists(k)) if k == key()));
    {
        let heads = seen.lock().unwrap();
        let put = heads[0].to_ascii_lowercase();
        assert!(
            put.starts_with("put /test-bucket/cas/seg-1 http/1.1\r\n"),
            "{put}"
        );
        assert!(put.contains("\r\nif-none-match: *\r\n"), "{put}");
        assert!(!put.contains("if-match: \""), "{put}");
        let signed = "signedheaders=host;if-none-match;x-amz-content-sha256;x-amz-date";
        assert!(put.contains(signed), "{put}");
    }

    let (endpoint, seen) = script(vec![]).await;
    let refused = store(endpoint).put_new_tagged(&key(), Bytes::new()).await;
    assert!(matches!(refused, Err(ObjectStoreError::Unsupported(_))));
    assert!(seen.lock().unwrap().is_empty());
}

/// Asserts that a replace carries `If-Match`, signed, and gives the `ETag` of the answer.
#[tokio::test]
async fn a_replace_sends_if_match_and_gives_the_etag() {
    let replaced = answer("200 OK", &["etag: \"new\""], "");
    let (endpoint, seen) = script(vec![replaced]).await;
    let s = store(endpoint);
    let replace = s.put_if_match(&key(), Bytes::from("abc"), "\"old\"").await;
    assert_eq!(replace.unwrap(), "\"new\"");

    let heads = seen.lock().unwrap();
    let put = heads[0].to_ascii_lowercase();
    assert!(put.contains("\r\nif-match: \"old\"\r\n"), "{put}");
    let signed = "signedheaders=host;if-match;x-amz-content-sha256;x-amz-date";
    assert!(put.contains(signed), "{put}");
}

/// Asserts that a conditional write the store answers with 409 is sent once and is that answer, a
/// `Service` error with status 409 and the code `ConditionalRequestConflict`, whatever the write
/// (a tagged create, a replace): the outcome is unknown, so the write is not sent again, and a
/// HEAD that follows shows the object of the writer that won, here the writer whose write the 409
/// answered.
#[tokio::test]
async fn a_write_answered_409_is_sent_once_and_the_object_tells_who_won() {
    let conflict = answer("409 Conflict", &[], CONFLICT);
    let landed = head_answer("200 OK", &[LENGTH, "etag: \"mine\"", MODIFIED]);
    let script_of = vec![conflict.clone(), landed];
    let (endpoint, seen) = script(script_of).await;
    let s = conditional(endpoint);
    let lost = s.put_new_tagged(&key(), Bytes::from("abc")).await;
    assert_eq!(
        service(&lost.unwrap_err()),
        (409, "ConditionalRequestConflict")
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    let head = s.head(&key()).await.unwrap();
    assert_eq!(head.etag, "\"mine\"");

    let (endpoint, seen) = script(vec![conflict]).await;
    let s = store(endpoint);
    let body = Bytes::from("abc");
    let replace = s.put_if_match(&key(), body, "\"old\"").await;
    assert_eq!(
        service(&replace.unwrap_err()),
        (409, "ConditionalRequestConflict")
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// Asserts that a read of the whole object gives its bytes and the entity tag of the same answer
/// (no tag when the answer has none), and that a missing object is `NotFound`.
#[tokio::test]
async fn a_whole_object_read_gives_the_tag_of_its_own_answer() {
    let (endpoint, _) = script(vec![
        answer("200 OK", &[ETAG], "hello"),
        answer("200 OK", &[], "world"),
        answer("404 Not Found", &[], NO_SUCH_KEY),
    ])
    .await;
    let s = store(endpoint);
    let first = s.get_all_tagged(&key()).await.unwrap();
    assert_eq!(first, (Bytes::from("hello"), Some("\"abc\"".into())));
    let second = s.get_all_tagged(&key()).await.unwrap();
    assert_eq!(second, (Bytes::from("world"), None));
    let missing = s.get_all_tagged(&key()).await.unwrap_err();
    assert!(matches!(&missing, ObjectStoreError::NotFound(k) if *k == key()));
}
