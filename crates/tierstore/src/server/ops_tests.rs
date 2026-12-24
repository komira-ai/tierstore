//! The S3 operations, through `Server::handle`, over a proxy with in-memory tiers.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, StatusCode};
use sha2::Sha256;
use tokio::time::Instant;

use crate::{ByteRange, Error, MemoryBackend, Op, ProxyConfig, TestClock, Window};

use super::auth::sign;
use super::ops::asked;
use super::testing::{
    BUCKET, CHECKSUMS, KEY_ID, NOW, Plain, Reply, Rig, SECRET, Scripted, Step, checksum,
    live_proxy, texts,
};
use super::{Server, ServerConfig};
use crate::Backend;
use sha2::Digest;

const MEBIBYTE: u64 = 1 << 20;

fn tag_of(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

/// The keys of a listing answer.
fn keys(body: &str) -> Vec<String> {
    texts(body, "Key")
}

/// Asserts that an object put through the server is in the hot tier, is read back whole with
/// its tag, time and length, is described by a head, and is gone after a delete, which
/// succeeds for a key that is not there; and that every answer has a request id of its own.
#[tokio::test(start_paused = true)]
async fn an_object_is_put_read_described_and_deleted() {
    let rig = Rig::new(MEBIBYTE).await;
    let put = rig.put("cas/a", b"hello world").await;
    assert_eq!(put.status, StatusCode::OK);
    let stored = rig.hot_mem.get("cas/a", None).await.unwrap();
    assert_eq!(stored, Bytes::from_static(b"hello world"));
    let got = rig.get("cas/a", None).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.body, "hello world");
    let tag = tag_of(b"hello world");
    assert_eq!(got.header("etag"), format!("\"{tag}\""));
    let modified = got.header("last-modified");
    assert_eq!(modified, "Fri, 15 Jan 2027 08:00:00 GMT");
    assert_eq!(got.header("accept-ranges"), "bytes");
    assert_eq!(got.header("content-type"), "application/octet-stream");
    let head = rig.call("HEAD", "cas/a", b"").await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(head.body, "");
    assert_eq!(head.header("content-length"), "11");
    assert_eq!(head.header("etag"), got.header("etag"));
    let deleted = rig.call("DELETE", "cas/a", b"").await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let gone = rig.get("cas/a", None).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert_eq!(gone.code(), "NoSuchKey");
    assert_eq!(gone.header("content-type"), "application/xml");
    // The delete left its entry for the reconciler; one step releases it, so that the next delete
    // does not wait for the release.
    rig.settle().await;
    let again = rig.call("DELETE", "cas/a", b"").await;
    assert_eq!(again.status, StatusCode::NO_CONTENT);
    let absent = rig.call("HEAD", "cas/a", b"").await;
    assert_eq!(absent.status, StatusCode::NOT_FOUND);
    assert_eq!(put.header("x-amz-request-id").len(), 16);
    let first = gone.header("x-amz-request-id");
    let second = again.header("x-amz-request-id");
    assert_ne!(first, second);
}

/// Asserts that a put only creates: a second put of a key is `PreconditionFailed` with or
/// without `If-None-Match: *`, the first object is kept, and a put without the header of a key
/// that is not there creates it.
#[tokio::test(start_paused = true)]
async fn a_put_creates_and_never_replaces() {
    let rig = Rig::new(MEBIBYTE).await;
    assert_eq!(rig.put("k", b"one").await.status, StatusCode::OK);
    let again = rig.put("k", b"two").await;
    assert_eq!(again.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(again.code(), "PreconditionFailed");
    let plain = rig.call("PUT", "k", b"three").await;
    assert_eq!(plain.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(rig.get("k", None).await.body, "one");
    let fresh = rig.call("PUT", "j", b"plain").await;
    assert_eq!(fresh.status, StatusCode::OK);
    assert_eq!(rig.get("j", None).await.body, "plain");
}

/// Asserts that a put with `If-Match` is refused with `PreconditionFailed` for another tag,
/// `NoSuchKey` for a key that is not there, and `NotImplemented` for the tag the object has
/// (it cannot be replaced), and that an `If-None-Match` other than `*` is `NotImplemented`;
/// the object is never changed.
#[tokio::test(start_paused = true)]
async fn a_put_with_if_match_never_replaces() {
    let rig = Rig::new(MEBIBYTE).await;
    rig.put("k", b"one").await;
    let (uri, absent) = (format!("/{BUCKET}/k"), format!("/{BUCKET}/absent"));
    let wrong = [("if-match", "\"nope\"")];
    let other = rig.send("PUT", &uri, &wrong, b"two").await;
    assert_eq!(other.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(other.code(), "PreconditionFailed");
    let own = tag_of(b"one");
    let quoted = format!("\"{own}\"");
    let right = [("if-match", quoted.as_str())];
    let same = rig.send("PUT", &uri, &right, b"two").await;
    assert_eq!(same.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(same.code(), "NotImplemented");
    let unquoted = [("if-match", own.as_str())];
    let bare = rig.send("PUT", &uri, &unquoted, b"two").await;
    assert_eq!(bare.status, StatusCode::NOT_IMPLEMENTED);
    let anything = [("if-match", "\"x\"")];
    let missing = rig.send("PUT", &absent, &anything, b"two").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.code(), "NoSuchKey");
    let strange = [("if-none-match", "\"x\"")];
    let odd = rig.send("PUT", &uri, &strange, b"two").await;
    assert_eq!(odd.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(rig.get("k", None).await.body, "one");
}

/// Asserts what a `Range` header asks for, of an object of ten bytes: single ranges are cut at
/// the end, suffixes are the last bytes (all of it if longer), and what is not one valid range
/// is the whole object.
#[test]
fn a_range_header_means_what_s3_says() {
    let window = |range| Window::of(asked(range), 10);
    let part = |start, len| Window::Part(ByteRange::new(start, len));
    assert_eq!(window(None), Window::Whole);
    assert_eq!(window(Some("bytes=0-4")), part(0, 5));
    assert_eq!(window(Some("bytes=8-100")), part(8, 2));
    assert_eq!(window(Some("bytes=3-")), part(3, 7));
    assert_eq!(window(Some("bytes=-4")), part(6, 4));
    assert_eq!(window(Some("bytes=-40")), part(0, 10));
    assert_eq!(window(Some("bytes=10-")), Window::Unsatisfiable);
    assert_eq!(window(Some("bytes=-0")), Window::Unsatisfiable);
    assert_eq!(
        Window::of(asked(Some("bytes=0-0")), 0),
        Window::Unsatisfiable
    );
    let not_ranges = [
        "bytes=5-2",
        "bytes=-",
        "bytes=5",
        "items=0-1",
        "bytes=a-b",
        "bytes=0-1,3-4",
    ];
    for whole in not_ranges {
        assert_eq!(window(Some(whole)), Window::Whole, "{whole}");
    }
}

/// Asserts that a ranged get answers 206 with the bytes and an exact `Content-Range`, that what
/// is not a valid single range is answered with the whole object, and that a range that starts
/// at the end is `InvalidRange` with the size.
#[tokio::test(start_paused = true)]
async fn a_ranged_get_answers_the_bytes_and_the_range() {
    let rig = Rig::new(MEBIBYTE).await;
    rig.put("k", b"0123456789").await;
    let partial = StatusCode::PARTIAL_CONTENT;
    let cases = [
        ("bytes=2-4", partial, "234", "bytes 2-4/10"),
        ("bytes=8-100", partial, "89", "bytes 8-9/10"),
        ("bytes=7-", partial, "789", "bytes 7-9/10"),
        ("bytes=-3", partial, "789", "bytes 7-9/10"),
        ("bytes=-100", partial, "0123456789", "bytes 0-9/10"),
        ("bytes=0-0", partial, "0", "bytes 0-0/10"),
        ("bytes=5-2", StatusCode::OK, "0123456789", ""),
        ("bytes=0-1,3-4", StatusCode::OK, "0123456789", ""),
    ];
    for (range, status, body, content_range) in cases {
        let reply = rig.get("k", Some(range)).await;
        assert_eq!(reply.status, status, "{range}");
        assert_eq!(reply.body, body, "{range}");
        assert_eq!(reply.header("content-range"), content_range, "{range}");
    }
    let past = rig.get("k", Some("bytes=10-")).await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(past.code(), "InvalidRange");
    assert_eq!(past.header("content-range"), "bytes */10");
    rig.put("empty", b"").await;
    assert_eq!(rig.get("empty", None).await.body, "");
    let empty = rig.get("empty", Some("bytes=0-0")).await;
    assert_eq!(empty.status, StatusCode::RANGE_NOT_SATISFIABLE);
}

/// Asserts that an object only the cold tier holds is described by a head without being copied,
/// and read, whole or by range, with the same answers as one in the hot tier; a read of a range
/// asks for no copy-back, and a read of the whole object asks for one on the entry of the key and
/// copies nothing itself.
#[tokio::test(start_paused = true)]
async fn an_object_of_the_cold_tier_is_read_and_its_copy_back_asked_for() {
    let rig = Rig::new(MEBIBYTE).await;
    let body = Bytes::from_static(b"0123456789");
    rig.cold_mem.put("cold", body.clone()).await.unwrap();
    let head = rig.call("HEAD", "cold", b"").await;
    assert_eq!(head.header("content-length"), "10");
    assert!(rig.hot_mem.get("cold", None).await.is_err());
    let part = rig.get("cold", Some("bytes=2-4")).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body, "234");
    assert_eq!(part.header("content-range"), "bytes 2-4/10");
    assert!(rig.hot_mem.get("cold", None).await.is_err());
    let whole = rig.get("cold", None).await;
    assert_eq!(whole.body, "0123456789");
    rig.copy_back_asked("cold").await;
    assert!(rig.hot_mem.get("cold", None).await.is_err());
}

async fn put_all(rig: &Rig, names: &[&str]) {
    for name in names {
        assert_eq!(rig.put(name, b"x").await.status, StatusCode::OK);
    }
}

/// Asserts that a listing in pages of two follows the continuation tokens through all the
/// keys with the prefix, once each in order, and that the last page is not truncated.
#[tokio::test(start_paused = true)]
async fn a_listing_pages_through_the_keys_with_the_prefix() {
    let rig = Rig::new(MEBIBYTE).await;
    put_all(&rig, &["k1", "k2", "k3", "k4", "k5", "other"]).await;
    let mut seen = Vec::new();
    let mut pages = 0;
    let mut query = "prefix=k&max-keys=2".to_owned();
    loop {
        let page = rig.list(&query).await;
        assert_eq!(page.status, StatusCode::OK);
        assert_eq!(texts(&page.body, "MaxKeys"), ["2"]);
        seen.extend(keys(&page.body));
        pages += 1;
        let next = texts(&page.body, "NextContinuationToken");
        let Some(token) = next.first() else {
            assert_eq!(texts(&page.body, "IsTruncated"), ["false"]);
            break;
        };
        assert_eq!(texts(&page.body, "IsTruncated"), ["true"]);
        query = format!("prefix=k&max-keys=2&continuation-token={token}");
    }
    assert_eq!(seen, ["k1", "k2", "k3", "k4", "k5"]);
    assert_eq!(pages, 3);
}

/// Asserts the edges of a page: exactly as many keys as the page holds is not truncated, one
/// more is; `start-after` starts after a key that need not exist; a continuation token wins
/// over `start-after`; a listing merges the keys of both tiers; and a size of more than 1000
/// is 1000.
#[tokio::test(start_paused = true)]
async fn a_listing_starts_where_it_is_told_and_merges_the_tiers() {
    let rig = Rig::new(MEBIBYTE).await;
    put_all(&rig, &["k1", "k2", "k3"]).await;
    let cold = Bytes::from_static(b"c");
    rig.cold_mem.put("k0", cold).await.unwrap();
    let all = rig.list("max-keys=4").await;
    assert_eq!(keys(&all.body), ["k0", "k1", "k2", "k3"]);
    assert_eq!(texts(&all.body, "IsTruncated"), ["false"]);
    let short = rig.list("max-keys=3").await;
    assert_eq!(keys(&short.body), ["k0", "k1", "k2"]);
    assert_eq!(texts(&short.body, "IsTruncated"), ["true"]);
    let token = hex::encode("k2");
    let next = texts(&short.body, "NextContinuationToken");
    assert_eq!(next, [token.as_str()]);
    let after = rig.list("start-after=k1").await;
    assert_eq!(keys(&after.body), ["k2", "k3"]);
    let between = rig.list("start-after=k1x").await;
    assert_eq!(keys(&between.body), ["k2", "k3"]);
    let both_query = format!("start-after=k0&continuation-token={token}");
    let both = rig.list(&both_query).await;
    assert_eq!(keys(&both.body), ["k3"]);
    let large = rig.list("max-keys=5000").await;
    assert_eq!(texts(&large.body, "MaxKeys"), ["1000"]);
    let empty = rig.list("prefix=zzz").await;
    assert_eq!(texts(&empty.body, "KeyCount"), ["0"]);
}

/// Asserts that a listing is refused when its size is not a whole number from 0 to 2147483647 or its token
/// is not one the server gave (not hex, or hex of bytes that are not text), and that anything
/// but ListObjectsV2 or with a parameter this server does not know (`unheard-of`) is
/// `NotImplemented`. (`versions` is ListObjectVersions: see `list_versions_tests`.)
#[tokio::test(start_paused = true)]
async fn a_listing_with_a_bad_argument_is_refused() {
    let rig = Rig::new(MEBIBYTE).await;
    let bad = [
        "max-keys=-1",
        "max-keys=many",
        "continuation-token=zz",
        "continuation-token=ff",
    ];
    for query in bad {
        let reply = rig.list(query).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(reply.code(), "InvalidArgument", "{query}");
    }
    let unsupported = rig.list("unheard-of").await;
    assert_eq!(unsupported.status, StatusCode::NOT_IMPLEMENTED);
}

/// Asserts that creating and heading the served bucket succeed, another bucket is
/// `NoSuchBucket`, and the calls this server does not do are `NotImplemented`: another method,
/// a subresource of an object, a multipart parameter on a plain read, a listing of the bucket
/// that names an upload id and not `uploads`, a post with no upload, a post with a part number
/// and no upload id. (The delete of the bucket has tests of its own, in `bucket_life_tests`.)
#[tokio::test(start_paused = true)]
async fn the_bucket_calls_and_the_calls_that_are_not_done() {
    let rig = Rig::new(MEBIBYTE).await;
    let bucket = format!("/{BUCKET}");
    let created = rig.send("PUT", &bucket, &[], b"").await;
    assert_eq!(created.status, StatusCode::OK);
    let described = rig.send("HEAD", &bucket, &[], b"").await;
    assert_eq!(described.status, StatusCode::OK);
    let other = rig.send("GET", "/other-bucket/k", &[], b"").await;
    assert_eq!(other.status, StatusCode::NOT_FOUND);
    assert_eq!(other.code(), "NoSuchBucket");
    let patch = format!("{bucket}/k");
    let not_done = [
        rig.send("PATCH", &patch, &[], b"").await,
        rig.call("GET", "k?acl", b"").await,
        rig.call("GET", "k?partNumber=1", b"").await,
        rig.send("GET", &format!("{bucket}?uploadId=u"), &[], b"")
            .await,
        rig.call("POST", "k", b"").await,
        rig.call("POST", "k?partNumber=1", b"").await,
    ];
    for reply in not_done {
        assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(reply.code(), "NotImplemented");
    }
}

/// Asserts what the server answers, today, to a `tree` subresource of the bucket (`POST`,
/// `GET` and `DELETE` of `/<bucket>?tree`) while no handler for it exists: the same
/// `NotImplemented` (501) as any query parameter it does not know, with its fixed text, and
/// nothing stored or listed by the call. A client that falls back on this answer reads it
/// as "no create-tree here".
#[tokio::test(start_paused = true)]
async fn unknown_tree_subresource_answers_as_before_the_endpoint() {
    let rig = Rig::new(MEBIBYTE).await;
    rig.put("a", b"x").await;
    for method in ["POST", "GET", "DELETE"] {
        let reply = rig
            .send(method, &format!("/{BUCKET}?tree"), &[], b"{}")
            .await;
        assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED, "{method}");
        assert_eq!(reply.code(), "NotImplemented", "{method}");
        assert_eq!(
            texts(&reply.body, "Message").concat(),
            "this query parameter is not supported",
            "{method}"
        );
    }
    let listed = rig.list("").await;
    assert_eq!(texts(&listed.body, "Key"), ["a"]);
    assert_eq!(rig.get("a", None).await.body, "x");
}

/// Asserts how the store's failures are answered: no room in either tier (the hot tier full, and
/// then the cold tier the put turns to) is `XMinioStorageFull` (507) without `Retry-After`, a tier
/// that does not answer is `ServiceUnavailable` (503), and any other failure is `InternalError`
/// (500) with its text.
#[tokio::test(start_paused = true)]
async fn the_failures_of_the_store_are_answered_with_their_codes() {
    let rig = Rig::new(MEBIBYTE).await;
    let no_room_hot = Error::Full("hot".to_owned());
    let no_room_cold = Error::Full("cold".to_owned());
    rig.hot.fail_next_with(Op::Put, no_room_hot);
    rig.cold.fail_next_with(Op::Put, no_room_cold);
    let full = rig.put("a", b"x").await;
    assert_eq!(full.status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(full.code(), "XMinioStorageFull");
    assert_eq!(full.header("retry-after"), "");
    rig.cold.fail_next(Op::Head, 1);
    let down = rig.put("b", b"x").await;
    assert_eq!(down.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(down.code(), "ServiceUnavailable");
    rig.put("c", b"x").await;
    let boom = Error::Other("/srv/tier/boom: disk detail".to_owned());
    rig.hot.fail_next_with(Op::Get, boom);
    let failed = rig.get("c", None).await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(failed.code(), "InternalError");
    let message = texts(&failed.body, "Message").concat();
    assert_eq!(message, "We encountered an internal error.");
    assert!(!failed.body.contains("boom"));
}

/// Asserts that a request whose body is not the one the signature covers is refused before
/// anything is stored, and that a request with no signature is `AccessDenied`.
#[tokio::test(start_paused = true)]
async fn a_forged_body_and_a_missing_signature_are_refused() {
    let rig = Rig::new(MEBIBYTE).await;
    let uri = format!("/{BUCKET}/k");
    let (parts, _) = sign(&rig.config, "PUT", &uri, &[], b"abc").into_parts();
    let forged = Request::from_parts(parts, Full::new(Bytes::from_static(b"abd")));
    let reply = rig.send_raw(forged).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.code(), "XAmzContentSHA256Mismatch");
    let head = rig.call("HEAD", "k", b"").await;
    assert_eq!(head.status, StatusCode::NOT_FOUND);
    let builder = Request::builder().method("GET").uri(uri);
    let unsigned = builder.body(Full::new(Bytes::new())).unwrap();
    let refused = rig.send_raw(unsigned).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.code(), "AccessDenied");
}

/// Asserts that a body of the limit is taken and a longer one is `EntityTooLarge` (413).
#[tokio::test(start_paused = true)]
async fn a_body_over_the_limit_is_refused() {
    let rig = Rig::with(MEBIBYTE, |config| config.max_request_bytes = 4).await;
    assert_eq!(rig.put("fits", b"1234").await.status, StatusCode::OK);
    let over = rig.put("over", b"12345").await;
    assert_eq!(over.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(over.code(), "EntityTooLarge");
}

/// Starts a multipart upload of `key` and gives its id.
pub(super) async fn start(rig: &Rig, key: &str) -> String {
    let uri = format!("{key}?uploads");
    let started = rig.call("POST", &uri, b"").await;
    assert_eq!(started.status, StatusCode::OK);
    texts(&started.body, "UploadId").concat()
}

/// Uploads a part.
pub(super) async fn upload(rig: &Rig, key: &str, id: &str, number: u32, body: &[u8]) -> Reply {
    let query = format!("{key}?partNumber={number}&uploadId={id}");
    rig.call("PUT", &query, body).await
}

/// Completes the upload `id` of `key` with this body.
async fn complete(rig: &Rig, key: &str, id: &str, body: &str) -> Reply {
    let uri = format!("{key}?uploadId={id}");
    rig.call("POST", &uri, body.as_bytes()).await
}

/// The body that completes an upload with these parts: a number and an ETag for each.
pub(super) fn completion(parts: &[(u32, &str)]) -> String {
    let mut xml = "<CompleteMultipartUpload>".to_owned();
    for (number, etag) in parts {
        let part = format!("<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>");
        xml.push_str(&part);
    }
    xml.push_str("</CompleteMultipartUpload>");
    xml
}

/// Asserts that an upload in parts is put together in the hot tier: each part answers its ETag,
/// the completion creates the parts joined in the order named, the answer names the key and has
/// the content tag of the object, which is the one a head gives, the object is in the hot tier
/// and not in the cold tier, a read finds it there, the reconciler then copies it to the cold
/// tier, and the upload is gone after. The cold tier saw no part.
#[tokio::test(start_paused = true)]
async fn a_multipart_upload_is_completed_into_one_object_in_the_hot_tier() {
    let rig = Rig::new(MEBIBYTE).await;
    let id = start(&rig, "big").await;
    let two = upload(&rig, "big", &id, 2, b"world").await;
    let one = upload(&rig, "big", &id, 1, b"hello ").await;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.header("etag"), format!("\"{}\"", tag_of(b"hello ")));
    let body = completion(&[(1, one.header("etag")), (2, two.header("etag"))]);
    let done = complete(&rig, "big", &id, &body).await;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(texts(&done.body, "Key"), ["big"]);
    let tag = format!("\"{}\"", tag_of(b"hello world"));
    assert_eq!(texts(&done.body, "ETag").concat(), tag);
    assert_eq!(rig.hot_mem.get("big", None).await.unwrap(), "hello world");
    assert!(rig.cold_mem.get("big", None).await.is_err());
    // The completion is a put on the entry of the key, which finds the object and refuses first.
    let again = complete(&rig, "big", &id, &body).await;
    assert_eq!(again.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(again.code(), "PreconditionFailed");
    let head = rig.call("HEAD", "big", b"").await;
    assert_eq!(head.header("etag"), tag);
    assert_eq!(rig.get("big", None).await.body, "hello world");
    rig.settle().await;
    assert_eq!(rig.cold_mem.get("big", None).await.unwrap(), "hello world");
    assert_eq!(rig.hot.calls(Op::UploadPart), 2);
    assert_eq!(rig.cold.calls(Op::CreateUpload), 0);
    assert_eq!(rig.cold.calls(Op::UploadPart), 0);
    assert_eq!(rig.cold.calls(Op::CompleteUpload), 0);
}

/// Asserts that a completion that names parts wrongly is refused, and the upload stays open:
/// a part that was not uploaded, an ETag that is not the part's, parts out of order, a body
/// that is not a list of parts, and an empty list.
#[tokio::test(start_paused = true)]
async fn a_completion_that_names_the_parts_wrongly_is_refused() {
    let rig = Rig::new(MEBIBYTE).await;
    let id = start(&rig, "big").await;
    let one = upload(&rig, "big", &id, 1, b"a").await;
    let two = upload(&rig, "big", &id, 2, b"b").await;
    let (e1, e2) = (one.header("etag"), two.header("etag"));
    let cases = [
        (completion(&[(3, e1)]), "InvalidPart"),
        (completion(&[(1, "\"nope\"")]), "InvalidPart"),
        (completion(&[(2, e2), (1, e1)]), "InvalidPartOrder"),
        (completion(&[(1, e1), (1, e1)]), "InvalidPartOrder"),
        ("not a list".to_owned(), "MalformedXML"),
        (completion(&[]), "MalformedXML"),
    ];
    for (body, code) in cases {
        let reply = complete(&rig, "big", &id, &body).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{code}");
        assert_eq!(reply.code(), code);
    }
    assert!(rig.hot_mem.get("big", None).await.is_err());
    let both = completion(&[(1, e1), (2, e2)]);
    let done = complete(&rig, "big", &id, &both).await;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(rig.hot_mem.get("big", None).await.unwrap(), "ab");
}

/// Asserts that the calls on an upload the server does not hold are `NoSuchUpload`: a part,
/// a completion and an abort of an unknown id or of another key, and a part after an abort.
#[tokio::test(start_paused = true)]
async fn an_upload_that_is_not_held_is_no_such_upload() {
    let rig = Rig::new(MEBIBYTE).await;
    let id = start(&rig, "big").await;
    let one = upload(&rig, "big", &id, 1, b"a").await;
    let body = completion(&[(1, one.header("etag"))]);
    let wrong_key = complete(&rig, "other", &id, &body).await;
    assert_eq!(wrong_key.code(), "NoSuchUpload");
    let unknown = complete(&rig, "big", "nope", &body).await;
    assert_eq!(unknown.code(), "NoSuchUpload");
    let no_upload = upload(&rig, "big", "nope", 1, b"a").await;
    assert_eq!(no_upload.code(), "NoSuchUpload");
    let other_key = upload(&rig, "other", &id, 1, b"a").await;
    assert_eq!(other_key.code(), "NoSuchUpload");
    let other_abort = format!("other?uploadId={id}");
    let mismatch = rig.call("DELETE", &other_abort, b"").await;
    assert_eq!(mismatch.status, StatusCode::NOT_FOUND);
    let abort = format!("big?uploadId={id}");
    let aborted = rig.call("DELETE", &abort, b"").await;
    assert_eq!(aborted.status, StatusCode::NO_CONTENT);
    let late = upload(&rig, "big", &id, 2, b"a").await;
    assert_eq!(late.status, StatusCode::NOT_FOUND);
    let twice = rig.call("DELETE", &abort, b"").await;
    assert_eq!(twice.status, StatusCode::NOT_FOUND);
}

/// Asserts that a part needs an upload id and a part number from 1 to 10000, and that a
/// completion that finds the key taken, in the hot tier or in the cold tier, is
/// `PreconditionFailed` and leaves the upload open and the object as it was.
#[tokio::test(start_paused = true)]
async fn a_part_needs_its_arguments_and_a_completion_needs_a_free_key() {
    let rig = Rig::new(MEBIBYTE).await;
    let id = start(&rig, "big").await;
    let queries = [
        "big?partNumber=1".to_owned(),
        format!("big?uploadId={id}"),
        format!("big?partNumber=0&uploadId={id}"),
        format!("big?partNumber=10001&uploadId={id}"),
        format!("big?partNumber=one&uploadId={id}"),
    ];
    for query in queries {
        let reply = rig.call("PUT", &query, b"a").await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(reply.code(), "InvalidArgument", "{query}");
    }
    let last = upload(&rig, "big", &id, 10_000, b"a").await;
    assert_eq!(last.status, StatusCode::OK);
    rig.put("big", b"taken").await;
    let body = completion(&[(10_000, last.header("etag"))]);
    let refused = complete(&rig, "big", &id, &body).await;
    assert_eq!(refused.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(rig.get("big", None).await.body, "taken");
    assert!(rig.cold_mem.get("big", None).await.is_err());
    assert_eq!(rig.hot_mem.get("big", None).await.unwrap(), "taken");
    let cold = Bytes::from_static(b"c");
    rig.cold_mem.put("cold", cold).await.unwrap();
    let id = start(&rig, "cold").await;
    let part = upload(&rig, "cold", &id, 1, b"a").await;
    let body = completion(&[(1, part.header("etag"))]);
    let refused = complete(&rig, "cold", &id, &body).await;
    assert_eq!(refused.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(rig.cold_mem.get("cold", None).await.unwrap(), "c");
    rig.call("DELETE", "cold", b"").await;
    let done = complete(&rig, "cold", &id, &body).await;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(rig.hot_mem.get("cold", None).await.unwrap(), "a");
}

/// Asserts that a listing of more keys than the largest page has a second page: 1001 keys are
/// listed as 1000 and a token, and then the last key.
#[tokio::test(start_paused = true)]
async fn a_listing_of_more_than_a_thousand_keys_has_a_second_page() {
    let rig = Rig::new(MEBIBYTE).await;
    for number in 0..1001 {
        let key = format!("k{number:04}");
        rig.cold_mem.put(&key, Bytes::new()).await.unwrap();
    }
    let first = rig.list("").await;
    assert_eq!(keys(&first.body).len(), 1000);
    assert_eq!(texts(&first.body, "IsTruncated"), ["true"]);
    let token = texts(&first.body, "NextContinuationToken").concat();
    let second = rig.list(&format!("continuation-token={token}")).await;
    assert_eq!(keys(&second.body), ["k1000"]);
    assert_eq!(texts(&second.body, "IsTruncated"), ["false"]);
}

/// Reads the object `k` with one header.
async fn read_with(rig: &Rig, method: &str, name: &str, value: &str) -> Reply {
    let uri = format!("/{BUCKET}/k");
    rig.send(method, &uri, &[(name, value)], b"").await
}

/// Asserts the conditions of a read, for a get and for a head: `If-Match` of another tag is
/// `PreconditionFailed`, and of the tag of the object (also among others, and as `*`) is
/// served; `If-None-Match` of the tag of the object (also among others, and as `*`) is 304 with
/// the tag and no body, and of another tag is served. (The conditions on the time are in
/// `conditional_date_tests`.)
#[tokio::test(start_paused = true)]
async fn a_read_with_conditions_is_served_or_refused_as_s3_does() {
    let rig = Rig::new(MEBIBYTE).await;
    rig.put("k", b"one").await;
    let own = format!("\"{}\"", tag_of(b"one"));
    let listed = format!("\"x\", {own}");
    for method in ["GET", "HEAD"] {
        let served = [
            ("if-match", own.as_str()),
            ("if-match", "*"),
            ("if-match", listed.as_str()),
            ("if-none-match", "\"x\""),
        ];
        for (name, value) in served {
            let reply = read_with(&rig, method, name, value).await;
            assert_eq!(reply.status, StatusCode::OK, "{method} {name} {value}");
        }
        let wrong = read_with(&rig, method, "if-match", "\"x\"").await;
        assert_eq!(wrong.status, StatusCode::PRECONDITION_FAILED, "{method}");
        assert_eq!(wrong.code(), "PreconditionFailed", "{method}");
        for value in [own.as_str(), "*", listed.as_str()] {
            let same = read_with(&rig, method, "if-none-match", value).await;
            assert_eq!(same.status, StatusCode::NOT_MODIFIED, "{method} {value}");
            assert_eq!(same.header("etag"), own);
            assert_eq!(same.body, "");
        }
    }
}

/// Asserts that a copy header on a call that is not a `PUT` of an object is `NotImplemented` and
/// changes nothing: the start of an upload (`POST ?uploads`) and a delete that carry
/// `x-amz-copy-source` are refused with the text that says a copy is a `PUT` of an object, no
/// upload is begun, the key is not taken, and an object that exists is not deleted.
#[tokio::test(start_paused = true)]
async fn a_copy_header_on_a_call_that_is_not_a_put_is_not_implemented_and_changes_nothing() {
    let rig = Rig::new(MEBIBYTE).await;
    rig.put("from", b"one").await;
    rig.put("kept", b"two").await;
    let from = format!("/{BUCKET}/from");
    let source = [("x-amz-copy-source", from.as_str())];
    let start = rig
        .send("POST", &format!("/{BUCKET}/to?uploads"), &source, b"")
        .await;
    assert_eq!(start.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(start.code(), "NotImplemented");
    assert!(
        start.body.contains("a copy is a PUT of an object"),
        "{}",
        start.body
    );
    let delete = rig
        .send("DELETE", &format!("/{BUCKET}/kept"), &source, b"")
        .await;
    assert_eq!(delete.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(delete.code(), "NotImplemented");
    assert_eq!(rig.hot.calls(Op::CreateUpload), 0);
    assert_eq!(rig.cold.calls(Op::CreateUpload), 0);
    let absent = rig.call("HEAD", "to", b"").await;
    assert_eq!(absent.status, StatusCode::NOT_FOUND);
    assert_eq!(rig.get("kept", None).await.body, "two");
}

/// Sends a signed request for an object of the bucket and drops it after a second, as the
/// server does when the client goes away before the answer.
async fn dropped(rig: &Rig, method: &str, key: &str, body: &[u8]) {
    let uri = format!("/{BUCKET}/{key}");
    let request = sign(&rig.config, method, &uri, &[], body);
    let handling = rig.server.handle(request);
    let waited = tokio::time::timeout(Duration::from_secs(1), handling).await;
    assert!(waited.is_err());
}

/// Asserts that a call that changes the store is done to its end when its request is dropped
/// before the store has answered: a put leaves the object and its entry, a delete leaves
/// the key deleted, and the completion of an upload leaves the object in the hot tier.
#[tokio::test(start_paused = true)]
async fn a_request_that_is_dropped_still_changes_the_store() {
    let rig = Rig::new(MEBIBYTE).await;
    rig.put("gone", b"x").await;
    let id = start(&rig, "whole").await;
    let part = upload(&rig, "whole", &id, 1, b"a").await;
    let body = completion(&[(1, part.header("etag"))]);
    rig.hot.set_delay(Op::Put, Some(Duration::from_secs(10)));
    rig.hot.set_delay(Op::Delete, Some(Duration::from_secs(10)));
    let delay = Some(Duration::from_secs(10));
    rig.hot.set_delay(Op::CompleteUpload, delay);
    dropped(&rig, "PUT", "fresh", b"y").await;
    dropped(&rig, "DELETE", "gone", b"").await;
    let complete_key = format!("whole?uploadId={id}");
    dropped(&rig, "POST", &complete_key, body.as_bytes()).await;
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(rig.hot_mem.get("fresh", None).await.unwrap(), "y");
    assert!(rig.hot_mem.get("gone", None).await.is_err());
    assert_eq!(rig.hot_mem.get("whole", None).await.unwrap(), "a");
}

/// Sends a put to `uri` whose body is played by `steps`, and whose signature covers `signed`.
async fn play(
    rig: &Rig,
    uri: &str,
    extra: &[(&str, &str)],
    signed: &[u8],
    steps: Vec<Step>,
) -> Reply {
    let played = Scripted::new(steps);
    rig.send_played("PUT", uri, extra, signed, played).await
}

/// Sends a put of `key` with these extra headers.
async fn put_with(rig: &Rig, key: &str, extra: &[(&str, &str)], body: &[u8]) -> Reply {
    let uri = format!("/{BUCKET}/{key}");
    rig.send("PUT", &uri, extra, body).await
}

/// Asserts that a put with a checksum header the body comes to is stored, for each header
/// (`Content-MD5`, CRC-32, CRC-32C, SHA-1, SHA-256) alone and for all of them together.
#[tokio::test(start_paused = true)]
async fn a_put_whose_checksum_matches_is_stored() {
    let rig = Rig::new(MEBIBYTE).await;
    let body = b"hello checksums";
    for name in CHECKSUMS {
        let value = checksum(name, body);
        let reply = put_with(&rig, name, &[(name, value.as_str())], body).await;
        assert_eq!(reply.status, StatusCode::OK, "{name}");
        let stored = rig.hot_mem.get(name, None).await.unwrap();
        assert_eq!(stored, &body[..], "{name}");
    }
    let values: Vec<String> = CHECKSUMS.iter().map(|name| checksum(name, body)).collect();
    let names = CHECKSUMS.iter().copied();
    let all: Vec<(&str, &str)> = names.zip(values.iter().map(String::as_str)).collect();
    let reply = put_with(&rig, "all", &all, body).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(rig.hot_mem.get("all", None).await.unwrap(), &body[..]);
}

/// Asserts that a put whose body is not the one a checksum header claims is refused with 400
/// `BadDigest` naming the header and stores nothing, in either tier, for each
/// header, and that the same put with the right checksum then succeeds.
#[tokio::test(start_paused = true)]
async fn a_put_whose_checksum_does_not_match_is_refused_and_stores_nothing() {
    let rig = Rig::new(MEBIBYTE).await;
    let before = rig.hot_mem.list("").await.unwrap().len();
    for name in CHECKSUMS {
        let wrong = checksum(name, b"another body");
        let extra = [(name, wrong.as_str())];
        let reply = put_with(&rig, "k", &extra, b"the body").await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(reply.code(), "BadDigest", "{name}");
        let message = texts(&reply.body, "Message").concat();
        assert!(message.contains(name), "{name}");
    }
    assert_eq!(rig.hot_mem.list("").await.unwrap().len(), before);
    assert!(rig.cold_mem.list("").await.unwrap().is_empty());
    let right = checksum("x-amz-checksum-crc32", b"the body");
    let extra = [("x-amz-checksum-crc32", right.as_str())];
    let stored = put_with(&rig, "k", &extra, b"the body").await;
    assert_eq!(stored.status, StatusCode::OK);
}

/// Asserts that a checksum header that is not the base64 of a hash of the right length is 400
/// `InvalidDigest` (for CRC-64/NVMe too) and stores nothing.
#[tokio::test(start_paused = true)]
async fn a_put_with_a_malformed_checksum_stores_nothing() {
    let rig = Rig::new(MEBIBYTE).await;
    let puts = rig.hot.calls(Op::Put);
    for name in CHECKSUMS {
        for value in ["not base64!", "", "AAAA"] {
            let reply = put_with(&rig, "k", &[(name, value)], b"x").await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{name} {value:?}");
            assert_eq!(reply.code(), "InvalidDigest", "{name} {value:?}");
        }
    }
    assert_eq!(rig.hot.calls(Op::Put), puts);
    let head = rig.call("HEAD", "k", b"").await;
    assert_eq!(head.status, StatusCode::NOT_FOUND);
}

/// Asserts that a part whose body comes to the checksum a header claims is stored, for each
/// header, and that a part that does not is refused with `BadDigest`, a malformed header with
/// `InvalidDigest`, and a body that is not the one the signature covers with
/// `XAmzContentSHA256Mismatch`: none of them is stored, so a completion that names the part
/// is refused as `InvalidPart`, while the part sent right is.
#[tokio::test(start_paused = true)]
async fn a_part_is_stored_only_if_its_checksums_match() {
    let rig = Rig::new(MEBIBYTE).await;
    let id = start(&rig, "big").await;
    let text: &[u8] = b"the part";
    for name in CHECKSUMS {
        let wrong = checksum(name, b"another part");
        let extra = [(name, wrong.as_str())];
        let reply = upload_with(&rig, &id, 1, &extra, text).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(reply.code(), "BadDigest", "{name}");
        let malformed = upload_with(&rig, &id, 1, &[(name, "AAAA")], text).await;
        assert_eq!(malformed.code(), "InvalidDigest", "{name}");
    }
    let uri = format!("/{BUCKET}/big?partNumber=1&uploadId={id}");
    let (parts, _) = sign(&rig.config, "PUT", &uri, &[], text).into_parts();
    let forged = Request::from_parts(parts, Full::new(Bytes::from_static(b"the bart")));
    let forged = rig.send_raw(forged).await;
    assert_eq!(forged.code(), "XAmzContentSHA256Mismatch");
    let etag = format!("\"{}\"", tag_of(text));
    let body = completion(&[(1, etag.as_str())]);
    let missing = complete(&rig, "big", &id, &body).await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing.code(), "InvalidPart");
    for name in CHECKSUMS {
        let right = checksum(name, text);
        let extra = [(name, right.as_str())];
        let reply = upload_with(&rig, &id, 1, &extra, text).await;
        assert_eq!(reply.status, StatusCode::OK, "{name}");
        assert_eq!(reply.header("etag"), etag, "{name}");
    }
    let done = complete(&rig, "big", &id, &body).await;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(rig.hot_mem.get("big", None).await.unwrap(), "the part");
}

/// Uploads the part `number` of the upload `id` of `big` with these extra headers.
async fn upload_with(
    rig: &Rig,
    id: &str,
    number: u32,
    extra: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let uri = format!("/{BUCKET}/big?partNumber={number}&uploadId={id}");
    rig.send("PUT", &uri, extra, body).await
}

/// Asserts that a body that sends no byte for the idle time is answered 400 `RequestTimeout`
/// with `Connection: close` at that time, whether it is the body of a put or of a part, that
/// nothing is stored, and that no request is left in flight.
#[tokio::test(start_paused = true)]
async fn a_body_that_stalls_is_answered_at_the_idle_time_and_stores_nothing() {
    let idle = Duration::from_secs(5);
    let rig = Rig::with(MEBIBYTE, |config| config.body_idle_timeout = idle).await;
    let id = start(&rig, "big").await;
    let hour = Duration::from_secs(3600);
    let steps = || vec![Step::Data(b"abcd"), Step::Wait(hour), Step::Data(b"efgh")];
    let uri = format!("/{BUCKET}/k");
    let started = Instant::now();
    let stalled = play(&rig, &uri, &[], b"abcdefgh", steps()).await;
    assert_eq!(stalled.status, StatusCode::BAD_REQUEST);
    assert_eq!(stalled.code(), "RequestTimeout");
    assert_eq!(stalled.header("connection"), "close");
    let waited = started.elapsed();
    assert!(waited >= idle, "{waited:?}");
    assert!(waited < idle * 2, "{waited:?}");
    let part_uri = format!("/{BUCKET}/big?partNumber=1&uploadId={id}");
    let part = play(&rig, &part_uri, &[], b"abcdefgh", steps()).await;
    assert_eq!(part.code(), "RequestTimeout");
    assert_eq!(rig.server.in_flight(), 0);
    let head = rig.call("HEAD", "k", b"").await;
    assert_eq!(head.status, StatusCode::NOT_FOUND);
    let body = completion(&[(1, "\"x\"")]);
    let done = complete(&rig, "big", &id, &body).await;
    assert_eq!(done.code(), "InvalidPart");
}

/// Asserts that a body that is slow but steady is stored, whether it is the body of a put or of
/// a part: every wait is shorter than the idle time and the whole takes three times as long, and a
/// frame of trailers in the middle does not matter.
#[tokio::test(start_paused = true)]
async fn a_body_that_is_slow_but_steady_is_stored() {
    let idle = Duration::from_secs(5);
    let rig = Rig::with(MEBIBYTE, |config| config.body_idle_timeout = idle).await;
    let id = start(&rig, "big").await;
    let gap = || Step::Wait(Duration::from_secs(4));
    let steps = || {
        vec![
            Step::Data(b"ab"),
            gap(),
            Step::Trailers,
            Step::Data(b"cd"),
            gap(),
            Step::Data(b"ef"),
            gap(),
        ]
    };
    let uri = format!("/{BUCKET}/k");
    let started = Instant::now();
    let stored = play(&rig, &uri, &[], b"abcdef", steps()).await;
    assert_eq!(stored.status, StatusCode::OK);
    assert!(started.elapsed() >= Duration::from_secs(12));
    assert_eq!(rig.hot_mem.get("k", None).await.unwrap(), "abcdef");
    let part_uri = format!("/{BUCKET}/big?partNumber=1&uploadId={id}");
    let part = play(&rig, &part_uri, &[], b"abcdef", steps()).await;
    assert_eq!(part.status, StatusCode::OK);
    assert_eq!(part.header("etag"), format!("\"{}\"", tag_of(b"abcdef")));
}

/// Asserts that a body that fails in the middle is answered 400 `IncompleteBody` and stores
/// nothing, and that a part over the limit is 413 `EntityTooLarge` and is not stored, while a part
/// of the limit is.
#[tokio::test(start_paused = true)]
async fn a_body_that_fails_or_is_too_large_is_refused_and_stores_nothing() {
    let rig = Rig::with(MEBIBYTE, |config| config.max_request_bytes = 120).await;
    let id = start(&rig, "big").await;
    let uri = format!("/{BUCKET}/k");
    let steps = vec![Step::Data(b"ab"), Step::Fail];
    let cut = play(&rig, &uri, &[], b"abcd", steps).await;
    assert_eq!(cut.status, StatusCode::BAD_REQUEST);
    assert_eq!(cut.code(), "IncompleteBody");
    let part_uri = format!("/{BUCKET}/big?partNumber=1&uploadId={id}");
    let steps = vec![Step::Data(b"ab"), Step::Fail];
    let part = play(&rig, &part_uri, &[], b"abcd", steps).await;
    assert_eq!(part.code(), "IncompleteBody");
    let big = upload(&rig, "big", &id, 1, &[7_u8; 121]).await;
    assert_eq!(big.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(big.code(), "EntityTooLarge");
    let head = rig.call("HEAD", "k", b"").await;
    assert_eq!(head.status, StatusCode::NOT_FOUND);
    let body = completion(&[(1, "\"x\"")]);
    let done = complete(&rig, "big", &id, &body).await;
    assert_eq!(done.code(), "InvalidPart");
    let fits = upload(&rig, "big", &id, 1, &[7_u8; 120]).await;
    assert_eq!(fits.status, StatusCode::OK);
}

/// Asserts that a part whose body comes in several pieces, with a wait between, is stored as their
/// join by one call to the hot tier, and the object made of it reads back whole.
#[tokio::test(start_paused = true)]
async fn the_pieces_of_a_part_reach_the_backend_in_one_call() {
    let rig = Rig::new(MEBIBYTE).await;
    let id = start(&rig, "big").await;
    let wait = Step::Wait(Duration::from_secs(1));
    let steps = vec![
        Step::Data(b"one "),
        wait,
        Step::Data(b"two "),
        Step::Data(b"three"),
    ];
    let part_uri = format!("/{BUCKET}/big?partNumber=1&uploadId={id}");
    let sent = play(&rig, &part_uri, &[], b"one two three", steps).await;
    assert_eq!(sent.status, StatusCode::OK);
    assert_eq!(rig.hot.calls(Op::UploadPart), 1);
    let body = completion(&[(1, sent.header("etag"))]);
    let done = complete(&rig, "big", &id, &body).await;
    assert_eq!(done.status, StatusCode::OK);
    let joined = rig.hot_mem.get("big", None).await.unwrap();
    assert_eq!(joined, "one two three");
}

/// Asserts that a cold tier that does not do multipart uploads answers every call of one
/// `NotImplemented` (the provided methods of the backend): a start (which the cold tier gets only
/// because the hot tier is full), a part, a completion, an abort and a listing of the open
/// uploads.
#[tokio::test(start_paused = true)]
async fn a_cold_tier_without_multipart_uploads_answers_not_implemented() {
    let clock = Arc::new(TestClock::new());
    clock.set(NOW);
    let hot = Arc::new(MemoryBackend::with_clock(Arc::clone(&clock)));
    // A full hot tier is the only one that sends an upload to the cold tier.
    let usage = crate::journal::Usage {
        hot_bytes: MEBIBYTE,
        copy_lag: 0,
        time: 0,
    };
    let usage = Bytes::from(serde_json::to_vec(&usage).unwrap());
    hot.put(crate::journal::USAGE_KEY, usage).await.unwrap();
    let config = ProxyConfig::new("p1", MEBIBYTE, clock.clone());
    let proxy = live_proxy(hot, Arc::new(Plain), config).await.unwrap();
    let settings = ServerConfig::new(BUCKET, KEY_ID, SECRET, clock);
    let server = Server::new(Arc::new(proxy), settings.clone());
    let uploads = "/tier-bucket/k?uploads";
    let part = "/tier-bucket/k?partNumber=1&uploadId=u";
    let upload = "/tier-bucket/k?uploadId=u";
    let done = completion(&[(1, "x")]).into_bytes();
    let listing = "/tier-bucket?uploads";
    let calls = [
        ("POST", uploads, Vec::new()),
        ("PUT", part, b"abc".to_vec()),
        ("POST", upload, done),
        ("DELETE", upload, Vec::new()),
        ("GET", listing, Vec::new()),
    ];
    for (method, uri, body) in calls {
        let request = sign(&settings, method, uri, &[], &body);
        let answer = server.handle(request).await;
        let status = answer.status();
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{method} {uri}");
    }
}
