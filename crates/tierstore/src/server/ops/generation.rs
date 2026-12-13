//! The write-through of a node that holds the claim of its key's claimable prefix
//! (`docs/design/write-behind-ownership.md` 5.2; slice C3): the object it writes carries the
//! generation of the claim, and a write that replaces or deletes is a compare-and-set that a
//! higher generation's object stops.
//!
//! A write that goes through at `hot`, `cold` or no level, of a key whose claimable prefix the node
//! holds live ([`Outbox::gate_for`]), is stored as follows:
//! - a create-only put (`If-None-Match: *`, or the put of a key that only creates) is
//!   [`Backend::put_stream_generation`] with [`PutCondition::Absent`]; no `HEAD` comes before it,
//!   since it can only fill an absent key;
//! - a plain put reads the key's object once, from the store of the claim objects (the upstream
//!   itself, which no cache answers for), and writes under [`PutCondition::Absent`] where the key
//!   has none and under [`PutCondition::Tag`] of the tag it read where it has one;
//! - a put with `If-Match` reads the key's object the same way, and writes under the tag the client
//!   named;
//! - a delete reads the key's object and deletes it under its tag, up to [`ROUNDS`] times: where the
//!   key has none, it is deleted.
//!
//! An object whose generation is above the claim's ends the write with `503 SlowDown` and nothing
//! of it is written; the claim then ends at once ([`Claims::note_superseded`]). The key changing
//! between the read and the write ends a put the same way, since its body was streamed once and
//! cannot be sent again: the client sends it again. A delete reads again.
//!
//! A put that is a copy or a part of an upload, a put of a presigned URL, the write-through of a
//! void record, and every write of a node that holds no live claim on the key's claimable prefix,
//! carry no generation. An object without one counts as generation 0.
//!
//! [`Claims::note_superseded`]: crate::server::outbox::claims::Claims::note_superseded

use std::sync::Arc;

use super::Writes;
use crate::server::Server;
use crate::server::outbox::node::{Gate, Outbox};
use crate::server::request::Check;
use crate::{Backend, BodyDigests, Error, PartBody, PutAnswer, PutClaim, PutCondition, PutKind};

/// The most times a delete reads the key's object and tries again, when the key changes between
/// its read and its delete.
const ROUNDS: usize = 8;

/// How the body of a put through is stored.
pub(super) enum Putting {
    /// Create-only; in the hot tier alone, for a put of a presigned URL.
    Creates { hot_only: bool },
    /// A plain put of the full key, which replaces the key where the backend replaces; `claim`
    /// holds the tags the request named for its body.
    Replaces(PutClaim),
    /// A put with `If-Match`: it replaces the object that has this tag, without quotes.
    Swaps(String),
}

impl Putting {
    /// How a put of the key `writes` says, whose request is `check`, is stored.
    pub(super) fn of(writes: Writes<'_>, check: &Check) -> Self {
        match writes {
            Writes::Creates => Self::Creates { hot_only: false },
            Writes::Presigned(_) => Self::Creates { hot_only: true },
            Writes::Full => Self::Replaces(check.claim()),
            Writes::Swaps(tag) => Self::Swaps(tag.to_owned()),
        }
    }
}

/// The claim of the node that a write of one key goes through under.
pub(super) struct Claimant {
    outbox: Arc<Outbox>,
    /// The claimable prefix of the key.
    prefix: String,
    /// The generation the node holds the claim at.
    generation: u64,
}

impl Claimant {
    /// The claim `outbox` holds on the claimable prefix of `key`, if it holds a live one.
    fn of(outbox: &Arc<Outbox>, key: &str) -> Option<Self> {
        match outbox.gate_for(key)? {
            Gate::Free => None,
            Gate::Held { prefix, generation } => Some(Self {
                outbox: Arc::clone(outbox),
                prefix,
                generation,
            }),
        }
    }

    /// The tag of the object of `key` upstream, none if it has none, read from the store of the
    /// claim objects.
    ///
    /// # Errors
    /// [`Error::SlowDown`] when the object has a generation above the claim's: the claim ends.
    /// The error of the `HEAD` if it fails.
    async fn seen(&self, key: &str) -> Result<Option<String>, Error> {
        let claims = self.outbox.claims();
        match claims.store().head(key).await {
            Err(Error::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
            Ok(meta) => {
                let higher = meta.generation.unwrap_or(0);
                if higher > self.generation {
                    claims.note_superseded(&self.prefix, self.generation, higher);
                    let at = self.generation;
                    return Err(Error::SlowDown(format!(
                        "{key} has an object of generation {higher}, above the generation {at} of this node's claim"
                    )));
                }
                Ok(Some(meta.tag))
            }
        }
    }

    /// A create-only put.
    async fn create(
        &self,
        backend: &dyn Backend,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<Option<PutAnswer>, Error> {
        let put =
            backend.put_stream_generation(key, len, body, PutCondition::Absent, self.generation);
        answered(put.await)
    }

    /// A plain put: under the tag of the object that was there, or where the key had none. A key
    /// that changed since is `SlowDown`, as the body cannot be sent again.
    async fn replace(
        &self,
        backend: &dyn Backend,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<Option<PutAnswer>, Error> {
        let seen = self.seen(key).await?;
        let condition = seen
            .as_deref()
            .map_or(PutCondition::Absent, PutCondition::Tag);
        let put = backend.put_stream_generation(key, len, body, condition, self.generation);
        match put.await {
            Err(
                Error::PreconditionFailed(_)
                | Error::AlreadyExists(_)
                | Error::NotFound(_)
                | Error::Conflict(_),
            ) => Err(Error::SlowDown(format!(
                "{key} changed while it was written; its put was not made"
            ))),
            put => answered(put),
        }
    }

    /// A put under the tag `tag` the client named: its answers are those of a put with `If-Match`.
    async fn swap(
        &self,
        backend: &dyn Backend,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        tag: &str,
    ) -> Result<Option<PutAnswer>, Error> {
        self.seen(key).await?;
        let condition = PutCondition::Tag(tag);
        let put = backend.put_stream_generation(key, len, body, condition, self.generation);
        answered(put.await)
    }

    /// A delete: of the object that is there, under its tag; of none, nothing. The key changing
    /// between the read and the delete is read again, [`ROUNDS`] times at most.
    async fn delete(&self, backend: &dyn Backend, key: &str) -> Result<(), Error> {
        for _ in 0..ROUNDS {
            let Some(tag) = self.seen(key).await? else {
                return Ok(());
            };
            match backend.delete_if_match(key, &tag).await {
                Err(Error::PreconditionFailed(_) | Error::NotFound(_) | Error::Conflict(_)) => {}
                deleted => return deleted,
            }
        }
        Err(Error::SlowDown(format!(
            "{key} changed {ROUNDS} times while it was deleted; its delete was not made"
        )))
    }
}

/// The answer of a put that gave the tag of its object.
fn answered(put: Result<String, Error>) -> Result<Option<PutAnswer>, Error> {
    put.map(|tag| {
        Some(PutAnswer {
            tag,
            modified: None,
        })
    })
}

/// Stores the body of a put of `key` through `backend`, as `putting` says: under the claim
/// `claimant`, if the node holds one on the key's claimable prefix, else as a put through always
/// was. `digests` are the hashes the request named, for a put that carries no generation.
pub(super) async fn store(
    backend: &dyn Backend,
    key: &str,
    len: Option<u64>,
    body: PartBody<'_>,
    digests: BodyDigests,
    putting: Putting,
    claimant: Option<Claimant>,
) -> Result<Option<PutAnswer>, Error> {
    match (putting, claimant) {
        (Putting::Creates { hot_only: false }, Some(claimant)) => {
            claimant.create(backend, key, len, body).await
        }
        (Putting::Replaces(_), Some(claimant)) => claimant.replace(backend, key, len, body).await,
        (Putting::Swaps(tag), Some(claimant)) => claimant.swap(backend, key, len, body, &tag).await,
        (Putting::Swaps(tag), None) => {
            let put = backend.put_stream_if_match(key, len, body, &tag);
            let modified = None;
            put.await.map(|tag| Some(PutAnswer { tag, modified }))
        }
        (Putting::Replaces(claim), None) => {
            let kind = PutKind::Replaces(&claim);
            backend
                .put_stream_digested(key, len, body, kind, digests)
                .await
        }
        (Putting::Creates { hot_only }, _) => {
            let kind = if hot_only {
                PutKind::CreatesHotOnly
            } else {
                PutKind::Creates
            };
            backend
                .put_stream_digested(key, len, body, kind, digests)
                .await
        }
    }
}

/// Deletes `key` through `backend`: under the claim `outbox` holds on the key's claimable prefix,
/// if it holds a live one, else as a delete through always was.
///
/// # Errors
/// The backend's; [`Error::SlowDown`] when the object has a higher generation than the claim's,
/// or changed [`ROUNDS`] times while it was deleted.
pub(in crate::server) async fn delete_through(
    outbox: Option<&Arc<Outbox>>,
    backend: &dyn Backend,
    key: &str,
) -> Result<(), Error> {
    match outbox.and_then(|outbox| Claimant::of(outbox, key)) {
        Some(claimant) => claimant.delete(backend, key).await,
        None => backend.delete(key).await,
    }
}

impl Server {
    /// The claim this node's outbox holds on the claimable prefix of `key`, if it holds a live one.
    pub(super) fn claimant(&self, key: &str) -> Option<Claimant> {
        if !crate::GENERATIONS {
            return None;
        }
        Claimant::of(self.outbox()?, key)
    }
}

#[cfg(test)]
#[path = "generation_tests.rs"]
mod tests;
