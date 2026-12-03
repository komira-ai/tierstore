//! The provided [`Backend::list_from`] of a store that lists in key order, and the wrappers that
//! hand it to the store they wrap.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use super::{Cursor, ListCursor, Listed, ListedPage};
use crate::{Backend, ByteRange, CachedStore, Error, MemoryBackend, Meta};

/// The keys of the pages of the listing of `prefix` in `backend`, `size` at a time, from the
/// start, and the cursor each page gave.
async fn pages(
    backend: &dyn Backend,
    prefix: &str,
    size: usize,
) -> Vec<(Vec<String>, Option<ListCursor>)> {
    let mut from: Option<ListCursor> = None;
    let mut pages = Vec::new();
    loop {
        let page = backend
            .list_from(prefix, from.as_ref(), size)
            .await
            .unwrap();
        let keys = page.objects.into_iter().map(|object| object.key).collect();
        pages.push((keys, page.next.clone()));
        match page.next {
            Some(next) => from = Some(next),
            None => return pages,
        }
    }
}

fn after(key: &str) -> Option<ListCursor> {
    Some(ListCursor::after(key.to_owned()))
}

async fn holding(keys: &[&str]) -> MemoryBackend {
    let memory = MemoryBackend::new();
    for key in keys {
        memory.put(key, Bytes::from("v")).await.unwrap();
    }
    memory
}

/// Asserts that a store that lists in key order gives pages under the prefix after the last key of
/// the page before, each full page with the cursor of its last key and the short last one with
/// none; and that when the last page is full, one more, empty, ends the listing.
#[tokio::test]
async fn a_listing_in_key_order_resumes_after_the_last_key_of_each_page() {
    let memory = holding(&["p/a", "p/b", "p/c", "p/d", "p/e", "q/x"]).await;
    let listed = pages(&memory, "p/", 2).await;
    let expected = vec![
        (vec!["p/a".to_owned(), "p/b".to_owned()], after("p/b")),
        (vec!["p/c".to_owned(), "p/d".to_owned()], after("p/d")),
        (vec!["p/e".to_owned()], None),
    ];
    assert_eq!(listed, expected);

    let memory = holding(&["p/a", "p/b"]).await;
    let listed = pages(&memory, "p/", 2).await;
    let expected = vec![
        (vec!["p/a".to_owned(), "p/b".to_owned()], after("p/b")),
        (Vec::new(), None),
    ];
    assert_eq!(listed, expected);
}

/// Asserts that a store that lists in key order refuses the cursor of an S3 store, which names no
/// key, with the error that says so, and lists nothing.
#[cfg(feature = "s3")]
#[tokio::test]
async fn a_listing_in_key_order_refuses_the_cursor_of_an_s3_store() {
    let memory = holding(&["p/a"]).await;
    let token = ListCursor(Cursor::Token(objstore_s3::ListToken::continuation("t")));
    let refused = memory.list_from("p/", Some(&token), 2).await;
    let why = "listing \"p/\": a cursor of another store, which names no key";
    assert_eq!(refused, Err(Error::Other(why.to_owned())));
}

/// A store whose pages are its own: one object, and a cursor of its own, whatever is asked.
struct OwnPages;

/// The page every call of [`OwnPages`] gives.
fn own_page() -> ListedPage {
    let object = Listed {
        key: "from-list-from".to_owned(),
        size: 1,
        modified: 2,
        tag: "t".to_owned(),
    };
    ListedPage {
        objects: vec![object],
        next: after("own"),
    }
}

#[async_trait]
impl Backend for OwnPages {
    async fn put(&self, _: &str, _: Bytes) -> Result<(), Error> {
        Ok(())
    }
    async fn put_if_match(&self, _: &str, _: Bytes, _: &str) -> Result<String, Error> {
        Ok(String::new())
    }
    async fn get(&self, key: &str, _: Option<ByteRange>) -> Result<Bytes, Error> {
        Err(Error::NotFound(key.to_owned()))
    }
    async fn head(&self, key: &str) -> Result<Meta, Error> {
        Err(Error::NotFound(key.to_owned()))
    }
    async fn delete(&self, _: &str) -> Result<(), Error> {
        Ok(())
    }
    async fn list(&self, _: &str) -> Result<Vec<Listed>, Error> {
        Ok(Vec::new())
    }
    async fn list_from(
        &self,
        _: &str,
        _: Option<&ListCursor>,
        _: usize,
    ) -> Result<ListedPage, Error> {
        Ok(own_page())
    }
}

/// Asserts that the cache in front of a store gives the store's own page and cursor, not one cut
/// from the store's whole listing (which is empty here).
#[tokio::test]
async fn the_cache_gives_the_pages_of_the_store_it_wraps() {
    let cached = CachedStore::new(Arc::new(OwnPages), 0);
    let page = cached.list_from("p/", after("x").as_ref(), 5).await;
    assert_eq!(page, Ok(own_page()));
}
