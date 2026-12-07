//! The in-memory backend's stubs: the zero-byte objects that name the object they stand for.

use bytes::Bytes;

use crate::{Backend, Error, MemoryBackend, Stub};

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
