//! The objects of a listing, and the pages of [`Backend::list_from`]: a listing in the store's own
//! order, resumed where the store says.
//!
//! Most stores list in ascending key order and resume a listing after a key (S3's `start-after`).
//! A directory bucket of S3 Express One Zone does neither: its pages are "not in lexicographical
//! order", it refuses `start-after` (501 `NotSupported`), and only the continuation token it gave
//! with a page resumes a listing. A caller that has to list such a store, as the leader lists the
//! hot tier and the marks bucket, reads a page and the [`ListCursor`] of the next with
//! [`Backend::list_from`], keeps that cursor rather than a key, and takes no order from the keys.

use crate::{Backend, Error};

/// One object in a listing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Listed {
    /// The object's key.
    pub key: String,
    /// The object's size in bytes.
    pub size: u64,
    /// When the object was last written, as in [`Meta::modified`](crate::Meta::modified).
    pub modified: u64,
    /// The object's content tag, as [`Backend::head`] gives it in
    /// [`Meta::tag`](crate::Meta::tag) (the tier that answers the HEAD is the one whose listing
    /// entry is kept; see each backend).
    pub tag: String,
}

/// Where a listing of [`Backend::list_from`] goes on: the cursor the page before gave, which the
/// caller hands back unchanged. It names the last key of that page, for a store that lists in key
/// order, or holds the continuation token the S3 store issued, which only that store reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListCursor(pub(crate) Cursor);

/// What a [`ListCursor`] holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cursor {
    /// The listing goes on after this key.
    After(String),
    /// The continuation token of an S3 store.
    #[cfg(feature = "s3")]
    Token(objstore_s3::ListToken),
}

impl ListCursor {
    /// The cursor of a listing that goes on after `key`.
    pub(crate) fn after(key: String) -> Self {
        Self(Cursor::After(key))
    }
}

/// A page of [`Backend::list_from`]: its objects, in the store's order, and the cursor of the next
/// page, `None` only when the listing has ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListedPage {
    /// The objects of the page.
    pub objects: Vec<Listed>,
    /// Where the next page starts, or `None` if this is the last.
    pub next: Option<ListCursor>,
}

/// Whether `key` sorts after the key a listing is to start after, if there is one.
fn is_after(key: &str, start_after: Option<&str>) -> bool {
    start_after.is_none_or(|after| key > after)
}

/// The provided [`Backend::list_page`]: the page cut from the whole listing.
pub(crate) async fn cut_page<B: Backend + ?Sized>(
    backend: &B,
    prefix: &str,
    start_after: Option<&str>,
    max_keys: usize,
) -> Result<Vec<Listed>, Error> {
    let all = backend.list(prefix).await?;
    let page = all
        .into_iter()
        .filter(|object| is_after(&object.key, start_after))
        .take(max_keys);
    Ok(page.collect())
}

/// The provided [`Backend::list_from`], for a store that lists in key order: a page of
/// [`Backend::list_page`] after the key of `from`, whose next page starts after its last key unless
/// it is short, the last. A cursor of an S3 store is [`Error::Other`]: it names no key.
pub(crate) async fn page_by_key<B: Backend + ?Sized>(
    backend: &B,
    prefix: &str,
    from: Option<&ListCursor>,
    max_keys: usize,
) -> Result<ListedPage, Error> {
    let after = match from.map(|cursor| &cursor.0) {
        None => None,
        Some(Cursor::After(key)) => Some(key.as_str()),
        #[cfg(feature = "s3")]
        Some(Cursor::Token(_)) => {
            let why = format!("listing {prefix:?}: a cursor of another store, which names no key");
            return Err(Error::Other(why));
        }
    };
    let objects = backend.list_page(prefix, after, max_keys).await?;
    let full = objects.len() >= max_keys;
    let last = objects.last().filter(|_| full);
    let next = last.map(|object| ListCursor::after(object.key.clone()));
    Ok(ListedPage { objects, next })
}

#[cfg(test)]
#[path = "backend_list_tests.rs"]
mod tests;
