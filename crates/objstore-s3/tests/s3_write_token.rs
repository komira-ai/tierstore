//! The write token a caller names for the object it writes (`PutChecksums::write_token`), against
//! the loopback S3 service of `s3::fake`: the write sends it as the object's metadata, on a single
//! PUT and on the CreateMultipartUpload of a body too long for one, and a HEAD gives it back.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{PutChecksums, S3Store, S3Tuning};
use objstore_s3::{BodyStream, Capabilities, ObjectKey, ObjectStoreError};

const CONDITIONAL: Capabilities = Capabilities {
    conditional_put: true,
    object_lock: false,
};

/// The metadata the token is kept as.
const TOKEN_META: &str = "x-amz-meta-write-token";

/// A token, and the 32 lower-case hex digits it is written as.
const TOKEN: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
];
const TOKEN_HEX: &str = "00112233445566778899aabbccddeeff";

/// The longest body of one PUT, for the stores of these tests: 16 MiB.
const ONE_PUT: u64 = 16 << 20;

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

/// The write token named, and no digest.
fn named() -> PutChecksums {
    PutChecksums {
        write_token: Some(TOKEN),
        ..PutChecksums::default()
    }
}

/// Asserts that a create-only and a plain checked put of a body of one PUT that name a write token
/// write the object with that token as its metadata, and that a HEAD of each gives it back.
/// Catches: a caller's token dropped for one the PUT draws, or a HEAD that does not read it.
#[tokio::test]
async fn a_single_put_writes_the_token_its_caller_names_and_a_head_gives_it_back() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    let (new, plain) = (key("cas/named-new"), key("ac/named-plain"));
    let made = store.put_stream_new_checked(&new, 10, zeros(10), named());
    made.await.unwrap();
    let made = store.put_stream_replacing_checked(&plain, 10, zeros(10), named());
    made.await.unwrap();
    for k in [&new, &plain] {
        assert_eq!(s3.object_meta(k, TOKEN_META).as_deref(), Some(TOKEN_HEX));
        let head = store.head(k).await.unwrap();
        assert_eq!(head.write_token.as_deref(), Some(TOKEN_HEX), "{k}");
    }
}

/// Asserts that a create-only and a plain checked put of a body longer than one PUT, which is a
/// multipart upload, write the object with the token the caller named, from the
/// CreateMultipartUpload, and that a HEAD gives it back.
/// Catches: a multipart upload that carries no token, so its object names none.
#[tokio::test]
async fn a_multipart_put_writes_the_token_its_caller_names() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    let (new, plain) = (key("cas/named-big"), key("ac/named-big"));
    let len = ONE_PUT + 1;
    let made = store.put_stream_new_checked(&new, len, zeros(len), named());
    made.await.unwrap();
    let made = store.put_stream_replacing_checked(&plain, len, zeros(len), named());
    made.await.unwrap();
    for k in [&new, &plain] {
        assert_eq!(s3.object_len(k), Some(len), "{k}");
        let head = store.head(k).await.unwrap();
        assert_eq!(head.write_token.as_deref(), Some(TOKEN_HEX), "{k}");
    }
}

/// Asserts that a HEAD of an object written by a single PUT that named no token gives the token
/// that PUT drew for itself, and that one of an object written with no token at all (a held put,
/// which sends none) gives none.
#[tokio::test]
async fn a_head_gives_the_token_a_put_drew_and_none_for_an_object_without_one() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    let (drawn, held) = (key("cas/drawn"), key("cas/held"));
    let none = PutChecksums::default();
    let made = store.put_stream_new_checked(&drawn, 10, zeros(10), none);
    made.await.unwrap();
    let kept = s3
        .object_meta(&drawn, TOKEN_META)
        .expect("every single PUT names itself");
    assert_eq!(store.head(&drawn).await.unwrap().write_token, Some(kept));
    let made = store.put_new_tagged(&held, Bytes::from_static(b"held"));
    made.await.unwrap();
    assert_eq!(store.head(&held).await.unwrap().write_token, None);
}

/// Asserts that a put with a token writes the object with that token, create-only without a tag
/// (a second create is `AlreadyExists`) and on the object's tag with one (another tag is a 412 and
/// leaves the object), for a body of one PUT and for one long enough to be a multipart upload; and
/// that a GET's answer, whole or ranged, gives the token back as a HEAD does.
/// Catches: a token that is not sent on one of the four writes, a create that is not create-only,
/// a replace that is not on the tag, and a read that drops the token.
#[tokio::test]
async fn a_put_with_a_token_writes_it_on_a_create_and_a_replace_and_a_get_gives_it_back() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    let other: [u8; 16] = [0x5a; 16];
    for len in [10, ONE_PUT + 1] {
        let k = key(&format!("cas/tokened-{len}"));
        let made = store.put_stream_with_token(&k, len, zeros(len), None, TOKEN);
        let tag = made.await.unwrap();
        let again = store.put_stream_with_token(&k, len, zeros(len), None, other);
        let again = again.await.unwrap_err();
        assert!(
            matches!(again, ObjectStoreError::AlreadyExists(_)),
            "{len}: {again:?}"
        );
        let read = store.get_stream(&k, None).await.unwrap();
        assert_eq!(read.write_token.as_deref(), Some(TOKEN_HEX), "{len}");

        let wrong = store.put_stream_with_token(&k, len, zeros(len), Some("\"nope\""), other);
        assert!(wrong.await.is_err(), "{len}");
        let head = store.head(&k).await.unwrap();
        assert_eq!(head.write_token.as_deref(), Some(TOKEN_HEX), "{len}");
        let swapped = store.put_stream_with_token(&k, len, zeros(len), Some(&tag), other);
        swapped.await.unwrap();
        let head = store.head(&k).await.unwrap();
        assert_eq!(head.write_token, Some(hex::encode(other)), "{len}");
        let ranged = store.get_stream(&k, objstore_s3::ByteRange::new(0, 4));
        let ranged = ranged.await.unwrap();
        assert_eq!(ranged.write_token, Some(hex::encode(other)), "{len}");
    }
}

/// Asserts that a GET's answer for an object with no token gives none.
#[tokio::test]
async fn a_get_of_an_object_without_a_token_gives_none() {
    let s3 = FakeS3::start().await;
    let store = store(&s3);
    let held = key("cas/held-read");
    let made = store.put_new_tagged(&held, Bytes::from_static(b"held"));
    made.await.unwrap();
    assert_eq!(
        store.get_stream(&held, None).await.unwrap().write_token,
        None
    );
}
