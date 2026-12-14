//! The in-memory backend's stubs: the zero-byte objects that name the object they stand for; and
//! its puts that write a generation.

use bytes::Bytes;
use futures::StreamExt;

use crate::{
    Backend, BodyDigests, Error, MemoryBackend, PartBody, PutClaim, PutCondition, PutKind, Stub,
};

fn bytes(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

/// Asserts that a create-only stub over an absent key is stored as an object of no bytes whose
/// HEAD gives the stub, no write token and the tag of no bytes, which is the tag the call gave.
#[tokio::test]
async fn a_create_only_stub_over_an_absent_key_is_an_empty_object_that_names_its_stub() {
    let backend = MemoryBackend::new();
    let stub = Stub::of("evicted-tag", Some("token"));
    let tag = backend.put_stub("k", &stub, None).await.unwrap();

    let empty = backend.put_tagged("empty", Bytes::new()).await.unwrap();
    assert_eq!(tag, empty);
    let head = backend.head("k").await.unwrap();
    assert_eq!(head.size, 0);
    assert_eq!(head.tag, tag);
    assert_eq!(head.write_token, None);
    assert_eq!(head.stub, Some(stub));
    assert_eq!(backend.get("k", None).await.unwrap(), Bytes::new());
}

/// Asserts that a create-only stub over an object is refused as `AlreadyExists` and leaves the
/// object and its bytes as they were.
#[tokio::test]
async fn a_create_only_stub_over_an_object_is_refused_and_leaves_it() {
    let backend = MemoryBackend::new();
    backend.put("k", bytes("real")).await.unwrap();
    let stub = Stub::of("t", None);
    let refused = backend.put_stub("k", &stub, None).await;
    assert!(
        matches!(refused, Err(Error::AlreadyExists(_))),
        "{refused:?}"
    );
    assert_eq!(backend.get("k", None).await.unwrap(), bytes("real"));
    assert_eq!(backend.head("k").await.unwrap().stub, None);
}

/// Asserts that a stub on a tag over an absent key is `NotFound` and writes nothing.
#[tokio::test]
async fn a_stub_on_a_tag_over_an_absent_key_is_not_found() {
    let backend = MemoryBackend::new();
    let stub = Stub::of("t", None);
    let refused = backend.put_stub("k", &stub, Some("any")).await;
    assert!(matches!(refused, Err(Error::NotFound(_))), "{refused:?}");
    assert!(matches!(backend.head("k").await, Err(Error::NotFound(_))));
}

/// Asserts that a stub on another tag than the object's is `PreconditionFailed` and leaves the
/// object as it was.
#[tokio::test]
async fn a_stub_on_the_wrong_tag_is_refused_and_leaves_the_object() {
    let backend = MemoryBackend::new();
    backend.put("k", bytes("real")).await.unwrap();
    let stub = Stub::of("t", None);
    let refused = backend.put_stub("k", &stub, Some("not-the-tag")).await;
    assert!(
        matches!(refused, Err(Error::PreconditionFailed(_))),
        "{refused:?}"
    );
    assert_eq!(backend.get("k", None).await.unwrap(), bytes("real"));
    assert_eq!(backend.head("k").await.unwrap().stub, None);
}

/// Asserts that a stub on the object's own tag replaces it by an object of no bytes that names the
/// stub and has no write token, with the tag the call gave.
#[tokio::test]
async fn a_stub_on_the_right_tag_replaces_the_object() {
    let backend = MemoryBackend::new();
    let written = backend.put_tagged("k", bytes("real")).await.unwrap();
    let stub = Stub::of(&written, Some("w"));
    let tag = backend.put_stub("k", &stub, Some(&written)).await.unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.size, head.tag), (0, tag));
    assert_eq!(head.write_token, None);
    assert_eq!(head.stub, Some(stub));
    assert_eq!(backend.get("k", None).await.unwrap(), Bytes::new());
}

/// Asserts that a read that opens a stub carries the stub in its meta, and that one of a plain
/// object carries none.
#[tokio::test]
async fn opening_a_stub_for_a_read_carries_the_stub_in_its_meta() {
    let backend = MemoryBackend::new();
    let stub = Stub::of("t", Some("w"));
    backend.put_stub("s", &stub, None).await.unwrap();
    backend.put("p", bytes("plain")).await.unwrap();
    let opened = backend.open_read("s", None).await.unwrap();
    assert_eq!(opened.meta.size, 0);
    assert_eq!(opened.meta.stub, Some(stub));
    let plain = backend.open_read("p", None).await.unwrap();
    assert_eq!(plain.meta.stub, None);
}

/// Asserts that a write over a stub by its tag (a replace, or a delete by tag) leaves an object
/// that is no stub, and that the tag-guarded replace of the stub gives the new bytes.
#[tokio::test]
async fn a_replace_over_a_stub_leaves_an_object_that_is_no_stub() {
    let backend = MemoryBackend::new();
    let stub = Stub::of("t", None);
    let tag = backend.put_stub("k", &stub, None).await.unwrap();
    backend
        .put_if_match("k", bytes("real"), &tag)
        .await
        .unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.size, head.stub), (4, None));

    backend.put_stub("k2", &stub, None).await.unwrap();
    backend.delete("k2").await.unwrap();
    backend.put("k2", bytes("again")).await.unwrap();
    assert_eq!(backend.head("k2").await.unwrap().stub, None);
}

fn chunks(text: &'static str) -> PartBody<'static> {
    futures::stream::iter(vec![Ok(bytes(text))]).boxed()
}

/// Asserts that a create-only put that writes a generation stores the bytes and gives their tag,
/// and that a HEAD gives the generation, and an open read may leave it out of its meta.
#[tokio::test]
async fn a_create_only_generation_put_is_an_object_whose_head_gives_the_generation() {
    let backend = MemoryBackend::new();
    let tag = backend
        .put_stream_generation("k", Some(4), chunks("real"), PutCondition::Absent, 7)
        .await
        .unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.size, head.tag, head.generation), (4, tag, Some(7)));
    assert_eq!(head.write_token, None);
    assert_eq!(backend.get("k", None).await.unwrap(), bytes("real"));
    let opened = backend.open_read("k", None).await.unwrap();
    assert_eq!(opened.meta.generation, Some(7));
}

/// Asserts that a create-only put that writes a generation over an object is `AlreadyExists` and
/// leaves the object, its bytes and its generation as they were.
#[tokio::test]
async fn a_create_only_generation_put_over_an_object_is_refused_and_leaves_it() {
    let backend = MemoryBackend::new();
    let absent = PutCondition::Absent;
    backend
        .put_stream_generation("k", None, chunks("real"), absent, 7)
        .await
        .unwrap();
    let refused = backend
        .put_stream_generation("k", None, chunks("other"), absent, 8)
        .await;
    assert_eq!(refused, Err(Error::AlreadyExists("k".to_owned())));
    assert_eq!(backend.get("k", None).await.unwrap(), bytes("real"));
    assert_eq!(backend.head("k").await.unwrap().generation, Some(7));
}

/// Asserts that a put on a tag that writes a generation is `NotFound` for an absent key and
/// `PreconditionFailed` for another tag, and writes nothing in either case.
#[tokio::test]
async fn a_generation_put_on_a_tag_is_refused_for_no_object_and_for_another_tag() {
    let backend = MemoryBackend::new();
    let on_tag = PutCondition::Tag("any");
    let absent = backend.put_stream_generation("k", None, chunks("new"), on_tag, 2);
    assert_eq!(absent.await, Err(Error::NotFound("k".to_owned())));
    assert!(matches!(backend.head("k").await, Err(Error::NotFound(_))));

    backend.put("k", bytes("real")).await.unwrap();
    let wrong = backend.put_stream_generation("k", None, chunks("new"), on_tag, 2);
    assert_eq!(wrong.await, Err(Error::PreconditionFailed("k".to_owned())));
    assert_eq!(backend.get("k", None).await.unwrap(), bytes("real"));
    assert_eq!(backend.head("k").await.unwrap().generation, None);
}

/// Asserts that a put on the object's own tag replaces it with the new bytes and generation, and
/// gives the new tag.
#[tokio::test]
async fn a_generation_put_on_the_right_tag_replaces_the_object_and_its_generation() {
    let backend = MemoryBackend::new();
    let old = backend.put_tagged("k", bytes("real")).await.unwrap();
    let on_tag = PutCondition::Tag(&old);
    let new = backend.put_stream_generation("k", None, chunks("new"), on_tag, 3);
    let new = new.await.unwrap();
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.size, head.tag, head.generation), (3, new, Some(3)));
    assert_eq!(backend.get("k", None).await.unwrap(), bytes("new"));
}

/// The generation a HEAD of `key` gives.
async fn generation_of(backend: &MemoryBackend, key: &str) -> Option<u64> {
    backend.head(key).await.unwrap().generation
}

/// Asserts that every other write of a key leaves it without a generation: a plain put over an
/// object that had one, a put on its tag, a stub and a streamed put with a token.
#[tokio::test]
async fn every_other_write_of_a_key_clears_its_generation() {
    let backend = MemoryBackend::new();
    let absent = PutCondition::Absent;
    for key in ["plain", "swapped", "stubbed", "tokened"] {
        let made = backend.put_stream_generation(key, None, chunks("v"), absent, 9);
        made.await.unwrap();
        assert_eq!(generation_of(&backend, key).await, Some(9), "{key}");
    }
    let claim = PutClaim::default();
    let kind = PutKind::Replaces(&claim);
    let digests = BodyDigests::default();
    let plain = backend.put_stream_digested("plain", None, chunks("w"), kind, digests);
    plain.await.unwrap();
    let tag = backend.head("swapped").await.unwrap().tag;
    backend
        .put_if_match("swapped", bytes("w"), &tag)
        .await
        .unwrap();
    let tag = backend.head("stubbed").await.unwrap().tag;
    let stub = Stub::of("t", None);
    backend
        .put_stub("stubbed", &stub, Some(&tag))
        .await
        .unwrap();
    let tag = backend.head("tokened").await.unwrap().tag;
    let swapped = backend.put_stream_with_token("tokened", None, chunks("w"), Some(&tag), [1; 16]);
    swapped.await.unwrap();
    for key in ["plain", "swapped", "stubbed", "tokened"] {
        assert_eq!(generation_of(&backend, key).await, None, "{key}");
    }
}
