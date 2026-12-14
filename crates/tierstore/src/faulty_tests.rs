//! The call counts of the faulty backend: per kind and key, and in order.

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;

use crate::faulty::{FaultyBackend, Op};
use crate::{Backend, Error, MemoryBackend, PartBody, PutCondition};

fn counted() -> FaultyBackend {
    FaultyBackend::new(Arc::new(MemoryBackend::new()))
}

fn bytes(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

/// Each key has its own count, and a kind or key nobody called has none.
#[tokio::test]
async fn calls_on_counts_each_kind_and_key_separately() {
    let backend = counted();
    backend.put("a", bytes("1")).await.unwrap();
    assert!(matches!(
        backend.put("a", bytes("2")).await,
        Err(Error::AlreadyExists(_))
    ));
    backend.put("b", bytes("3")).await.unwrap();
    backend.get("a", None).await.unwrap();

    assert_eq!(backend.calls_on(Op::Put, "a"), 2);
    assert_eq!(backend.calls_on(Op::Put, "b"), 1);
    assert_eq!(backend.calls_on(Op::Get, "a"), 1);
    assert_eq!(backend.calls_on(Op::Get, "b"), 0);
    assert_eq!(backend.calls_on(Op::Put, "c"), 0);
    assert_eq!(backend.calls(Op::Put), 3);
}

/// A key is matched whole, not as a prefix: `a` does not count the calls on `ab`.
#[tokio::test]
async fn calls_on_matches_the_whole_key() {
    let backend = counted();
    backend.put("ab", bytes("1")).await.unwrap();
    assert_eq!(backend.calls_on(Op::Put, "a"), 0);
    assert_eq!(backend.calls_on(Op::Put, "ab"), 1);
}

/// A call that was made to fail is counted on its key too.
#[tokio::test]
async fn calls_on_counts_a_failed_call() {
    let backend = counted();
    backend.fail_next(Op::Head, 1);
    assert!(backend.head("a").await.is_err());
    assert!(matches!(backend.head("a").await, Err(Error::NotFound(_))));
    assert_eq!(backend.calls_on(Op::Head, "a"), 2);
}

/// A list call is counted on the prefix it listed.
#[tokio::test]
async fn calls_on_a_list_call_is_keyed_by_its_prefix() {
    let backend = counted();
    backend.list("p/").await.unwrap();
    backend.list("p/").await.unwrap();
    backend.list("q/").await.unwrap();
    assert_eq!(backend.calls_on(Op::List, "p/"), 2);
    assert_eq!(backend.calls_on(Op::List, "q/"), 1);
}

/// The log has every call, failed or not, with its kind and key, in the order of the calls.
#[tokio::test]
async fn call_log_lists_every_call_in_order() {
    let backend = counted();
    assert!(backend.call_log().is_empty());
    backend.put("x", bytes("1")).await.unwrap();
    backend.fail_next(Op::Head, 1);
    assert!(backend.head("x").await.is_err());
    backend.get("x", None).await.unwrap();
    backend.list("p/").await.unwrap();
    backend.delete("x").await.unwrap();

    let expected = vec![
        (Op::Put, "x".to_owned()),
        (Op::Head, "x".to_owned()),
        (Op::Get, "x".to_owned()),
        (Op::List, "p/".to_owned()),
        (Op::Delete, "x".to_owned()),
    ];
    assert_eq!(backend.call_log(), expected);
}

/// Asserts that a memory backend says it judges the tag of a conditional delete itself, that the
/// wrapper passes that on, and that `without_conditional_delete` makes the wrapper say it does
/// not, with the deletes it passes on unchanged (the wrong tag is still refused).
#[tokio::test]
async fn deletes_conditionally_follows_the_backend_unless_the_wrapper_says_it_does_not() {
    assert!(MemoryBackend::new().deletes_conditionally());
    assert!(counted().deletes_conditionally());
    let unjudged = counted().without_conditional_delete();
    assert!(!unjudged.deletes_conditionally());
    unjudged.put("x", bytes("v")).await.unwrap();
    let wrong = unjudged.delete_if_match("x", "not-the-tag").await;
    assert!(
        matches!(wrong, Err(Error::PreconditionFailed(_))),
        "{wrong:?}"
    );
}

/// Asserts that a stub on a tag is counted and logged as a call of kind `PutIfMatch` and a
/// create-only one as `Put`, that each reaches the store, and that a call planned to fail is
/// counted and gives its error with nothing written.
#[tokio::test]
async fn a_stub_is_a_call_of_the_kind_of_its_condition_and_planned_failures_apply() {
    let backend = counted();
    let stub = crate::Stub::of("t", Some("w"));
    backend.put_stub("a", &stub, None).await.unwrap();
    assert_eq!(backend.head("a").await.unwrap().stub, Some(stub.clone()));

    backend.put("b", bytes("real")).await.unwrap();
    let tag = backend.head("b").await.unwrap().tag;
    backend.put_stub("b", &stub, Some(&tag)).await.unwrap();
    assert_eq!(backend.head("b").await.unwrap().stub, Some(stub.clone()));

    backend.fail_next(Op::Put, 1);
    let failed = backend.put_stub("c", &stub, None).await;
    assert!(failed.is_err());
    assert!(matches!(backend.head("c").await, Err(Error::NotFound(_))));
    backend.fail_next(Op::PutIfMatch, 1);
    let failed = backend.put_stub("a", &stub, Some("x")).await;
    assert!(failed.is_err());

    assert_eq!(backend.calls_on(Op::Put, "a"), 1);
    assert_eq!(backend.calls_on(Op::PutIfMatch, "b"), 1);
    assert_eq!(backend.calls_on(Op::Put, "c"), 1);
    assert_eq!(backend.calls_on(Op::PutIfMatch, "a"), 1);
    let puts: Vec<_> = backend
        .call_log()
        .into_iter()
        .filter(|(op, _)| matches!(op, Op::Put | Op::PutIfMatch))
        .collect();
    let want = vec![
        (Op::Put, "a".to_owned()),
        (Op::Put, "b".to_owned()),
        (Op::PutIfMatch, "b".to_owned()),
        (Op::Put, "c".to_owned()),
        (Op::PutIfMatch, "a".to_owned()),
    ];
    assert_eq!(puts, want);
}

fn chunks(text: &'static str) -> PartBody<'static> {
    futures::stream::iter(vec![Ok(bytes(text))]).boxed()
}

/// A put that writes a generation is a call of kind `Put` when it is create-only and of kind
/// `PutIfMatch` on a tag; the backend under it keeps the generation, and a call made to fail
/// writes nothing.
#[tokio::test]
async fn a_generation_put_is_counted_by_its_condition_and_can_be_made_to_fail() {
    let backend = counted();
    let absent = PutCondition::Absent;
    let made = backend.put_stream_generation("k", Some(1), chunks("1"), absent, 3);
    let tag = made.await.unwrap();
    assert_eq!(backend.head("k").await.unwrap().generation, Some(3));
    let on_tag = PutCondition::Tag(&tag);
    let swapped = backend.put_stream_generation("k", None, chunks("2"), on_tag, 4);
    swapped.await.unwrap();
    assert_eq!(backend.head("k").await.unwrap().generation, Some(4));
    assert_eq!(
        (backend.calls(Op::Put), backend.calls(Op::PutIfMatch)),
        (1, 1)
    );

    backend.fail_next(Op::PutIfMatch, 1);
    let tag = backend.head("k").await.unwrap().tag;
    let failed = backend.put_stream_generation("k", None, chunks("3"), PutCondition::Tag(&tag), 5);
    assert!(failed.await.is_err());
    assert_eq!(backend.head("k").await.unwrap().generation, Some(4));
    assert_eq!(backend.calls_on(Op::PutIfMatch, "k"), 2);
}
