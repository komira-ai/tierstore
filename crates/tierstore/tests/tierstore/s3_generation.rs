//! The put that writes a generation (`Backend::put_stream_generation`) over the loopback S3
//! service: the object keeps the generation as its metadata and a HEAD gives it back, for a body
//! of one PUT and for one long enough to be a multipart upload, create-only and on a tag; the
//! refusals of the service are the errors of the trait, and a 409 is a conflict.

use bytes::Bytes;
use futures::{StreamExt, stream};
use objstore_s3::ObjectKey;
use objstore_s3::s3::fake::{FakeS3, Serving};
use tierstore::{Backend, Error, PartBody, PutCondition};

use crate::s3::{backend, backend_cut_at_a_part};
use crate::support::body;

/// The metadata the generation is kept as.
const GENERATION_META: &str = "x-amz-meta-tierstore-generation";

/// A body of 16 MiB of zeros and one byte more, as one-MiB chunks, which is more than one PUT
/// carries.
fn over_one_put() -> PartBody<'static> {
    let mebibyte = Bytes::from(vec![0_u8; 1 << 20]);
    let mut items: Vec<Result<Bytes, Error>> = vec![Ok(mebibyte); 16];
    items.push(Ok(body("z")));
    stream::iter(items).boxed()
}

const OVER_ONE_PUT: u64 = (16 << 20) + 1;

/// The body of one chunk of the text `text`.
fn chunk(text: &'static str) -> PartBody<'static> {
    stream::once(async move { Ok(body(text)) }).boxed()
}

/// The generation the service keeps for `key`.
fn kept(s3: &FakeS3, key: &str) -> Option<String> {
    s3.object_meta(&ObjectKey::new(key).unwrap(), GENERATION_META)
}

/// Asserts that a create-only put and a put on the tag write the generation as the object's
/// metadata and give the tag a HEAD gives, with a HEAD giving the generation back; that a body of
/// unknown length is held and written the same; and that a plain put over the object leaves it
/// without a generation.
/// Catches: a generation that is dropped on the way to the store, and one that a later plain write
/// keeps.
#[tokio::test]
async fn a_generation_put_is_kept_as_metadata_and_a_head_gives_it_back() {
    let (s3, backend) = backend().await;
    let absent = PutCondition::Absent;
    let made = backend.put_stream_generation("k", Some(3), chunk("old"), absent, 4);
    let old = made.await.unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!(
        (head.tag.as_str(), head.size, head.generation),
        (&*old, 3, Some(4))
    );
    assert_eq!(kept(&s3, "k").as_deref(), Some("4"));

    let on_tag = PutCondition::Tag(&old);
    let swapped = backend.put_stream_generation("k", None, chunk("new"), on_tag, 5);
    let new = swapped.await.unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.tag.as_str(), head.generation), (&*new, Some(5)));
    assert_eq!(backend.get("k", None).await.unwrap(), body("new"));

    let claim = tierstore::PutClaim::default();
    let plain = backend.put_stream_replacing("k", Some(5), chunk("plain"), &claim);
    plain.await.unwrap();
    assert_eq!(backend.head("k").await.unwrap().generation, None);
    assert_eq!(kept(&s3, "k"), None);
}

/// Asserts that the put of a body longer than one PUT is a multipart upload that carries the
/// generation, create-only and on the tag, and that a HEAD gives it back.
#[tokio::test]
async fn a_generation_put_of_more_than_one_put_is_a_multipart_upload_that_keeps_it() {
    let (s3, backend) = backend_cut_at_a_part().await;
    let absent = PutCondition::Absent;
    let made = backend.put_stream_generation("k", Some(OVER_ONE_PUT), over_one_put(), absent, 6);
    let old = made.await.unwrap();
    assert_eq!(s3.stats().completed, 1);
    assert_eq!(kept(&s3, "k").as_deref(), Some("6"));
    let head = backend.head("k").await.unwrap();
    assert_eq!(
        (head.tag.as_str(), head.size, head.generation),
        (&*old, OVER_ONE_PUT, Some(6))
    );

    let on_tag = PutCondition::Tag(&old);
    let swapped = backend.put_stream_generation("k", Some(OVER_ONE_PUT), over_one_put(), on_tag, 7);
    let new = swapped.await.unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.tag.as_str(), head.generation), (&*new, Some(7)));
}

/// Asserts that the refusals of the service are the errors of the trait, for a body of one PUT and
/// for a multipart upload (which is aborted, so no upload stays open): a key that exists under a
/// create-only put is `AlreadyExists`, another tag is `PreconditionFailed` and no object is
/// `NotFound`; and each leaves the object, its tag and its generation as they were.
#[tokio::test]
async fn a_generation_put_that_the_service_refuses_leaves_the_object() {
    let (s3, backend) = backend_cut_at_a_part().await;
    let absent = PutCondition::Absent;
    let made = backend.put_stream_generation("k", Some(3), chunk("old"), absent, 8);
    let old = made.await.unwrap();
    let made = backend.put_stream_generation("big", Some(OVER_ONE_PUT), over_one_put(), absent, 8);
    let big = made.await.unwrap();

    let wrong = PutCondition::Tag("not-the-tag");
    for (key, len, tag) in [("k", 3, &old), ("big", OVER_ONE_PUT, &big)] {
        let fresh = || -> PartBody<'static> {
            if len == 3 {
                chunk("new")
            } else {
                over_one_put()
            }
        };
        let again = backend.put_stream_generation(key, Some(len), fresh(), absent, 9);
        assert_eq!(
            again.await,
            Err(Error::AlreadyExists(key.to_owned())),
            "{key}"
        );
        let other = backend.put_stream_generation(key, Some(len), fresh(), wrong, 9);
        assert_eq!(
            other.await,
            Err(Error::PreconditionFailed(key.to_owned())),
            "{key}"
        );
        let head = backend.head(key).await.unwrap();
        assert_eq!((&head.tag, head.generation), (tag, Some(8)), "{key}");
    }
    for len in [3, OVER_ONE_PUT] {
        let put = if len == 3 {
            chunk("new")
        } else {
            over_one_put()
        };
        let none = backend.put_stream_generation("none", Some(len), put, wrong, 9);
        assert_eq!(none.await, Err(Error::NotFound("none".to_owned())), "{len}");
    }
    backend.cleanups_idle().await;
    assert_eq!(s3.incomplete_uploads(), 0);
    assert_eq!(s3.keys(), ["big".to_owned(), "k".to_owned()]);
}

/// Asserts that a 409 of the service (two writers racing for the key, which the service does not
/// rank) is `Conflict`, that any other failure is what it is for any call (a 503 is
/// `Unavailable`), and that the object is left as it was.
#[tokio::test]
async fn a_409_of_the_service_is_a_conflict_and_other_failures_are_what_they_are() {
    let (s3, backend) = backend().await;
    let absent = PutCondition::Absent;
    let made = backend.put_stream_generation("k", Some(3), chunk("old"), absent, 1);
    let old = made.await.unwrap();
    let on_tag = PutCondition::Tag(&old);

    s3.serve_as(Serving::Failing {
        prefix: String::new(),
        status: 409,
    });
    let raced = backend.put_stream_generation("k", Some(3), chunk("new"), on_tag, 2);
    assert_eq!(raced.await, Err(Error::Conflict("k".to_owned())));
    s3.serve_as(Serving::Failing {
        prefix: String::new(),
        status: 503,
    });
    let slow = backend.put_stream_generation("k", Some(3), chunk("new"), on_tag, 2);
    let slow = slow.await.unwrap_err();
    assert!(matches!(slow, Error::Unavailable(_)), "{slow:?}");
    s3.serve_as(Serving::default());
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.tag, head.generation), (old, Some(1)));
}

/// Asserts that a key the client cannot name is refused as `InvalidKey` before any request.
#[tokio::test]
async fn a_generation_put_of_a_key_that_cannot_be_named_is_refused_before_a_request() {
    let (s3, backend) = backend().await;
    let absent = PutCondition::Absent;
    let refused = backend.put_stream_generation("", Some(3), chunk("new"), absent, 1);
    assert_eq!(refused.await, Err(Error::InvalidKey(String::new())));
    assert!(s3.requests().is_empty(), "{:?}", s3.requests());
}
