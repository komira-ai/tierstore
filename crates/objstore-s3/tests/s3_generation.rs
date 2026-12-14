//! The generation a caller names for the object it writes (`S3Store::put_stream_generation`),
//! against the loopback S3 service of `s3::fake`: the write sends it as the object's metadata
//! `x-amz-meta-tierstore-generation`, on a single PUT and on the CreateMultipartUpload of a body
//! too long for one, under `If-None-Match: *` or `If-Match`, and a HEAD gives it back.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{S3Store, S3Tuning};
use objstore_s3::{BodyStream, Capabilities, ObjectKey, ObjectStoreError};

const CONDITIONAL: Capabilities = Capabilities {
    conditional_put: true,
    object_lock: false,
};

/// The metadata the generation is kept as.
const GENERATION_META: &str = "x-amz-meta-tierstore-generation";

/// The longest body of one PUT, for the stores of these tests: 16 MiB.
const ONE_PUT: u64 = 16 << 20;

/// The lengths of the bodies the tests write: one PUT, and a multipart upload.
const LENGTHS: [u64; 2] = [10, ONE_PUT + 1];

fn key(name: &str) -> ObjectKey {
    ObjectKey::new(name).unwrap()
}

/// A store over `s3` that sends a body of more than [`ONE_PUT`] bytes as a multipart upload.
fn store(s3: &FakeS3) -> S3Store {
    let tuning = S3Tuning {
        single_put_max: ONE_PUT,
        ..S3Tuning::default()
    };
    s3.store_tuned(CONDITIONAL, tuning)
}

/// A body of `len` zero bytes, as chunks of at most one MiB.
fn zeros(len: u64) -> BodyStream {
    let mebibyte = 1_u64 << 20;
    let chunks = (0..len.div_ceil(mebibyte)).map(move |at| {
        let size = (len - at * mebibyte).min(mebibyte);
        Ok::<_, ObjectStoreError>(Bytes::from(vec![0_u8; usize::try_from(size).unwrap()]))
    });
    futures::stream::iter(chunks).boxed()
}

/// Asserts that a create-only put of a body of one PUT and of one long enough to be a multipart
/// upload writes the object with the generation as its metadata, and that a HEAD gives it back as
/// a number.
/// Catches: a generation that is not sent on one of the two paths, and a HEAD that does not read
/// it.
#[tokio::test]
async fn a_create_only_put_writes_the_generation_and_a_head_gives_it_back() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    for (generation, len) in (7..).zip(LENGTHS) {
        let k = key(&format!("cas/made-{len}"));
        let made = store.put_stream_generation(&k, len, zeros(len), None, generation);
        let tag = made.await.unwrap();
        let kept = s3.object_meta(&k, GENERATION_META);
        assert_eq!(kept, Some(generation.to_string()), "{len}");
        let head = store.head(&k).await.unwrap();
        assert_eq!(head.generation, Some(generation), "{len}");
        assert_eq!(head.size, len, "{len}");
        assert_eq!(head.etag, tag, "{len}");
    }
}

/// Asserts that a put on the tag of the object replaces it and writes the new generation, for a
/// body of one PUT and for a multipart upload, whose completion carries `If-Match`.
/// Catches: a replacement that keeps the generation of the object it replaced.
#[tokio::test]
async fn a_put_on_the_tag_replaces_the_object_and_its_generation() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    for len in LENGTHS {
        let k = key(&format!("cas/replaced-{len}"));
        let made = store.put_stream_generation(&k, len, zeros(len), None, 3);
        let tag = made.await.unwrap();
        let swapped = store.put_stream_generation(&k, len, zeros(len), Some(&tag), 4);
        let new = swapped.await.unwrap();
        let head = store.head(&k).await.unwrap();
        assert_eq!(head.generation, Some(4), "{len}");
        assert_eq!(head.etag, new, "{len}");
    }
}

/// Asserts that a create-only put on a key that holds an object is `AlreadyExists`, for a body of
/// one PUT and for a multipart upload, and leaves the object and its generation as they were.
/// Catches: a create that replaces, or that overwrites the generation of the object it refused.
#[tokio::test]
async fn a_create_only_put_leaves_an_object_that_exists() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    for len in LENGTHS {
        let k = key(&format!("cas/there-{len}"));
        let made = store.put_stream_generation(&k, len, zeros(len), None, 5);
        let tag = made.await.unwrap();
        let again = store.put_stream_generation(&k, len, zeros(len), None, 6);
        let again = again.await.unwrap_err();
        assert!(
            matches!(again, ObjectStoreError::AlreadyExists(ref held) if *held == k),
            "{len}: {again:?}"
        );
        let head = store.head(&k).await.unwrap();
        assert_eq!((head.generation, head.etag), (Some(5), tag), "{len}");
    }
}

/// Asserts that a put on a tag is a 412 `Service` error for another tag and `NotFound` for a key
/// with no object, for a body of one PUT and for a multipart upload, and that the object it
/// refused is left with its generation.
/// Catches: a put on a tag that is sent without `If-Match`, and one that makes the object.
#[tokio::test]
async fn a_put_on_a_tag_is_refused_for_another_tag_and_for_no_object() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    for len in LENGTHS {
        let k = key(&format!("cas/guarded-{len}"));
        let made = store.put_stream_generation(&k, len, zeros(len), None, 8);
        let tag = made.await.unwrap();
        let wrong = store.put_stream_generation(&k, len, zeros(len), Some("\"other\""), 9);
        let wrong = wrong.await.unwrap_err();
        assert!(
            matches!(wrong, ObjectStoreError::Service { status: 412, .. }),
            "{len}: {wrong:?}"
        );
        let head = store.head(&k).await.unwrap();
        assert_eq!((head.generation, head.etag), (Some(8), tag), "{len}");

        let none = key(&format!("cas/none-{len}"));
        let absent = store.put_stream_generation(&none, len, zeros(len), Some("\"t\""), 9);
        let absent = absent.await.unwrap_err();
        assert!(
            matches!(absent, ObjectStoreError::NotFound(ref named) if *named == none),
            "{len}: {absent:?}"
        );
        let head = store.head(&none).await.unwrap_err();
        assert!(matches!(head, ObjectStoreError::NotFound(_)), "{len}");
    }
}

/// Asserts that a create-only put on a store that does not claim conditional puts is refused as
/// `Unsupported` before any request, since without the header it would replace an object that
/// exists, and that a put on a tag needs no such claim.
/// Catches: a create-only put that is sent with no condition.
#[tokio::test]
async fn a_create_only_put_is_unsupported_where_conditional_puts_are_not_claimed() {
    let s3 = FakeS3::start().await;
    let plain = Capabilities {
        conditional_put: false,
        object_lock: false,
    };
    let store = s3.store(plain);
    let k = key("cas/unclaimed");
    let refused = store.put_stream_generation(&k, 10, zeros(10), None, 1);
    let refused = refused.await.unwrap_err();
    assert!(
        matches!(refused, ObjectStoreError::Unsupported(_)),
        "{refused:?}"
    );
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());

    let held = s3.store(CONDITIONAL);
    held.put_new_tagged(&k, Bytes::from_static(b"held"))
        .await
        .unwrap();
    let tag = store.head(&k).await.unwrap().etag;
    let swapped = store.put_stream_generation(&k, 10, zeros(10), Some(&tag), 2);
    swapped.await.unwrap();
    assert_eq!(store.head(&k).await.unwrap().generation, Some(2));
}

/// Asserts that a HEAD of an object written without a generation gives none.
#[tokio::test]
async fn a_head_of_an_object_written_without_a_generation_gives_none() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    let k = key("cas/plain");
    let made = store.put_new_tagged(&k, Bytes::from_static(b"plain"));
    made.await.unwrap();
    assert_eq!(s3.object_meta(&k, GENERATION_META), None);
    assert_eq!(store.head(&k).await.unwrap().generation, None);
}
