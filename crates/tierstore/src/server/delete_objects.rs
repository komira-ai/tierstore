//! DeleteObjects (`POST /<bucket>?delete`): up to 1000 keys in one call, each deleted by the
//! single-key path ([`Backend::delete`](crate::Backend::delete)), with a result for each. A key
//! whose policy writes it behind is deleted in the outbox, as a single delete of it would be
//! (`ops::behind`). On a node with an outbox, the delete of every other key whose policy sets no
//! level, `hot` or `cold` is a barrier, as a single delete of it is: it is sent once the records of
//! its order group and of its key, committed before the call arrived, have passed, and is
//! `SlowDown` when the barrier gives up. A key with a record in the outbox whose delete is neither
//! is `SlowDown`: its delete through would go around the record. So is the delete of a key under
//! an open prefix in a process that does not own the outbox (it does not hold the cache lock).
//! A key whose claimable prefix the node holds a live claim on is deleted through under the claim's
//! generation, as a single delete of it is (`ops::generation`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::StreamExt;
use futures::stream::iter;
use hyper::StatusCode;
use hyper::body::Body;
use hyper::header::HeaderMap;
use hyper::http::request::Parts;

use crate::Error;
use crate::journal::is_reserved;
use crate::outbox_copier::{Scope, Seq};

use super::Server;
use super::detached::detached;
use super::digests::Algorithm;
use super::ops::ack::{AckLevel, Barrier, WriteBehind, counting, route_of};
use super::ops::behind::{gave_up, not_owner, through_after_barrier};
use super::ops::generation::delete_through;
use super::ops::placed::read_only;
use super::outbox::node::{Outbox, Reserve, Slot, Wrote, held_back};
use super::reply::{Answer, S3Error, xml_answer};
use super::request::{BoxError, Check, Reader};
use super::xml::{self, Outcome};

/// The most keys one call may name; S3's own limit.
pub(super) const DELETE_KEYS: usize = 1000;

/// The most bytes of the document of a call: 1000 keys of the longest key S3 takes (1024 bytes,
/// each byte at worst the six bytes of `&quot;`), with room for the elements around each.
pub(super) const DELETE_BODY_LIMIT: usize = DELETE_KEYS * (1024 * 6 + 128);

/// What the call says to do with one key of its document, once the keys that cannot be deleted
/// are told from the rest.
enum Plan {
    Delete,
    Refuse(Outcome),
}

/// Where the delete of one key goes.
enum Way {
    /// Through the backend.
    Through,
    /// Into the outbox, in this place.
    Behind(WriteBehind, Slot),
    /// Through the backend, once the records up to this number of the barrier's group and of the
    /// key have passed.
    Ordered(Barrier, Seq),
    /// Nowhere, for the reason given: the key has a record in the outbox that a delete through
    /// would go around, and the outbox takes no other; or the outbox is at its budget and the
    /// upstream refuses its copies.
    Refused(String),
    /// Nowhere: the key is under this open prefix, and another process owns the outbox.
    NotOwner(String),
}

/// The outcome of the delete of one key.
///
/// A delete that lands counts as an answer in the outbox of `acks`, the node's outbox and the
/// level its writes reach: at the level of the policy that writes the key behind, and at the
/// node's level for a delete that goes through.
async fn delete_one(
    backend: &dyn crate::Backend,
    key: &str,
    way: Way,
    acks: Option<&(Arc<Outbox>, AckLevel)>,
) -> Outcome {
    let mut behind_level = match &way {
        Way::Behind(write, _) => Some(AckLevel::from(write.behind.level)),
        _ => None,
    };
    let node = acks.map(|(outbox, _)| outbox);
    let deleted = match way {
        Way::Through => delete_through(node, backend, key).await,
        Way::Behind(write, slot) => {
            let behind = &write.behind;
            match write.outbox.delete_or_void(slot, behind, key).await {
                Ok(Wrote::Behind(_)) => Ok(()),
                // Its trailer found the claim gone: it goes through, after its barrier, and is
                // answered at the node's level.
                Ok(Wrote::Void(_)) => match through_after_barrier(&write.outbox, key).await {
                    Ok(()) => {
                        behind_level = None;
                        backend.delete(key).await
                    }
                    Err(refused) => return told(&refused),
                },
                Err(error) => Err(error),
            }
        }
        Way::Ordered(barrier, upto) => {
            let outbox = &barrier.outbox;
            let wait = outbox.barrier_wait();
            let scope = Scope::Group(barrier.group);
            match outbox.barrier(&scope, Some(key), upto, wait).await {
                Ok(_) => delete_through(node, backend, key).await,
                Err(gave) => return told(&gave_up(key, &gave, wait)),
            }
        }
        Way::Refused(why) => return told(&S3Error::slow_down(why)),
        Way::NotOwner(prefix) => Err(not_owner(key, &prefix)),
    };
    match deleted {
        Ok(()) => {
            if let Some((outbox, reached)) = acks {
                outbox.acked(behind_level.unwrap_or(*reached));
            }
            Outcome::Deleted
        }
        Err(error) => told(&S3Error::from(error)),
    }
}

/// The outcome a refusal is told as: the code and the text a single delete of the key gives.
/// What the store said goes to the log, as it does for a single call.
fn told(refusal: &S3Error) -> Outcome {
    if let Some(why) = refusal.detail() {
        tracing::warn!("tierstore: DeleteObjects: a key failed: {why}");
    }
    Outcome::Failed {
        code: refusal.code(),
        message: refusal.message().to_owned(),
    }
}

/// Whether the request has a header that carries a hash of its body.
fn has_integrity(headers: &HeaderMap) -> bool {
    Algorithm::ALL
        .iter()
        .any(|algorithm| headers.contains_key(algorithm.header()))
}

fn malformed() -> S3Error {
    let text = "The XML you provided was not well-formed or did not validate against our \
                published schema.";
    S3Error::new(StatusCode::BAD_REQUEST, "MalformedXML", text)
}

impl Server {
    /// Deletes the keys of the document, up to [`ServerConfig::delete_concurrency`] at a time,
    /// and answers with the `DeleteResult`: a `Deleted` for each key that is deleted (a key that
    /// is not there is deleted, as S3 has it), left out when the call is `Quiet`, and an `Error`
    /// for each key that is not, with the code of the failure of a single delete of it. A key of
    /// the proxy (`_journal/`, `_tiering/`, `_entries/`) is `AccessDenied` and a key with a
    /// version id is `NotImplemented`; neither is passed to the backend. A key named twice is
    /// deleted once and answered twice. The deletes run on a task of their own, as a single
    /// delete does, so that a client that goes away does not leave the batch half done.
    ///
    /// The body is checked against its hashes as it is read, and the call needs one of them
    /// (`Content-MD5` or an `x-amz-checksum-*` header), as S3 does.
    ///
    /// [`ServerConfig::delete_concurrency`]: super::ServerConfig::delete_concurrency
    pub(super) async fn delete_objects<B>(
        &self,
        parts: &Parts,
        reader: Reader<B>,
        check: Check,
    ) -> Result<Answer, S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        if !has_integrity(&parts.headers) {
            let text = "Missing required header for this request: Content-MD5 or \
                        x-amz-checksum-*.";
            return Err(S3Error::new(
                StatusCode::BAD_REQUEST,
                "InvalidRequest",
                text,
            ));
        }
        let (body, _held) = self.whole_body(reader, check).await?;
        let asked = xml::parse_delete(&body).ok_or_else(malformed)?;
        if asked.objects.is_empty() || asked.objects.len() > DELETE_KEYS {
            return Err(malformed());
        }
        let plans: Vec<Plan> = asked
            .objects
            .iter()
            .map(|object| plan(object, self.placed(&object.key)))
            .collect();
        let mut seen = HashSet::new();
        let doomed: Vec<(String, Way)> = asked
            .objects
            .iter()
            .zip(&plans)
            .filter(|(_, plan)| matches!(plan, Plan::Delete))
            .filter(|(object, _)| seen.insert(object.key.clone()))
            .map(|(object, _)| {
                let way = self.way_of(&object.key);
                (object.key.clone(), way)
            })
            .collect();
        let slot = self.detached_slot()?;
        let backend = Arc::clone(&self.backend);
        let acks = counting(&self.config);
        let width = self.config.delete_concurrency.max(1);
        let done = detached(slot, async move {
            let deletes = doomed.into_iter().map(|(key, way)| {
                let backend = Arc::clone(&backend);
                let acks = &acks;
                async move {
                    let outcome = delete_one(backend.as_ref(), &key, way, acks.as_ref()).await;
                    (key, outcome)
                }
            });
            let outcomes: HashMap<String, Outcome> = iter(deletes)
                .buffer_unordered(width)
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect();
            Ok(outcomes)
        })
        .await
        .map_err(S3Error::from)?;
        let results: Vec<(&str, Outcome)> = asked
            .objects
            .iter()
            .zip(plans)
            .map(|(object, plan)| {
                let outcome = match plan {
                    Plan::Refuse(outcome) => outcome,
                    Plan::Delete => done[&object.key].clone(),
                };
                (object.key.as_str(), outcome)
            })
            .collect();
        let xml = xml::delete_result(&results, asked.quiet);
        Ok(xml_answer(StatusCode::OK, xml))
    }
}

impl Server {
    /// Where the delete of `key` goes: behind where its policy's level and the outbox say so,
    /// and after its barrier where it is one.
    fn way_of(&self, key: &str) -> Way {
        let cache = self.config.cache.as_ref();
        if let Some(open) = cache.and_then(|cache| cache.unowned_open(key)) {
            return Way::NotOwner(open.prefix.clone());
        }
        let route = route_of(&self.config, key, None);
        if let Some(write) = route.behind {
            return match write.outbox.reserve(&write.behind, key) {
                Reserve::Behind(slot) => Way::Behind(write, slot),
                Reserve::Refused(why) => Way::Refused(why),
                Reserve::Through => Way::Through,
                Reserve::NotOwner => Way::NotOwner(write.behind.open.prefix),
            };
        }
        if let Some(barrier) = route.barrier {
            let upto = barrier.outbox.arrived();
            return Way::Ordered(barrier, upto);
        }
        match self.outbox() {
            Some(outbox) if outbox.has_record(key) => Way::Refused(held_back(key)),
            _ => Way::Through,
        }
    }
}

/// What the call does with `object`: a key of the proxy, a key under a placement of a node-local
/// tree (`placed`) or a version id is refused for that key alone.
fn plan(object: &xml::DeleteObject, placed: bool) -> Plan {
    if is_reserved(&object.key) {
        return Plan::Refuse(told(&S3Error::from(Error::Reserved(object.key.clone()))));
    }
    if placed {
        let refused = read_only();
        return Plan::Refuse(Outcome::Failed {
            code: refused.code(),
            message: refused.message().to_owned(),
        });
    }
    if object.versioned {
        return Plan::Refuse(Outcome::Failed {
            code: "NotImplemented",
            message: "versions are not supported: this bucket has none.".to_owned(),
        });
    }
    Plan::Delete
}
