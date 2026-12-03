//! The listings of the S3 backend: `list`, `list_page` and `list_from` are ListObjectsV2 with
//! `prefix` and a `max-keys` of at most 1000, following the `continuation-token` of each answer
//! until the page has the objects asked for or the listing ends.
//!
//! `list_page` names the key it starts after as `start-after` on its first request, which a
//! directory bucket of S3 Express One Zone refuses (501 `NotSupported`). `list_from` sends no
//! `start-after` for a cursor this backend gave: the cursor holds the store's continuation token,
//! so a listing resumes where the store says, in the store's order, which on a directory bucket
//! is not the order of the keys. A cursor that names a key (one of a store that lists in key order)
//! is sent as `start-after`.

use objstore_s3::s3::StampedObject;
use objstore_s3::{KeyPrefix, ListToken, PageSize};

use super::{S3Backend, map_error, object_key, unquoted};
use crate::backend::Cursor;
use crate::{Error, ListCursor, Listed, ListedPage};

/// An object of a listing of the client as one of this crate.
fn listed_of(object: StampedObject) -> Listed {
    Listed {
        key: object.key.as_str().to_owned(),
        size: object.size,
        modified: object.modified_millis,
        tag: unquoted(&object.etag),
    }
}

impl S3Backend {
    /// At most `limit` of the objects under `prefix`, from where `from` says (at the start for
    /// `None`), in the store's order, asking for a page of the client at a time; and the token
    /// that resumes the listing after them, `None` when it has ended. A page that repeats the
    /// token it was sent ends the listing with an [`Error::Other`].
    pub(super) async fn listed(
        &self,
        prefix: &str,
        from: Option<ListToken>,
        limit: usize,
    ) -> Result<(Vec<Listed>, Option<ListToken>), Error> {
        let under = KeyPrefix::new(prefix).map_err(|_| Error::InvalidKey(prefix.to_owned()))?;
        let mut after = from;
        let mut listed = Vec::new();
        while listed.len() < limit {
            let room = limit - listed.len();
            let size = u16::try_from(room).ok().and_then(PageSize::new);
            let size = size.unwrap_or(PageSize::MAX);
            let page = self.store.list_stamped(&under, after.as_ref(), size);
            let page = page.await.map_err(|e| map_error(e, prefix))?;
            listed.extend(page.objects.into_iter().map(listed_of));
            let Some(next) = page.next else {
                return Ok((listed, None));
            };
            if after.as_ref() == Some(&next) {
                let why = format!("{prefix:?} listing stalled: the token did not change");
                return Err(Error::Other(why));
            }
            after = Some(next);
        }
        Ok((listed, after))
    }

    /// [`Backend::list_page`](crate::Backend::list_page): the first `max_keys` objects after
    /// `start_after`, sent as `start-after`.
    pub(super) async fn listed_after(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
    ) -> Result<Vec<Listed>, Error> {
        let after = start_after.map(object_key).transpose()?;
        let after = after.map(|key| ListToken::after(&key));
        let (mut listed, _) = self.listed(prefix, after, max_keys).await?;
        listed.truncate(max_keys);
        Ok(listed)
    }

    /// [`Backend::list_from`](crate::Backend::list_from): a page from the store's token (module
    /// docs), and the cursor that holds the token of the next.
    pub(super) async fn listed_from(
        &self,
        prefix: &str,
        from: Option<&ListCursor>,
        max_keys: usize,
    ) -> Result<ListedPage, Error> {
        let token = match from.map(|cursor| &cursor.0) {
            None => None,
            Some(Cursor::Token(token)) => Some(token.clone()),
            Some(Cursor::After(key)) => Some(ListToken::after(&object_key(key)?)),
        };
        let (objects, next) = self.listed(prefix, token, max_keys).await?;
        let next = next.map(|token| ListCursor(Cursor::Token(token)));
        Ok(ListedPage { objects, next })
    }
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
