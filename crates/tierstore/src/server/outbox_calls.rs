//! The calls of the operator on a node's outbox (`docs/design/ack-levels.md` 5.2, 7.2, 7.4 and 9;
//! slice 8 of section 16), beside the flush call (`flush`): `tierstore outbox list` and
//! `tierstore outbox drop` are these calls made by the verb of that name on the node's own front.
//!
//! Each is signed as any request, goes to a path outside every bucket (a bucket's own keys are
//! never read as these paths) on the S3 listener, and is answered only to the full key (`403`
//! `AccessDenied` to another: the answer names keys of the bucket). A node whose outbox is not
//! open because its cache does not hold the lock of its directory (the process that holds it has
//! the records) answers `503 SlowDown`, with `retry-after`. A field of a body the call does not
//! know is ignored, so a later field is additive.
//!
//! `GET /_tierstore/v1/outbox` lists what the operator may act on:
//! `{"unpassed": n, "kept": [{"seq", "key", "why", "detail"}, ...],
//! "more_kept": n, "lost": [{"seq", "key", "why"}, ...], "more_lost": n}`. `unpassed` is the records
//! not passed, kept ones included. `kept` is the records kept for the operator, in sequence
//! order: `why` is `conflict` (a create-only copy found other bytes upstream), `refused` (the upstream refused the copy for
//! good), `read_back` (the body does not read back, and the record is lost at the next
//! settling) or `fenced` (a `HEAD` showed an object of a higher generation under its key, so the
//! record is never copied or read; `detail` names both generations; it was counted lost when it was
//! fenced), `detail` says it in words. `lost` names the first losses the node has made, with
//! `why` as the lost counter has it (`sync_failed`, `read_back`, `missing_at_start`, `dropped`,
//! `fenced`).
//! Each list is cut at the outbox's `report_keys`, and `more_kept` and `more_lost` count the rest.
//! A node with no outbox lists nothing: `{"unpassed": 0, "kept": [], "more_kept": 0,
//! "lost": [], "more_lost": 0}`.
//!
//! `POST /_tierstore/v1/outbox/drop` with the JSON body `{"seq": n}` drops the record `n`, which
//! the node keeps for the operator: it is never copied, it is counted lost (`dropped`), named in
//! the node's log, its ledger and its report, and the records of its key and the barriers of its
//! group go on; a fenced record is not counted again, and the floor moves past it. It answers `200 {"dropped": {"seq", "key", "why", "detail"}}` (the entry of the
//! list); `404 NoSuchRecord` when no record `n` has not passed, or the node has no outbox;
//! `409 NotKept` when the record has not passed and is not kept: only a kept record is dropped;
//! `400 InvalidRequest` for a body that is not the shape.
//!
//! `POST /_tierstore/v1/outbox/lost` with the JSON body `{"node": id}` takes the node `id`, which
//! is gone for good, out of the `earlier` list of every claim object under this node's
//! `state_prefix` that lists it (`docs/design/write-behind-ownership.md` 4.4; slice C2), so it no
//! longer counts toward `earlier_max`. It answers `200 {"node", "claims", "unreadable"}`, `claims`
//! the objects it changed and `unreadable` those it left as they are because they do not read;
//! `400 InvalidRequest` for a body that is not the shape, an empty id, this node's own id, and a
//! node with no outbox or no `state_prefix`; `503 SlowDown` when the store fails or an object
//! changes under each of its writes (the call is made again: what it took out stays out). The
//! other part of `outbox lost` in `docs/design/ack-levels.md` section 9, the keys of the node's
//! last report that the upstream lacks, is slice 8's.
//!
//! A server that does not know the paths (a
//! release before this one) answers a signed request to them `404 NoSuchBucket`.
//!
//! The claim calls of the node (`claim`, `claim/renew`, `claim/release` and `claims/<prefix>`) are
//! on the same listener, under the same rules: see `claim_calls`. They are not
//! `/_tierstore/v1/release`, the path of a call of earlier releases, which stays a path of no call.

use std::sync::Arc;

use bytes::Bytes;
use hyper::body::Body;
use hyper::http::request::Parts;
use hyper::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use super::flush;
use crate::outbox_copier::{DropError, Kept, KeptRecord};
use crate::server::Server;
use crate::server::auth::{Refusal, Signed};
use crate::server::keys::Role;
use crate::server::outbox::node::{LostRecord, Outbox};
use crate::server::reply::{Answer, S3Error, answer};
use crate::server::request::{BoxError, Check, Reader};
use claim_calls::Asks;

/// The path of the list.
pub(crate) const LIST: &str = "/_tierstore/v1/outbox";

/// The path of the drop.
pub(crate) const DROP: &str = "/_tierstore/v1/outbox/drop";

/// The path of `outbox lost`.
pub(crate) const LOST: &str = "/_tierstore/v1/outbox/lost";

/// The most bytes of the body of a drop: `{"seq": n}` with room for other fields.
const BODY_LIMIT: usize = 1024;

/// The refusal of a key that may not call.
const NOT_FULL: Refusal = Refusal {
    code: "AccessDenied",
    message: "Access Denied: only the full key may call the outbox: the answer names keys of the bucket.",
};

/// The shape of the body of a drop, as a refusal says it.
const SHAPE: &str = "The body must be a JSON object with \"seq\", a number.";

/// A call of the front to a path outside every bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) enum Call {
    /// The flush call (`flush`).
    Flush,
    /// The list of the kept and the lost records.
    List,
    /// The drop of a kept record.
    Drop,
    /// The removal of a node that is gone from the earlier claimants of the claim objects.
    Lost,
    /// A claim, a renewal or a release (`claim_calls`).
    Claims(Asks),
    /// What the node knows of the claim of this claimable prefix (`claim_calls`).
    Claimed(String),
}

impl Call {
    /// The call a request is, by its method and path: none for a request to the host of a bucket
    /// (`unhosted` false), whose paths are keys.
    pub(in crate::server) fn of(parts: &Parts, unhosted: bool) -> Option<Self> {
        let path = parts.uri.path();
        if !unhosted {
            return None;
        }
        if flush::asked(&parts.method, path) {
            return Some(Self::Flush);
        }
        match (&parts.method, path) {
            (&Method::GET, LIST) => Some(Self::List),
            (&Method::POST, DROP) => Some(Self::Drop),
            (&Method::POST, LOST) => Some(Self::Lost),
            (&Method::POST, claim_calls::CLAIM) => Some(Self::Claims(Asks::Claim)),
            (&Method::POST, claim_calls::RENEW) => Some(Self::Claims(Asks::Renew)),
            (&Method::POST, claim_calls::RELEASE) => Some(Self::Claims(Asks::Release)),
            (&Method::GET, _) => claim_calls::claims_prefix(path).map(Self::Claimed),
            _ => None,
        }
    }
}

/// The body of a drop. A field that is not here is ignored.
#[derive(Deserialize)]
struct DropRequest {
    seq: u64,
}

/// The body of `outbox lost`. A field that is not here is ignored.
#[derive(Deserialize)]
struct LostRequest {
    node: String,
}

/// The shape of the body of `outbox lost`, as a refusal says it.
const LOST_SHAPE: &str =
    "The body must be a JSON object with \"node\", a string: the id of the node that is lost.";

/// A JSON answer.
fn json_answer(status: StatusCode, body: &Value) -> Answer {
    let headers = [("content-type", "application/json".to_owned())];
    answer(status, &headers, Bytes::from(body.to_string()))
}

/// How a kept record is named: why it is kept, and the same in words.
fn why_kept(kept: &Kept) -> (&'static str, String) {
    match kept {
        Kept::Conflict => (
            "conflict",
            "a create-only copy found other bytes under its key upstream".to_owned(),
        ),
        Kept::Refused(error) => ("refused", format!("the upstream refused the copy: {error}")),
        Kept::ReadBack(error) => ("read_back", format!("the body does not read back: {error}")),
        Kept::Fenced { generation, higher } => (
            "fenced",
            format!(
                "an object of generation {higher} is upstream, above the record's generation {generation}: it is not copied or read"
            ),
        ),
    }
}

/// The entry of a kept record in an answer.
fn kept_entry(record: &KeptRecord) -> Value {
    let (why, detail) = why_kept(&record.why);
    json!({"seq": record.seq.0, "key": record.key, "why": why, "detail": detail})
}

/// The entry of a lost record in an answer.
fn lost_entry(record: &LostRecord) -> Value {
    json!({"seq": record.seq, "key": record.key, "why": record.why.label()})
}

/// The list of what `outbox` keeps and has lost.
fn listing(outbox: &Outbox) -> Value {
    let keys = outbox.report_keys();
    let view = outbox.view(keys);
    let kept = outbox.kept();
    let more_kept = kept.len().saturating_sub(keys);
    let named: Vec<Value> = kept.iter().take(keys).map(kept_entry).collect();
    let lost: Vec<Value> = view.lost.iter().map(lost_entry).collect();
    json!({
        "unpassed": view.records,
        "kept": named,
        "more_kept": more_kept,
        "lost": lost,
        "more_lost": view.more_lost,
    })
}

/// The `503` of a node whose outbox another process holds.
fn busy() -> S3Error {
    let text = "This tierstore does not hold the lock of its cache directory now, so its outbox \
                is not open; retry after a moment.";
    S3Error::new(StatusCode::SERVICE_UNAVAILABLE, "SlowDown", text).with("retry-after", "1")
}

impl Server {
    /// Does the call of a signed request: see the module and `flush`.
    pub(in crate::server) async fn control<B>(
        &self,
        call: Call,
        parts: &Parts,
        signed: &Signed,
        body: B,
    ) -> Result<Answer, S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        match call {
            Call::Flush => self.flush(parts, signed, body).await,
            Call::List => self.outbox_list(signed),
            Call::Drop => self.outbox_drop(parts, signed, body).await,
            Call::Lost => self.outbox_lost(parts, signed, body).await,
            Call::Claims(asks) => self.claim_call(asks, parts, signed, body).await,
            Call::Claimed(prefix) => self.claims_call(signed, &prefix),
        }
    }

    /// The outbox of the node, to call: none when the node has none; `503` when it has one this
    /// process does not hold.
    pub(in crate::server) fn outbox_to_call(
        &self,
        signed: &Signed,
    ) -> Result<Option<Arc<Outbox>>, S3Error> {
        if !matches!(signed.role, Role::Full) {
            return Err(S3Error::from(NOT_FULL));
        }
        let cache = self.config.cache.as_ref();
        if let Some(outbox) = cache.and_then(|cache| cache.owned_outbox()) {
            return Ok(Some(outbox.clone()));
        }
        let configured = cache.is_some_and(|cache| cache.config().outbox.is_some());
        if configured { Err(busy()) } else { Ok(None) }
    }

    /// The list call.
    fn outbox_list(&self, signed: &Signed) -> Result<Answer, S3Error> {
        let body = match self.outbox_to_call(signed)? {
            Some(outbox) => listing(&outbox),
            None => json!({
                "unpassed": 0,
                "kept": [],
                "more_kept": 0,
                "lost": [],
                "more_lost": 0,
            }),
        };
        Ok(json_answer(StatusCode::OK, &body))
    }

    /// The drop call: the body is read here, whole, up to [`BODY_LIMIT`], and checked against the
    /// hash the signature covers.
    async fn outbox_drop<B>(
        &self,
        parts: &Parts,
        signed: &Signed,
        body: B,
    ) -> Result<Answer, S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let outbox = self.outbox_to_call(signed)?;
        let check = Check::new(&signed.payload, &parts.headers, false)?;
        let config = &self.config;
        let limit = config.max_request_bytes.min(BODY_LIMIT);
        let reader = Reader::new(body, limit, config.body_idle_timeout);
        let (bytes, _held) = self.whole_body(reader, check).await?;
        let request: DropRequest =
            serde_json::from_slice(&bytes).map_err(|_| S3Error::invalid_request(SHAPE))?;
        let seq = request.seq;
        let Some(outbox) = outbox else {
            return Err(S3Error::new(
                StatusCode::NOT_FOUND,
                "NoSuchRecord",
                format!("no record {seq} that has not passed: this node has no outbox"),
            ));
        };
        match outbox.drop_kept(seq) {
            Ok(record) => {
                if matches!(record.why, Kept::Fenced { .. }) {
                    // No step of the copier follows the drop of a fenced record: settle it here,
                    // so the floor moves past it.
                    outbox.settle().await;
                }
                Ok(json_answer(
                    StatusCode::OK,
                    &json!({"dropped": kept_entry(&record)}),
                ))
            }
            Err(DropError::NotHeld) => Err(S3Error::new(
                StatusCode::NOT_FOUND,
                "NoSuchRecord",
                format!("no record {seq} that has not passed"),
            )),
            Err(DropError::NotKept) => Err(S3Error::new(
                StatusCode::CONFLICT,
                "NotKept",
                format!("record {seq} is not kept: only a kept record is dropped"),
            )),
        }
    }
}

impl Server {
    /// `outbox lost`: the body is read here, whole, up to [`BODY_LIMIT`], and checked against the
    /// hash the signature covers. The node named is taken out of `earlier` in every claim object
    /// under this node's `state_prefix` (`outbox::claims::lost`).
    async fn outbox_lost<B>(
        &self,
        parts: &Parts,
        signed: &Signed,
        body: B,
    ) -> Result<Answer, S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let outbox = self.outbox_to_call(signed)?;
        let check = Check::new(&signed.payload, &parts.headers, false)?;
        let config = &self.config;
        let limit = config.max_request_bytes.min(BODY_LIMIT);
        let reader = Reader::new(body, limit, config.body_idle_timeout);
        let (bytes, _held) = self.whole_body(reader, check).await?;
        let request: LostRequest =
            serde_json::from_slice(&bytes).map_err(|_| S3Error::invalid_request(LOST_SHAPE))?;
        let Some(outbox) = outbox else {
            let why = "this node has no outbox: it keeps no claim objects";
            return Err(S3Error::invalid_request(why));
        };
        let done = outbox
            .lost_node(&request.node)
            .await
            .map_err(claim_calls::refused)?;
        let body = json!({
            "node": request.node,
            "claims": done.claims,
            "unreadable": done.unreadable,
        });
        Ok(json_answer(StatusCode::OK, &body))
    }
}

#[path = "claim_calls.rs"]
pub(in crate::server) mod claim_calls;

#[cfg(test)]
#[path = "outbox_calls_testing.rs"]
pub(in crate::server) mod testing;
#[cfg(test)]
#[path = "outbox_calls_tests.rs"]
mod tests;
