//! The unit tests of the S3 backend: the mapping of store errors, and the tags and ranges it passes on.

use std::sync::Arc;

use super::*;

fn service(status: u16) -> ObjectStoreError {
    ObjectStoreError::Service {
        status,
        code: "Code".to_owned(),
        message: "message".to_owned(),
    }
}

/// Asserts that the number of chunks given is how many wait for the request that sends them:
/// the feeder takes that many chunks of the body and one more (in hand, blocked) while the
/// request has taken none, for one, four and nine.
#[tokio::test]
async fn the_chunks_waiting_given_are_how_many_chunks_wait_for_the_request() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    for (waiting, held) in [(1_usize, 1_usize), (4, 4), (9, 9)] {
        let pulled = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&pulled);
        let chunks = stream::iter((0..30).map(|_| Ok(Bytes::from_static(b"x"))));
        let body: PartBody<'_> = chunks
            .inspect(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
            })
            .boxed();
        let request = |source| async move {
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
            drop(source);
            Ok::<usize, ObjectStoreError>(pulled.load(Ordering::SeqCst))
        };
        let seen = flowing(body, waiting, request).await;
        assert_eq!(seen.unwrap().unwrap(), held + 1, "{waiting}");
    }
}

/// Asserts that a backend made with `with_chunks_waiting(0)` holds one chunk, not none: the
/// channel of the bodies is never made with a depth of zero, which it refuses.
#[test]
fn a_depth_of_zero_chunks_waiting_is_one() {
    let backend = S3Backend::new(config_of("tierstore-test")).unwrap();
    assert_eq!(backend.chunks_waiting, CHUNKS_WAITING);
    assert_eq!(backend.with_chunks_waiting(0).chunks_waiting, 1);
}

/// A configuration of `bucket` on a local address nothing is sent to.
fn config_of(bucket: &str) -> S3Config {
    S3Config {
        endpoint: "http://127.0.0.1:9".to_owned(),
        region: "us-east-1".to_owned(),
        bucket: bucket.to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new("k", "s"),
        capabilities: Capabilities::default(),
        connect_timeout: std::time::Duration::from_secs(1),
        request_timeout: std::time::Duration::from_secs(1),
        min_body_rate: None,
    }
}

// Catches: a directory bucket of S3 Express One Zone, whose tags are random, said to have MD5 tags;
// and a bucket that only names `x-s3` elsewhere than as the suffix taken for one.
#[test]
fn only_a_directory_bucket_says_its_tags_are_not_md5() {
    for (bucket, md5) in [
        ("tierstore-test", true),
        ("hot--use1-az4--x-s3", false),
        ("x-s3--hot", true),
        ("hot-x-s3", true),
    ] {
        let backend = S3Backend::new(config_of(bucket)).unwrap();
        assert_eq!(backend.tags_are_md5(), md5, "{bucket}");
    }
}

/// Asserts that each answer of the client is the error of this crate the trait documents
/// for it: not found, already exists and a failed precondition name the key, a request
/// that did not complete and the statuses 408, 429 and every 5xx but 501 and 507 are
/// unavailable, 507 is full, 403 is a refusal that keeps the store's own code, and any other
/// answer (501 among them) is an other error that says what it was.
#[test]
fn answers_of_the_client_are_the_errors_the_trait_documents() {
    let key = ObjectKey::new("k").unwrap();
    let name = "k".to_owned();
    let found = map_error(ObjectStoreError::NotFound(key.clone()), "k");
    assert_eq!(found, Error::NotFound(name.clone()));
    let exists = map_error(ObjectStoreError::AlreadyExists(key), "k");
    assert_eq!(exists, Error::AlreadyExists(name.clone()));
    let failed = map_error(service(412), "k");
    assert_eq!(failed, Error::PreconditionFailed(name));

    let reset = Arc::new(std::io::Error::other("reset"));
    let down = map_error(ObjectStoreError::Transport(reset), "k");
    assert!(down.is_unavailable(), "{down}");
    for status in [408, 429, 500, 502, 503, 504, 505, 506, 508, 599] {
        let down = map_error(service(status), "k");
        assert!(down.is_unavailable(), "{status}");
    }
    let full = map_error(service(507), "k");
    assert!(matches!(full, Error::Full(_)), "{full}");
    let refused = ObjectStoreError::Service {
        status: 403,
        code: "InvalidAccessKeyId".to_owned(),
        message: "not a key of this store".to_owned(),
    };
    assert_eq!(
        map_error(refused, "k"),
        Error::Denied("store answered 403 InvalidAccessKeyId: not a key of this store".to_owned())
    );
    for status in [400, 409, 501] {
        let other = map_error(service(status), "k");
        assert!(matches!(other, Error::Other(_)), "{status}: {other}");
    }
    // Two writers racing a create-only put: the store does not say who won, so the answer
    // is retryable; a 409 of any other code is still an other error.
    let racing = ObjectStoreError::Service {
        status: 409,
        code: "ConditionalRequestConflict".to_owned(),
        message: "conflict".to_owned(),
    };
    let conflict = map_error(racing, "k");
    assert!(conflict.is_unavailable(), "{conflict}");
    // No credentials to sign with: nothing was sent, and the source may answer later.
    let unsigned = ObjectStoreError::Credentials(CredentialsError::NoSource("none".to_owned()));
    let unsigned = map_error(unsigned, "k");
    assert!(unsigned.is_unavailable(), "{unsigned}");
    assert_eq!(
        unsigned.to_string(),
        Error::Unavailable("no credential source is set up: none".to_owned()).to_string()
    );
    let odd = map_error(ObjectStoreError::Protocol("odd".to_owned()), "k");
    assert!(odd.to_string().contains("odd"), "{odd}");
}

/// Asserts that MinIO's code for a drive with no room, `XMinioStorageFull`, is full in an answer
/// of any status (its own 507, and the 200 of a copy whose error came in the body after the copy
/// began), and that a store that says it is full only in the text of a 500 is unavailable, as
/// any 500 is: SeaweedFS's S3 gateway answers a write that finds no writable volume
/// `500 InternalError` with the generic text below, which no other answer of it differs from.
/// Catches a copy refused for want of room read as an other error (500 `InternalError` at the
/// front), and a generic 500 read as full.
#[test]
fn the_code_of_a_full_drive_is_full_at_any_status_and_a_500_is_unavailable() {
    let floor = "Storage backend has reached its minimum free drive threshold.";
    for status in [200, 500, 507] {
        let refused = ObjectStoreError::Service {
            status,
            code: "XMinioStorageFull".to_owned(),
            message: floor.to_owned(),
        };
        let said = format!("store answered {status} XMinioStorageFull: {floor}");
        assert_eq!(map_error(refused, "k"), Error::Full(said), "{status}");
    }
    let generic = "We encountered an internal error, please try again.";
    let seaweed = ObjectStoreError::Service {
        status: 500,
        code: "InternalError".to_owned(),
        message: generic.to_owned(),
    };
    let said = format!("store answered 500 InternalError: {generic}");
    assert_eq!(map_error(seaweed, "k"), Error::Unavailable(said));
}

/// Asserts that an answer of the store past its cap is an unavailable upstream, with the kind and
/// the cap in its text: a provider that asks for it is told to try again, as for any upstream
/// answer it cannot use.
#[test]
fn an_answer_past_its_cap_is_an_unavailable_upstream() {
    let over = ObjectStoreError::AnswerTooLarge {
        kind: "list",
        limit: 16 << 20,
    };
    let down = map_error(over, "k");
    assert!(down.is_unavailable(), "{down}");
    assert_eq!(
        down.to_string(),
        Error::Unavailable(
            "the store's list answer is larger than the 16777216 bytes read of one".to_owned()
        )
        .to_string()
    );
}

/// Asserts that the labels of the cache's metrics name the client's kinds of answer, in the order
/// the client counts them, so a kind added to one and not the other is caught.
#[test]
fn the_labels_of_the_answers_are_the_kinds_of_the_client_in_order() {
    assert_eq!(
        crate::ANSWER_KINDS,
        objstore_s3::s3::AnswerKind::ALL.map(objstore_s3::s3::AnswerKind::name)
    );
}

/// Asserts that a backend gives the cap of each kind of answer of the client, in the order of
/// the labels the cache's metrics use, and no refusal for a store it has not asked.
#[test]
fn a_backend_gives_the_caps_of_its_clients_answers() {
    let config = S3Config {
        endpoint: "http://127.0.0.1:9".to_owned(),
        region: "us-east-1".to_owned(),
        bucket: "tierstore-test".to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new("k", "s"),
        capabilities: Capabilities::default(),
        connect_timeout: std::time::Duration::from_secs(1),
        request_timeout: std::time::Duration::from_secs(1),
        min_body_rate: None,
    };
    let short = S3Backend::new(config).unwrap().short_objects();
    let names = objstore_s3::s3::AnswerKind::ALL.map(objstore_s3::s3::AnswerKind::name);
    assert_eq!(names, crate::ANSWER_KINDS);
    let mib = 1u64 << 20;
    assert_eq!(
        short.answer_limits,
        [16 * mib, 16 * mib, 16 * mib, mib, mib, mib, 256 * mib]
    );
    assert_eq!(short.answers_refused, [0; 7]);
}

/// A backend over the loopback S3 service (which a backend always takes for one with conditional
/// puts).
async fn over_fake() -> (objstore_s3::s3::fake::FakeS3, S3Backend) {
    let s3 = objstore_s3::s3::fake::FakeS3::start().await;
    let backend = S3Backend::new(s3.config(Capabilities::default())).unwrap();
    (s3, backend)
}

/// Asserts that a create-only stub is written as an object of no bytes whose HEAD gives the stub
/// as it was encoded, and the tag the call gave (without quotes); that a second one is refused
/// as `AlreadyExists`; and that the HEAD of a plain object gives no stub.
#[tokio::test]
async fn a_create_only_stub_is_an_empty_object_whose_head_gives_the_stub() {
    let (_s3, backend) = over_fake().await;
    let stub = Stub::of("evicted", Some("tok"));
    let tag = backend.put_stub("k", &stub, None).await.unwrap();
    assert!(!tag.contains('"'), "{tag}");
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.size, head.tag), (0, tag));
    assert_eq!(head.stub, Some(stub.clone()));

    let again = backend.put_stub("k", &Stub::of("other", None), None).await;
    assert_eq!(again, Err(Error::AlreadyExists("k".to_owned())));
    assert_eq!(backend.head("k").await.unwrap().stub, Some(stub));

    backend.put("plain", Bytes::from("v")).await.unwrap();
    assert_eq!(backend.head("plain").await.unwrap().stub, None);
}

/// Asserts that a stub on a tag (the unquoted tag a HEAD gives, sent quoted) replaces the object
/// with that tag; that another tag is `PreconditionFailed` and leaves the object; and that an
/// absent key is `NotFound`.
#[tokio::test]
async fn a_stub_on_a_tag_replaces_only_the_object_with_that_tag() {
    let (_s3, backend) = over_fake().await;
    backend.put("k", Bytes::from("real")).await.unwrap();
    let old = backend.head("k").await.unwrap().tag;
    let stub = Stub::of(&old, None);

    let wrong = backend.put_stub("k", &stub, Some("not-the-tag")).await;
    assert_eq!(wrong, Err(Error::PreconditionFailed("k".to_owned())));
    assert_eq!(backend.get("k", None).await.unwrap(), Bytes::from("real"));

    let tag = backend.put_stub("k", &stub, Some(&old)).await.unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.size, head.tag), (0, tag));
    assert_eq!(head.stub, Some(stub.clone()));

    let absent = backend.put_stub("none", &stub, Some(&old)).await;
    assert_eq!(absent, Err(Error::NotFound("none".to_owned())));
}
