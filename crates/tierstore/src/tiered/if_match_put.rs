//! The `If-Match` put over two tiers (`docs/design/put-without-lock.md`, 5.4 (b), and
//! `docs/design/hot-tier-at-store-speed.md`, section 6), and the `ETag` a client is shown.
//!
//! **When.** Only with `hot_store.stable_etags` on ([`Inner::tokens_shown`]), over a hot tier of
//! stubs (`crate::stub::writes_stubs`) and a cold tier that keeps write tokens, under the format
//! `active-marks`. There the write token is one identity of an object in both tiers: every plain
//! put writes its object with a token, the leader copies the token with the cold copy, and a stub
//! keeps the token of the object it was evicted from. Anywhere else `If-Match` stays 501
//! ([`Inner::refuse_swap`]), as before, since a tier's tag changes when the object moves.
//!
//! **The `ETag`.** With the setting on, the tag a client is shown (the answer to a put, a HEAD,
//! the meta of a read) is the object's write token, in whichever tier holds it; an object written
//! without one (a completed multipart upload) shows the tag of its tier. A listing shows the
//! tier's tag: an S3 listing carries no metadata, and a HEAD per key would cost too much.
//!
//! **The put**, in order:
//!
//! 1. **Wave 1**, the hot HEAD and the marker together. The identity of the key
//!    ([`identity`]) is the token of the hot object, or the token the stub at the key keeps of
//!    the object it stands for; where hot holds nothing and the marker does not say the key was
//!    deleted, the token of the cold object, which one cold HEAD gives (a key evicted before
//!    stubs). No identity is 404; another one is 412. Nothing is locked or written.
//! 2. **The lock**, `LOCK(OVERWRITE)` on the marker ([`Inner::take_lock`]).
//! 3. **The HEAD under the lock**, as wave 1 found the identity. Another identity is 409
//!    `ConditionalRequestConflict`: the key changed between wave 1 and the lock.
//! 4. **The replace**, with a new token, `If-Match` the hot tag the HEAD under the lock read (the
//!    stub's own tag for a stub), or create-only where hot holds nothing. A plain put lands
//!    without the lock (the one-wave put waits only on the marker after its object), so one that
//!    lands between the HEAD and the replace makes the hot store refuse the replace: 409, and the
//!    plain put stands.
//! 5. **The answer**, the new token, then the release (`DIRTY`, keeping `gone`), as the overwrite
//!    releases.

use std::sync::Arc;

use super::Inner;
use super::entry_put::hot_full;
use super::overwrite::stale;
use super::pause::WriteRoute;
use crate::stub::writes_stubs;
use crate::{Error, MarkMove, MarkSeen, MarkerWhy, Markers, Meta, PartBody, PutAnswer};

/// The identity an `If-Match` put compares: the write token of the object of `meta`, or of the
/// object a stub stands for, or, for one written without a token, its tag.
fn identity(meta: &Meta) -> &str {
    match &meta.stub {
        Some(stub) => stub.write_token.as_deref().unwrap_or(&stub.tag),
        None => meta.write_token.as_deref().unwrap_or(&meta.tag),
    }
}

/// What holds the key, as an `If-Match` put reads it.
enum Found {
    /// The hot object or stub of this meta.
    Hot(Meta),
    /// Nothing in hot, and the cold object of this meta.
    Cold(Meta),
}

impl Found {
    fn identity(&self) -> &str {
        match self {
            Self::Hot(meta) | Self::Cold(meta) => identity(meta),
        }
    }
}

fn conflict(key: &str) -> Error {
    Error::Conflict(key.to_owned())
}

impl Inner {
    /// Whether the proxy shows write tokens as `ETag`s and compares them on `If-Match` (see the
    /// module).
    pub(super) fn tokens_shown(&self) -> bool {
        self.config.marks_put.stable_etags
            && writes_stubs(self.hot.as_ref())
            && self.cold.keeps_write_tokens()
    }

    /// `meta` with the tag a client is shown: its write token where [`Inner::tokens_shown`].
    pub(super) fn shown(&self, mut meta: Meta) -> Meta {
        if self.tokens_shown()
            && let Some(token) = &meta.write_token
        {
            meta.tag.clone_from(token);
        }
        meta
    }

    /// The answer of a put that wrote its object with `token`, with the tag a client is shown.
    pub(super) fn named(
        &self,
        answer: Option<PutAnswer>,
        token: Option<[u8; 16]>,
    ) -> Option<PutAnswer> {
        match token {
            Some(token) if self.tokens_shown() => Some(PutAnswer {
                tag: hex::encode(token),
                modified: answer.and_then(|answer| answer.modified),
            }),
            _ => answer,
        }
    }

    /// The `If-Match` put of `key` on `etag` (see the module), or the refusal of
    /// [`Inner::refuse_swap`] where tokens are not shown or the format is not `active-marks`.
    pub(super) async fn swap_on_token(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        etag: &str,
    ) -> Result<String, Error> {
        if !self.tokens_shown() {
            return self.refuse_swap(key, etag).await;
        }
        let (route, _writing) = self.route_write(key).await?;
        let WriteRoute::Marks(markers) = route else {
            return self.refuse_swap(key, etag).await;
        };
        self.require_live(key)?;
        let (hot, marker) = futures::join!(self.head_hot(key), markers.read(key));
        let marker = marker?;
        let gone = marker.as_ref().is_some_and(|seen| seen.marker.gone);
        let found = self.found(key, hot?, gone).await?;
        match found {
            None => return Err(Error::NotFound(key.to_owned())),
            Some(found) if found.identity() != etag => {
                return Err(Error::PreconditionFailed(key.to_owned()));
            }
            Some(_) => {}
        }
        let swapped = self.swap_locked(markers, key, len, body, etag, marker);
        swapped.await.map_err(hot_full)
    }

    /// What holds `key` given the hot HEAD's `hot`: the hot object or stub, or, where hot holds
    /// nothing and the key is not `gone`, the cold object, if there is one.
    async fn found(
        &self,
        key: &str,
        hot: Option<Meta>,
        gone: bool,
    ) -> Result<Option<Found>, Error> {
        if let Some(meta) = hot {
            return Ok(Some(Found::Hot(meta)));
        }
        if gone {
            return Ok(None);
        }
        match self.cold.head(key).await {
            Ok(meta) => Ok(Some(Found::Cold(meta))),
            Err(Error::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Steps 2 to 5 of the module, from the marker wave 1 read.
    async fn swap_locked(
        &self,
        markers: &Arc<Markers>,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        etag: &str,
        marker: Option<MarkSeen>,
    ) -> Result<String, Error> {
        let mut held = self
            .take_lock(markers, key, MarkerWhy::Overwrite, marker, false)
            .await?;
        let found = self
            .found(key, self.head_hot(key).await?, held.gone())
            .await?;
        let over = match &found {
            Some(found) if found.identity() == etag => match found {
                Found::Hot(meta) => Some(meta.tag.clone()),
                Found::Cold(_) => None,
            },
            _ => return Err(conflict(key)),
        };
        if !held.may_destroy() {
            return Err(stale(key));
        }
        let token = crate::lease::new_bits();
        let write = self
            .hot
            .put_stream_with_token(key, len, body, over.as_deref(), token);
        match held.lease(write).await {
            Ok(_) => {}
            Err(Error::PreconditionFailed(_) | Error::NotFound(_) | Error::AlreadyExists(_)) => {
                return Err(conflict(key));
            }
            Err(error) => return Err(error),
        }
        held.release(MarkMove::Release { changed: false });
        Ok(hex::encode(token))
    }
}
