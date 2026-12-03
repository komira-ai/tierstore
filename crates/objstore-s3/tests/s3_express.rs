//! A store of a directory bucket of S3 Express One Zone (a `--x-s3` name) against the loopback
//! service as such a bucket ([`FakeS3::require_sessions`]), which refuses every request that is not
//! signed for `s3express` with a session it gave: so each answer the store gets proves how it
//! signed. And the time of each request a store sends, by its operation.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{CopyConditions, CopySource, RequestOp, S3Config, S3Store};
use objstore_s3::{ByteRange, Capabilities, KeyPrefix, ObjectKey, ObjectStore, ObjectStoreError};
use objstore_s3::{PageSize, s3::REQUEST_BOUNDS};

/// A directory bucket's name, as S3 Express One Zone names them.
const DIRECTORY: &str = "tierstore-fake--use1-az4--x-s3";

fn key(name: &str) -> ObjectKey {
    ObjectKey::new(name).unwrap()
}

/// The configuration of a store of the bucket `bucket` on `s3`, which signs with the key pair the
/// service requires when it requires one (`fake-key`, `fake-secret`).
fn config(s3: &FakeS3, bucket: &str) -> S3Config {
    let mut config = s3.config(Capabilities {
        conditional_put: true,
        object_lock: false,
    });
    config.bucket = bucket.to_owned();
    config
}

/// Writes, reads, heads, lists and deletes one object through `store`, each of which must succeed.
async fn round_trip(store: &S3Store) {
    let object = key("dir/object");
    store
        .put_new(&object, Bytes::from_static(b"hello"), None)
        .await
        .unwrap();
    let got = store
        .get_range(&object, ByteRange::new(1, 3).unwrap())
        .await
        .unwrap();
    assert_eq!(&got[..], b"ell");
    assert_eq!(store.len(&object).await.unwrap(), Some(5));
    let prefix = KeyPrefix::new("dir/").unwrap();
    let page = store.list(&prefix, None, PageSize::MAX).await.unwrap();
    assert_eq!(page.objects.len(), 1);
    store.delete(&object).await.unwrap();
    assert_eq!(store.len(&object).await.unwrap(), None);
}

/// Asserts that a store of a directory bucket asks for one session (a CreateSession, the first
/// request it sends, signed for `s3express` with the store's key pair) and signs every other
/// request for `s3express` with that session's keys, its token in `x-amz-s3session-token`: a write,
/// a ranged read, two HEADs, a listing and a delete all succeed against a service that refuses any
/// request signed otherwise, and the six of them send one CreateSession between them.
#[tokio::test]
async fn a_directory_bucket_request_carries_a_session_token_and_is_signed_for_s3express() {
    let s3 = FakeS3::start().await;
    s3.require_credentials("fake-key", "fake-secret");
    s3.require_sessions();
    let store = S3Store::new(config(&s3, DIRECTORY)).unwrap();
    round_trip(&store).await;
    assert_eq!(s3.sessions_given(), 1);
    let requests = s3.requests();
    assert_eq!(requests[0], format!("GET /{DIRECTORY}?session="));
    let sessions = requests.iter().filter(|r| r.ends_with("?session=")).count();
    assert_eq!((sessions, requests.len()), (1, 7), "{requests:?}");
}

/// Asserts that a store of a bucket whose name does not end in `--x-s3` asks for no session and
/// signs for `s3` with its key pair, as before: the service, which requires that key pair and no
/// session, takes every request, and gives no session.
#[tokio::test]
async fn a_general_purpose_bucket_is_signed_for_s3_and_asks_for_no_session() {
    let s3 = FakeS3::start().await;
    s3.require_credentials("fake-key", "fake-secret");
    for bucket in ["tierstore-fake", "tierstore-fake--x-s3-not", "x-s3"] {
        let store = S3Store::new(config(&s3, bucket)).unwrap();
        round_trip(&store).await;
    }
    assert_eq!(s3.sessions_given(), 0);
    assert!(s3.requests().iter().all(|r| !r.contains("session")));
}

/// Asserts that when the service refuses the CreateSession (the store's key pair is not the one it
/// requires), a request of the store fails with the service's refusal of the CreateSession, exactly,
/// and sends nothing but CreateSessions: no write reaches the service, and nothing is stored.
#[tokio::test]
async fn a_directory_bucket_whose_session_is_refused_fails_with_the_refusal_and_sends_nothing_else()
{
    let s3 = FakeS3::start().await;
    s3.require_credentials("fake-key", "another-secret");
    s3.require_sessions();
    let store = S3Store::new(config(&s3, DIRECTORY)).unwrap();
    for _ in 0..2 {
        let refused = store
            .put_new(&key("object"), Bytes::from_static(b"hello"), None)
            .await
            .unwrap_err();
        assert_eq!(
            refused.to_string(),
            "store answered 403 SignatureDoesNotMatch: SignatureDoesNotMatch"
        );
        assert!(
            matches!(refused, ObjectStoreError::Service { status: 403, .. }),
            "{refused:?}"
        );
    }
    let requests = s3.requests();
    assert!(
        requests.iter().all(|r| r.ends_with("?session=")),
        "{requests:?}"
    );
    assert!(s3.keys().is_empty());
    assert_eq!(s3.sessions_given(), 0);
}

/// Asserts that a store of a directory bucket that is given no key pair to require signs its
/// CreateSession for `s3express` (the service takes it by the scope alone), and that a request with
/// a session the service has since taken for expired is refused `400 ExpiredToken`: a GET with
/// the code in its body, a HEAD, whose answer has no body, with the status alone.
#[tokio::test]
async fn a_request_with_a_session_the_service_has_expired_is_refused() {
    let s3 = FakeS3::start().await;
    s3.require_sessions();
    s3.set_time(1_900_000_000);
    let store = S3Store::new(config(&s3, DIRECTORY)).unwrap();
    round_trip(&store).await;
    s3.set_time(1_900_000_000 + 300);
    let object = key("dir/object");
    let range = ByteRange::new(0, 1).unwrap();
    let expired = store.get_range(&object, range).await.unwrap_err();
    assert_eq!(
        expired.to_string(),
        "store answered 400 ExpiredToken: ExpiredToken"
    );
    let expired = store.len(&object).await.unwrap_err();
    assert_eq!(
        expired.to_string(),
        "store answered 400 with no S3 error code (no error body)"
    );
}

/// Asserts that every request a store sends is counted, once, under its operation, with a time:
/// a CreateSession, a write, a ranged read, two HEADs, a listing, a delete, a copy and the calls of
/// a multipart upload (its start, a listing of uploads, its abort), so the counts add up to the
/// requests the service took; that the counts by bucket rise with the bounds and end at most at the
/// count; and that an operation no request had counts none.
#[tokio::test]
async fn every_request_is_timed_under_its_operation() {
    let s3 = FakeS3::start().await;
    s3.require_sessions();
    let store = S3Store::new(config(&s3, DIRECTORY)).unwrap();
    round_trip(&store).await;
    let source = key("source");
    store
        .put_new(&source, Bytes::from_static(b"copied"), None)
        .await
        .unwrap();
    let conditions = CopyConditions::default();
    let copy = CopySource {
        key: &source,
        size: 6,
        conditions: &conditions,
    };
    store.copy_object(&copy, &key("copy")).await.unwrap();
    let upload = store.create_multipart(&key("parts")).await.unwrap();
    let prefix = KeyPrefix::new("").unwrap();
    let open = store.list_multipart_uploads(&prefix, None, PageSize::MAX);
    assert_eq!(open.await.unwrap().uploads.len(), 1);
    store.abort_multipart(&key("parts"), &upload).await.unwrap();

    let counts: Vec<(RequestOp, u64)> = RequestOp::ALL
        .into_iter()
        .map(|op| (op, store.request_times(op).count))
        .collect();
    let expected = [
        (RequestOp::Get, 1),
        (RequestOp::Head, 2),
        (RequestOp::Put, 2),
        (RequestOp::Copy, 1),
        (RequestOp::Delete, 1),
        (RequestOp::List, 1),
        (RequestOp::Multipart, 3),
        (RequestOp::Session, 1),
    ];
    assert_eq!(counts, expected);
    let sent: u64 = counts.iter().map(|(_, count)| count).sum();
    assert_eq!(sent, s3.requests().len() as u64);
    for op in RequestOp::ALL {
        let times = store.request_times(op);
        assert_eq!(times.at_most.len(), REQUEST_BOUNDS.len());
        let rising = times.at_most.windows(2).all(|pair| pair[0] <= pair[1]);
        assert!(rising && times.at_most[REQUEST_BOUNDS.len() - 1] <= times.count);
    }
    let plain = S3Store::new(config(&s3, "tierstore-fake")).unwrap();
    assert_eq!(
        plain.request_times(RequestOp::Session),
        objstore_s3::s3::OpTimes::default()
    );
}
