//! The part of `tierstore outbox lost <node>` that is the claims' (`docs/design/ack-levels.md`
//! section 9, `docs/design/write-behind-ownership.md` 4.4; slice C2): a node that is gone for good
//! is taken out of `earlier` in every claim object that lists it, so that it no longer counts
//! toward `earlier_max` and no reader asks it. Its claims need no release: the application raises
//! their generation when it moves the prefixes.
//!
//! The node lists `<state_prefix>claims/` a page of [`LOST_PAGE`] at a time and, for each object,
//! reads it and writes it without the node's entry, with `If-Match` on the tag it read; a write
//! that finds the object changed reads again, at most [`ROUNDS`] times. An object that does not
//! read is left as it is and counted. The call is made again for a store that failed: what it
//! took out stays out.

use bytes::Bytes;

use super::{ClaimError, ClaimObject, Claims, ROUNDS};
use crate::Error;

/// The most claim objects listed at once.
pub(crate) const LOST_PAGE: usize = 1000;

/// What `outbox lost` did to the claim objects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LostFrom {
    /// The claim objects that listed the node in `earlier`, and no longer do.
    pub(crate) claims: u64,
    /// The claim objects that did not read, left as they are.
    pub(crate) unreadable: u64,
}

/// What `outbox lost` did to one claim object.
enum Took {
    Out,
    NotListed,
    Unreadable,
}

impl Claims {
    /// Takes the node `node` out of `earlier` in each claim object under this node's
    /// `state_prefix` that lists it (see the module).
    ///
    /// # Errors
    /// [`ClaimError::Invalid`] for an empty name and on a node with no `state_prefix`;
    /// [`ClaimError::LostSelf`] for this node's own id; [`ClaimError::Store`] when the store fails
    /// the listing, a read or a write; [`ClaimError::Unsettled`] for an object that changed under
    /// every write.
    pub(crate) async fn lost(&self, node: &str) -> Result<LostFrom, ClaimError> {
        if node.is_empty() {
            return Err(ClaimError::Invalid("name the node that is lost".to_owned()));
        }
        let Some(state_prefix) = &self.state_prefix else {
            let why = "this node has no outbox.state_prefix, under which the claim objects are";
            return Err(ClaimError::Invalid(why.to_owned()));
        };
        if node == self.node {
            return Err(ClaimError::LostSelf(node.to_owned()));
        }
        if !super::super::SLICE_C2 {
            return Ok(LostFrom::default());
        }
        let claims = format!("{state_prefix}claims/");
        let mut from = None;
        let mut done = LostFrom::default();
        loop {
            let page = self
                .store
                .list_from(&claims, from.as_ref(), LOST_PAGE)
                .await;
            let page = page.map_err(|error| ClaimError::Store {
                key: claims.clone(),
                error,
            })?;
            for listed in &page.objects {
                match self.take_node_out(&listed.key, node).await? {
                    Took::Out => done.claims += 1,
                    Took::NotListed => {}
                    Took::Unreadable => done.unreadable += 1,
                }
            }
            match page.next {
                Some(next) => from = Some(next),
                None => return Ok(done),
            }
        }
    }

    /// Takes `node` out of `earlier` in the claim object at `key`, if it lists it.
    async fn take_node_out(&self, key: &str, node: &str) -> Result<Took, ClaimError> {
        let failed = |error| ClaimError::Store {
            key: key.to_owned(),
            error,
        };
        for _ in 0..ROUNDS {
            let (bytes, tag) = match self.store.get_tagged(key, None).await {
                Ok(read) => read,
                Err(Error::NotFound(_)) => return Ok(Took::NotListed),
                Err(error) => return Err(failed(error)),
            };
            let object = match ClaimObject::read_any(&bytes) {
                Ok(object) => object,
                Err(why) => {
                    tracing::warn!(
                        "tierstore: outbox: lost: the claim object {key} does not read, and is left as it is: {why}"
                    );
                    return Ok(Took::Unreadable);
                }
            };
            let Some(next) = object.without(node) else {
                return Ok(Took::NotListed);
            };
            match self
                .store
                .put_if_match(key, Bytes::from(next.bytes()), &tag)
                .await
            {
                Ok(_) => return Ok(Took::Out),
                Err(Error::PreconditionFailed(_) | Error::NotFound(_)) => {}
                Err(error) => return Err(failed(error)),
            }
        }
        Err(ClaimError::Unsettled(key.to_owned()))
    }
}
