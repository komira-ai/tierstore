//! The claim calls of a node (`docs/design/write-behind-ownership.md` 4.2 and 4.4; slice C1):
//! the operator, or the system that places writers, claims a claimable prefix for the node, renews
//! the claim before its deadline, and releases it. `tierstore outbox claim`, `renew` and `release`
//! are these calls made by the verb of that name on the node's own front.
//!
//! Each is signed as any request, goes to a path outside every bucket on the S3 listener, and is
//! answered only to the full key (`403 AccessDenied` to another), as the outbox's calls are
//! (`outbox_calls`). A node whose outbox is not open because its cache does not hold the lock of
//! its directory answers `503 SlowDown`, with `retry-after`. A field of a body the call does not
//! know is ignored.
//!
//! - `POST /_tierstore/v1/claim` with `{"prefix": p, "generation": g, "valid_for_ms": ms}`, `g` a
//!   number at least 1 or `"next"`: the node claims `p` (see `outbox::claims`). `200
//!   {"prefix", "generation"}` names the generation granted; `409 ClaimConflict` names the
//!   generation and the node of the stored claim, which is a higher generation or the same one of
//!   another node; `409 ClaimUnreadable` when the claim object does not read (it is left as it
//!   is); `409 EarlierFull` when the claim would make the object list more earlier claimants than
//!   `outbox.earlier_max` (slice C2; it names them).
//! - `POST /_tierstore/v1/claim/renew` with `{"prefix", "generation", "valid_for_ms"}`: moves the
//!   deadline of the live claim the node holds at that generation, with no request to the
//!   upstream: `200 {"prefix", "generation"}`, or `409 NotClaimed` when the node does not hold it
//!   live (a lapsed claim is claimed again).
//! - `POST /_tierstore/v1/claim/release` with `{"prefix", "generation"}`: ends the claim at once, with no
//!   request to the upstream; from its answer no write under `p` is answered at `page` or `disk`
//!   by this node. `200 {"prefix", "generation", "unpassed"}`, `unpassed` the records of this node
//!   under `p` that have not passed: once they have, the node takes itself out of the claim
//!   object's `earlier` (slice C2). A release of a claim the node does not hold is answered the
//!   same; `409 NotClaimed` when it holds `p` at another generation.
//! - `GET /_tierstore/v1/claims/<p>` (`p` percent-encoded): `200 {"prefix", "state",
//!   "generation", "unpassed"}`, `state` one of `held`, `lapsed`, `released` and `none`,
//!   `generation` the one the node holds or held (`null` for `none`). When the node learned that
//!   a higher generation took the claim (a claim refused naming it, a record fenced by it, or
//!   the claim object read at the first copy after the claim lapsed), the answer also has
//!   `"superseded"`, that generation; the claim is then `released`, and a renewal is `409
//!   NotClaimed`.
//!
//! `400 InvalidRequest` for a body that is not the shape, a prefix that is not a claimable prefix
//! of a prefix open on the node (a policy's prefix and exactly its `claim_segments` more segments,
//! each ended by `/`), a generation of 0, a `valid_for_ms` of 0, and a node with no outbox or no
//! `outbox.state_prefix` to keep its claims under. `503 SlowDown` when the upstream fails a read or
//! a write of the claim object, when the object changed under each of the claim's writes, and when
//! the node holds the most claims it keeps.

use std::sync::Arc;

use bytes::Bytes;
use hyper::StatusCode;
use hyper::body::Body;
use hyper::http::request::Parts;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::Server;
use crate::server::auth::Signed;
use crate::server::outbox::claims::{Asked, ClaimError, ClaimState};
use crate::server::outbox::node::Outbox;
use crate::server::reply::{Answer, S3Error, answer};
use crate::server::request::{BoxError, Check, Reader};

/// The path of the claim.
pub(crate) const CLAIM: &str = "/_tierstore/v1/claim";

/// The path of the renewal.
pub(crate) const RENEW: &str = "/_tierstore/v1/claim/renew";

/// The path of the release.
pub(crate) const RELEASE: &str = "/_tierstore/v1/claim/release";

/// The paths of the claims of the node, each followed by a percent-encoded prefix.
pub(crate) const CLAIMS: &str = "/_tierstore/v1/claims/";

/// The most bytes of the body of a call: a prefix of a key of at most 1024 bytes, with room for
/// the other fields.
const BODY_LIMIT: usize = 4096;

/// The shape of the body of a claim or a renewal, as a refusal says it.
const SHAPE: &str = "The body must be a JSON object with \"prefix\", a string, \"generation\", a \
                     number (or \"next\" for a claim), and \"valid_for_ms\", a number (not for a release).";

/// The generation a body names: a number, or `"next"`.
#[derive(Deserialize)]
#[serde(untagged)]
enum Generation {
    /// This one.
    At(u64),
    /// A word: only `"next"` is one.
    Word(String),
}

/// The body of a claim, a renewal or a release. A field that is not here is ignored.
#[derive(Deserialize)]
struct ClaimRequest {
    prefix: String,
    generation: Generation,
    /// Not in a release.
    #[serde(default)]
    valid_for_ms: Option<u64>,
}

/// Which of the calls with a body a request is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Asks {
    /// A claim.
    Claim,
    /// A renewal.
    Renew,
    /// A release.
    Release,
}

/// A JSON answer.
fn json_answer(status: StatusCode, body: &Value) -> Answer {
    let headers = [("content-type", "application/json".to_owned())];
    answer(status, &headers, Bytes::from(body.to_string()))
}

/// The refusal of a call that cannot be made as it was asked.
fn invalid(why: impl Into<String>) -> S3Error {
    S3Error::invalid_request(why)
}

/// The answer to a refused claim call, or a refused `outbox lost`.
pub(super) fn refused(error: ClaimError) -> S3Error {
    let text = error.to_string();
    match error {
        ClaimError::Invalid(_) | ClaimError::LostSelf(_) => invalid(text),
        ClaimError::Conflict { .. } => S3Error::new(StatusCode::CONFLICT, "ClaimConflict", text),
        ClaimError::NotHeld { .. } => S3Error::new(StatusCode::CONFLICT, "NotClaimed", text),
        ClaimError::Unreadable { .. } => {
            S3Error::new(StatusCode::CONFLICT, "ClaimUnreadable", text)
        }
        ClaimError::EarlierFull { .. } => S3Error::new(StatusCode::CONFLICT, "EarlierFull", text),
        ClaimError::Store { .. } | ClaimError::Unsettled(_) | ClaimError::Full => {
            S3Error::new(StatusCode::SERVICE_UNAVAILABLE, "SlowDown", text).with("retry-after", "1")
        }
    }
}

/// The prefix of a `GET` of the claims, from its path: none for another path.
pub(in crate::server) fn claims_prefix(path: &str) -> Option<String> {
    let encoded = path.strip_prefix(CLAIMS)?;
    percent_decode_str(encoded)
        .decode_utf8()
        .ok()
        .map(String::from)
}

/// Checks that `prefix` is a claimable prefix of `outbox`.
fn claimable(outbox: &Outbox, prefix: &str) -> Result<(), S3Error> {
    if outbox.is_claimable(prefix) {
        return Ok(());
    }
    Err(invalid(format!(
        "{prefix:?} is not a claimable prefix on this node: a policy's prefix open to write-behind \
         and exactly its claim_segments more segments, each ended by /"
    )))
}

/// The generation a claim asks for.
fn asked(generation: Generation) -> Result<Asked, S3Error> {
    match generation {
        Generation::At(0) => Err(invalid("the generation must be at least 1")),
        Generation::At(generation) => Ok(Asked::At(generation)),
        Generation::Word(word) if word == "next" => Ok(Asked::Next),
        Generation::Word(_) => Err(invalid(SHAPE)),
    }
}

/// The generation a renewal or a release names: a number, at least 1.
fn named(generation: Generation) -> Result<u64, S3Error> {
    match asked(generation)? {
        Asked::At(generation) => Ok(generation),
        Asked::Next => Err(invalid(
            "\"next\" is only for a claim: a renewal or a release names its generation",
        )),
    }
}

/// The time a claim or a renewal is for: at least a millisecond.
fn valid_for(valid_for_ms: Option<u64>) -> Result<u64, S3Error> {
    match valid_for_ms {
        None => Err(invalid(SHAPE)),
        Some(0) => Err(invalid("valid_for_ms must be at least 1")),
        Some(ms) => Ok(ms),
    }
}

impl Server {
    /// The outbox of the node, to claim on: `400` when the node has none.
    fn outbox_to_claim(&self, signed: &Signed) -> Result<Arc<Outbox>, S3Error> {
        self.outbox_to_call(signed)?
            .ok_or_else(|| invalid("this node has no outbox: it takes no claim"))
    }

    /// The claim, the renewal or the release: the body is read here, whole, up to
    /// [`BODY_LIMIT`], and checked against the hash the signature covers.
    pub(in crate::server) async fn claim_call<B>(
        &self,
        asks: Asks,
        parts: &Parts,
        signed: &Signed,
        body: B,
    ) -> Result<Answer, S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let outbox = self.outbox_to_claim(signed)?;
        let check = Check::new(&signed.payload, &parts.headers, false)?;
        let config = &self.config;
        let limit = config.max_request_bytes.min(BODY_LIMIT);
        let reader = Reader::new(body, limit, config.body_idle_timeout);
        let (bytes, _held) = self.whole_body(reader, check).await?;
        let request: ClaimRequest = serde_json::from_slice(&bytes).map_err(|_| invalid(SHAPE))?;
        let prefix = request.prefix;
        claimable(&outbox, &prefix)?;
        let claims = outbox.claims();
        let body = match asks {
            Asks::Claim => {
                let asked = asked(request.generation)?;
                let valid_for = valid_for(request.valid_for_ms)?;
                let granted = claims.claim(&prefix, asked, valid_for).await;
                let generation = granted.map_err(refused)?;
                json!({"prefix": prefix, "generation": generation})
            }
            Asks::Renew => {
                let generation = named(request.generation)?;
                let valid_for = valid_for(request.valid_for_ms)?;
                claims
                    .renew(&prefix, generation, valid_for)
                    .map_err(refused)?;
                json!({"prefix": prefix, "generation": generation})
            }
            Asks::Release => {
                let generation = named(request.generation)?;
                let unpassed = outbox.release(&prefix, generation).map_err(refused)?;
                json!({"prefix": prefix, "generation": generation, "unpassed": unpassed})
            }
        };
        Ok(json_answer(StatusCode::OK, &body))
    }

    /// What the node knows of the claimable prefix `prefix`, and the records of the node under it
    /// that have not passed.
    pub(in crate::server) fn claims_call(
        &self,
        signed: &Signed,
        prefix: &str,
    ) -> Result<Answer, S3Error> {
        let (state, generation, unpassed, superseded) = match self.outbox_to_call(signed)? {
            Some(outbox) => {
                claimable(&outbox, prefix)?;
                let claims = outbox.claims();
                let (state, generation) = claims.state(prefix);
                let superseded = claims.superseded(prefix);
                (state, generation, outbox.unpassed_under(prefix), superseded)
            }
            None => (ClaimState::None, None, 0, None),
        };
        let mut body = json!({
            "prefix": prefix,
            "state": state.label(),
            "generation": generation,
            "unpassed": unpassed,
        });
        if let Some(higher) = superseded {
            body["superseded"] = json!(higher);
        }
        Ok(json_answer(StatusCode::OK, &body))
    }
}

#[cfg(test)]
#[path = "claim_calls_earlier_tests.rs"]
mod earlier_tests;

#[cfg(test)]
#[path = "claim_calls_tests.rs"]
mod tests;
