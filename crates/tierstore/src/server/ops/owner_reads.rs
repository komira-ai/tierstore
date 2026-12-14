//! Reads of keys that another node has written and not yet copied
//! (`docs/design/write-behind-ownership.md` 9; slice C4).
//!
//! A `GET` or `HEAD` whose key neither the cache nor the upstream has, under a prefix open to
//! write-behind with claim segments, asks the nodes that hold or held the claim of the key's
//! claimable prefix (`Server::read_claimants`), when the node has an outbox with a
//! `state_prefix` and a `peer_key_file`; a node without either asks no one and counts nothing. The
//! claim object of the prefix is read from the upstream and kept for `claim_cache`
//! (`Peers::claim_of`), the read and the asks within one `peer_read_wait`; its current claimant and the earlier ones it lists (at most
//! `earlier_max`) are asked over the peer channel, leaving out this node and every entry with no
//! peer address ([`ask`]). A record is answered as the front answers one it has, its conditions
//! and `response-*` overrides judged and its body streamed through; a delete not yet copied, and
//! every other outcome, leave the read to be answered as the upstream answered it, `404`
//! `NoSuchKey`. Each read that asks is counted once ([`Read`]).

use bytes::Bytes;
use hyper::StatusCode;
use hyper::http::request::Parts;

use super::{conditional, object_headers, overridden, overrides, read_answer};
use crate::Meta;
use crate::server::Server;
use crate::server::ops::ack::HEADER;
use crate::server::peer::{Question, Read, Record, Shape, Verdict, ask};
use crate::server::reply::{Answer, S3Error, answer};
use crate::server::request::{Query, header};

impl Server {
    /// The answer to a `GET` (with `body`) or `HEAD` of `key`, which the upstream does not have,
    /// from the nodes that hold or held the claim of its claimable prefix (see the module); `None`
    /// leaves the read to the upstream's `404`.
    ///
    /// # Errors
    /// The refusals of the conditions of the request, of a range the record does not cover, and
    /// of a `response-*` override.
    pub(super) async fn read_claimants(
        &self,
        parts: &Parts,
        query: &Query,
        key: &str,
        body: bool,
    ) -> Result<Option<Answer>, S3Error> {
        if !crate::server::peer::ANSWERING {
            return Ok(None);
        }
        let Some(outbox) = self.outbox() else {
            return Ok(None);
        };
        let peers = outbox.peers();
        let needed = (outbox.claimable_of(key), outbox.state_prefix(), peers.key());
        let (Some(prefix), Some(state_prefix), Some((id, secret))) = needed else {
            return Ok(None);
        };
        let claims = outbox.claims();
        let mut deadline = outbox.sleeper().sleep(peers.read_wait());
        let read = tokio::select! {
            read = peers.claim_of(outbox, state_prefix, prefix) => read,
            () = &mut deadline => Err(format!("the claim object of {prefix} did not come in time")),
        };
        let object = match read {
            Ok(object) => object,
            Err(why) => {
                tracing::warn!("tierstore: peer: {why}");
                peers.count(Read::Unreachable);
                return Ok(None);
            }
        };
        let claimants = object.map(|object| object.claimants(claims.earlier_max()));
        let targets: Vec<String> = claimants
            .into_iter()
            .flatten()
            .filter(|claimant| claimant.node != claims.node() && !claimant.peer.is_empty())
            .map(|claimant| claimant.peer)
            .collect();
        let range = if body {
            header(&parts.headers, "range")
        } else {
            None
        };
        let question = Question {
            key,
            head: !body,
            range,
        };
        let signing = (id.as_str(), secret.as_str());
        let verdict = ask(outbox, signing, &question, &targets, &mut deadline).await;
        match verdict {
            Verdict::Record(record) => {
                peers.count(Read::Record);
                record_answer(parts, query, key, body, record).map(Some)
            }
            Verdict::Tombstone => {
                peers.count(Read::Tombstone);
                Ok(None)
            }
            Verdict::Nothing => {
                peers.count(Read::Nothing);
                Ok(None)
            }
            Verdict::Unreachable => {
                peers.count(Read::Unreachable);
                Ok(None)
            }
        }
    }
}

/// The answer a `GET` (with `body`) or `HEAD` of `key` gets from the record `record` a claimant
/// has, as the front answers a record of its own: the conditions of the request judged against
/// the record's tag and time, `x-tierstore-ack` the record's level, the `response-*` overrides of
/// `query` set, and the body streamed as it arrives.
fn record_answer(
    parts: &Parts,
    query: &Query,
    key: &str,
    body: bool,
    record: Record,
) -> Result<Answer, S3Error> {
    let set = overrides(query)?;
    let Record {
        tag,
        modified,
        ack,
        size,
        shape,
    } = record;
    let meta = Meta {
        size,
        tag,
        modified,
        write_token: None,
        stub: None,
        generation: None,
    };
    if let Some(early) = conditional(parts, key, &meta)? {
        return Ok(early);
    }
    let mut headers = object_headers(&meta);
    headers.push((HEADER, ack));
    if !body {
        headers.push(("content-length", size.to_string()));
        let head = answer(StatusCode::OK, &headers, Bytes::new());
        return Ok(overridden(head, set));
    }
    let read = match shape {
        Shape::Whole(chunks) => read_answer(StatusCode::OK, &headers, size, chunks),
        Shape::Part { range, len, body } => {
            headers.push(("content-range", range));
            read_answer(StatusCode::PARTIAL_CONTENT, &headers, len, body)
        }
        Shape::Unsatisfiable => return Err(S3Error::invalid_range(size)),
    };
    Ok(overridden(read, set))
}

#[cfg(test)]
#[path = "owner_reads_tests.rs"]
mod tests;
