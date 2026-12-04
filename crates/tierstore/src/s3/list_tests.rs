//! The S3 backend's listings against the loopback S3 service: `list_from` resumes by the store's
//! continuation token and never sends `start-after` for a cursor it gave, on a general purpose
//! bucket and on one that lists as a directory bucket; a cursor that names a key is sent as
//! `start-after`.

use bytes::Bytes;
use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;

use crate::{Backend, ListCursor, S3Backend};

const KEYS: [&str; 5] = ["p/k1", "p/k2", "p/k3", "p/k4", "p/k5"];

async fn holding(directory: bool) -> (FakeS3, S3Backend) {
    let s3 = FakeS3::start().await;
    if directory {
        s3.list_as_directory_bucket();
    }
    let backend = S3Backend::new(s3.config(Capabilities::default())).unwrap();
    for key in KEYS {
        backend.put(key, Bytes::from("v")).await.unwrap();
    }
    backend.put("q/other", Bytes::from("v")).await.unwrap();
    (s3, backend)
}

/// Every page of the listing of `p/` two at a time, from the start, by the cursors of the pages.
async fn pages(backend: &S3Backend) -> Vec<Vec<String>> {
    let mut from: Option<ListCursor> = None;
    let mut pages = Vec::new();
    loop {
        let page = backend.list_from("p/", from.as_ref(), 2).await.unwrap();
        pages.push(page.objects.into_iter().map(|object| object.key).collect());
        match page.next {
            Some(next) => from = Some(next),
            None => return pages,
        }
    }
}

/// The listing requests `s3` took that named `start-after`.
fn start_afters(s3: &FakeS3) -> Vec<String> {
    let requests = s3.requests().into_iter();
    requests
        .filter(|line| line.contains("start-after="))
        .collect()
}

/// Asserts that on a general purpose bucket the pages come in key order, two at a time, each after
/// the first resumed by the store's continuation token, and the last has no cursor.
#[tokio::test]
async fn list_from_pages_a_general_purpose_bucket_by_its_tokens() {
    let (s3, backend) = holding(false).await;
    let listed = pages(&backend).await;
    assert_eq!(
        listed,
        [vec!["p/k1", "p/k2"], vec!["p/k3", "p/k4"], vec!["p/k5"]]
    );
    let tokens = s3.requests().into_iter();
    let tokens = tokens.filter(|line| line.contains("continuation-token="));
    assert_eq!(tokens.count(), 2);
    assert_eq!(start_afters(&s3), Vec::<String>::new());
}

/// Asserts that on a directory bucket the pages give every key under the prefix once, in the
/// bucket's order, and no request names `start-after`.
#[tokio::test]
async fn list_from_pages_a_directory_bucket_without_start_after() {
    let (s3, backend) = holding(true).await;
    let listed: Vec<String> = pages(&backend).await.concat();
    let mut sorted = listed.clone();
    sorted.sort();
    assert_eq!(sorted, KEYS);
    assert_eq!(start_afters(&s3), Vec::<String>::new());
}

/// Asserts that a cursor that names a key, as a store that lists in key order gives, is sent as
/// `start-after`, and the page after it holds the keys that follow.
#[tokio::test]
async fn a_cursor_that_names_a_key_is_sent_as_start_after() {
    let (s3, backend) = holding(false).await;
    let after = ListCursor::after("p/k2".to_owned());
    let page = backend.list_from("p/", Some(&after), 2).await.unwrap();
    let keys: Vec<String> = page.objects.into_iter().map(|object| object.key).collect();
    assert_eq!(keys, ["p/k3", "p/k4"]);
    assert!(page.next.is_some());
    assert_eq!(start_afters(&s3).len(), 1);
}

/// Asserts that `list_page` still names its key as `start-after`, which a directory bucket
/// refuses: it is not the call for a listing of one.
#[tokio::test]
async fn list_page_after_a_key_is_refused_by_a_directory_bucket() {
    let (_s3, backend) = holding(true).await;
    let first = backend.list_page("p/", None, 2).await.unwrap();
    assert_eq!(first.len(), 2);
    let refused = backend.list_page("p/", Some("p/k1"), 2).await;
    assert!(refused.is_err(), "{refused:?}");
}
