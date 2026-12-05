//! The listings of the service: in key order, and as a directory bucket lists (unsorted, its own
//! continuation tokens, `start-after` refused), read through the S3 store as a client reads them.

use bytes::Bytes;

use super::super::{FakeS3, Request};
use super::{list, place_of, token_of};
use crate::{
    Capabilities, KeyPrefix, ListPage, ListToken, ObjectKey, ObjectStore, ObjectStoreError,
    PageSize,
};

/// The keys every test lists: more than one page of two, under one prefix, and one key outside it.
const KEYS: [&str; 7] = ["p/a", "p/b", "p/c", "p/d", "p/e", "p/f", "q/x"];

async fn holding(keys: &[&str]) -> FakeS3 {
    let s3 = FakeS3::start().await;
    let store = s3.store(Capabilities::default());
    for key in keys {
        let key = ObjectKey::new(*key).unwrap();
        store.put_new(&key, Bytes::from("v"), None).await.unwrap();
    }
    s3
}

fn names(page: &ListPage) -> Vec<String> {
    page.objects
        .iter()
        .map(|object| object.key.as_str().to_owned())
        .collect()
}

/// Every page of the listing of `prefix` in pages of `size`, from the start, by the tokens the
/// service gives.
async fn pages(s3: &FakeS3, prefix: &str, size: u16) -> Vec<Vec<String>> {
    let store = s3.store(Capabilities::default());
    let prefix = KeyPrefix::new(prefix).unwrap();
    let size = PageSize::new(size).unwrap();
    let mut token: Option<ListToken> = None;
    let mut pages = Vec::new();
    loop {
        let page = store.list(&prefix, token.as_ref(), size).await.unwrap();
        pages.push(names(&page));
        match page.next {
            Some(next) => token = Some(next),
            None => return pages,
        }
    }
}

/// Asserts that a general purpose bucket lists in key order, a page at a time by its tokens, and
/// from after a key by `start-after`.
#[tokio::test]
async fn a_general_purpose_bucket_lists_in_key_order_and_takes_start_after() {
    let s3 = holding(&KEYS).await;
    let listed = pages(&s3, "p/", 2).await;
    assert_eq!(listed, [["p/a", "p/b"], ["p/c", "p/d"], ["p/e", "p/f"]]);
    let store = s3.store(Capabilities::default());
    let after = ListToken::after(&ObjectKey::new("p/d").unwrap());
    let prefix = KeyPrefix::new("p/").unwrap();
    let page = store.list(&prefix, Some(&after), PageSize::MAX).await;
    assert_eq!(names(&page.unwrap()), ["p/e", "p/f"]);
}

/// Asserts that a directory bucket gives every key under the prefix exactly once over its pages,
/// none outside it, and not in key order.
#[tokio::test]
async fn a_directory_bucket_lists_each_key_once_and_not_in_key_order() {
    let s3 = holding(&KEYS).await;
    s3.list_as_directory_bucket();
    let listed: Vec<String> = pages(&s3, "p/", 2).await.concat();
    let mut sorted = listed.clone();
    sorted.sort();
    assert_eq!(sorted, ["p/a", "p/b", "p/c", "p/d", "p/e", "p/f"]);
    assert_ne!(listed, sorted, "the order of the keys");
}

/// Asserts that a directory bucket refuses `start-after` with 501 `NotSupported`, as S3 Express One
/// Zone does, and lists nothing for it.
#[tokio::test]
async fn a_directory_bucket_refuses_start_after() {
    let s3 = holding(&KEYS).await;
    s3.list_as_directory_bucket();
    let store = s3.store(Capabilities::default());
    let after = ListToken::after(&ObjectKey::new("p/a").unwrap());
    let prefix = KeyPrefix::new("p/").unwrap();
    let refused = store.list(&prefix, Some(&after), PageSize::MAX).await;
    match refused.unwrap_err() {
        ObjectStoreError::Service { status, code, .. } => {
            assert_eq!((status, code.as_str()), (501, "NotSupported"));
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Asserts that a directory bucket's token resumes after the place of the last key of its page
/// however the bucket changed since: a key written behind that place is not listed, one written
/// ahead of it is, a key deleted ahead of it is not, and no key held all through is lost or listed
/// twice.
#[tokio::test]
async fn a_directory_bucket_resumes_at_its_place_when_keys_come_and_go() {
    let s3 = holding(&KEYS).await;
    s3.list_as_directory_bucket();
    let store = s3.store(Capabilities::default());
    let prefix = KeyPrefix::new("p/").unwrap();
    let two = PageSize::new(2).unwrap();
    let first = store.list(&prefix, None, two).await.unwrap();
    let seen = names(&first);
    let next = first.next.unwrap();
    let rest = store.list(&prefix, Some(&next), PageSize::MAX).await;
    let rest = names(&rest.unwrap());
    let (ahead, gone) = (&rest[0], &rest[1]);
    let new_keys: Vec<String> = (0..40).map(|n| format!("p/new-{n}")).collect();
    for key in &new_keys {
        let key = ObjectKey::new(key.as_str()).unwrap();
        store.put_new(&key, Bytes::from("v"), None).await.unwrap();
    }
    store
        .delete(&ObjectKey::new(gone.as_str()).unwrap())
        .await
        .unwrap();
    let resumed = store.list(&prefix, Some(&next), PageSize::MAX).await;
    let resumed = names(&resumed.unwrap());
    assert!(resumed.contains(ahead));
    assert!(!resumed.contains(gone));
    for key in &seen {
        assert!(!resumed.contains(key), "{key} listed twice");
    }
    let behind = new_keys.iter().filter(|key| !resumed.contains(key)).count();
    let ahead_of = new_keys.len() - behind;
    assert!(
        behind > 0 && ahead_of > 0,
        "{behind} behind, {ahead_of} ahead"
    );
}

/// Asserts that a token is the place of its key and reads back as it, that the key may hold any
/// text, and that a token the service did not issue is not a place.
#[test]
fn a_token_names_the_place_of_its_key() {
    for key in ["p/a", "", "a b&c<d>%"] {
        let token = token_of(key);
        let (hash, back) = place_of(&token).unwrap();
        assert_eq!(back, key);
        assert_eq!(&token[..16], format!("{hash:016x}"));
    }
    assert_eq!(place_of("short"), None);
    assert_eq!(place_of("zzzzzzzzzzzzzzzz"), None);
    assert_eq!(place_of("00000000000000000g"), None);
    assert_eq!(place_of("0000000000000000ff"), None);
}

/// Asserts that a directory bucket answers 400 to a continuation token it did not issue.
#[test]
fn a_directory_bucket_refuses_a_token_it_did_not_issue() {
    let s3_state = super::super::State {
        directory: true,
        ..super::super::State::default()
    };
    let request = Request {
        front: 0,
        method: "GET".to_owned(),
        path: "/tierstore-fake".to_owned(),
        query: [("continuation-token".to_owned(), "p%2Fa".to_owned())].into(),
        headers: Default::default(),
        body: Vec::new(),
    };
    let answer = String::from_utf8(list(&s3_state, &request)).unwrap();
    assert!(answer.starts_with("HTTP/1.1 400 Bad Request"), "{answer}");
    assert!(answer.contains("<Code>InvalidArgument</Code>"), "{answer}");
}
