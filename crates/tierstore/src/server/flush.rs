//! The flush call of a node with an outbox (`docs/design/ack-levels.md` 5.3; slice 9 of section
//! 16): a barrier with no object of its own.
//!
//! `POST /_tierstore/v1/flush`, on the S3 listener, signed as any request, to a path outside every
//! bucket (a bucket's own keys are never read as this path), with a JSON body:
//! `{"group": "<name>"}` (the order group a policy names with `order`), `{"prefix": "<prefix>"}`
//! (the order group of the policy that holds the keys under the prefix), or `{}` (every record),
//! and, optionally,
//! `"level"` (a level of `x-tierstore-ack`; left out, `hot`) and `"deadline_ms"` (left out, the
//! outbox's `barrier_wait`, which is also the most it may be). A field the call does not know is
//! ignored, so a later field is additive.
//!
//! The call takes the number of the last record committed when it arrives, and is answered
//! `200 {"level": "<level>", "through": n}` once every record it covers numbered up to `n` has
//! passed: the upstream has it, or it needs no copy. `level` is the level the node's upstream
//! counts as (`hot`, or `cold` on a node whose `local_cache.upstream_level` is `"cold"`): a level
//! is a floor, so a flush that asks for `page`, `disk` or `hot` is answered at it. Records
//! committed after its arrival do not hold it. When its deadline passes first, or at once while a
//! record it covers is kept for the operator, it is answered `503`, with `retry-after`, and the
//! JSON `{"level", "through", "waiting": <records not passed>, "kept_records": <how many of them
//! are kept>, "kept": ["<key>", ...], "message"}` (the keys of the first [`KEPT_NAMED`] kept
//! records); the copier keeps trying. A flush covers the records of this node's outbox: an
//! application flushes on the node it writes behind on.
//!
//! The other answers: `400` for a body that is not the shape, a group no policy names, a prefix no
//! policy holds, `group` and `prefix` together, a level that is not one of the four, or a
//! `deadline_ms` above the outbox's `barrier_wait` (it names both); `501` for a level above the
//! one the node's writes reach; `403` for a key other than the full key (a
//! read-only, scoped or presigning key: the answer names keys of the bucket);
//! `503 SlowDown` for a node whose outbox is not open because its cache does not hold the lock of
//! its directory (the process that holds it has the records). A node without `[local_cache.outbox]`
//! has no record to wait for: it answers `200` with `through` 0. A server that does not know the
//! path (a release before this one) answers a signed `POST` to it `404 NoSuchBucket`.

use std::time::Duration;

use bytes::Bytes;
use hyper::body::Body;
use hyper::http::request::Parts;
use hyper::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;

use crate::outbox_copier::Scope;
use crate::server::Server;
use crate::server::auth::{Refusal, Signed};
use crate::server::keys::Role;
use crate::server::ops::ack::AckLevel;
use crate::server::outbox::node::barrier::{GaveUp, KEPT_NAMED};
use crate::server::reply::{Answer, S3Error, answer};
use crate::server::request::{BoxError, Check, Reader};

/// The path of the call.
const FLUSH: &str = "/_tierstore/v1/flush";

/// The most bytes of the body of a call: a group name and a prefix of the longest key S3 takes,
/// escaped at worst, with room for the other fields.
const BODY_LIMIT: usize = 16 * 1024;

/// The refusal of a key that may not flush.
const NOT_FULL: Refusal = Refusal {
    code: "AccessDenied",
    message: "Access Denied: only the full key may flush: the answer names keys of the bucket.",
};

/// The shape of the body, as a refusal says it.
const SHAPE: &str = "The body must be a JSON object with, optionally, \"group\" or \"prefix\" (a \
                     string, not both), \"level\" (a string) and \"deadline_ms\" (a number).";

/// Whether a request is a `POST` to the path of the call.
pub(in crate::server) fn asked(method: &Method, path: &str) -> bool {
    method == Method::POST && path == FLUSH
}

/// The body of a call. A field that is not here is ignored.
#[derive(Deserialize)]
struct Flush {
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    deadline_ms: Option<u64>,
}

/// A JSON answer.
fn json_answer(status: StatusCode, body: &serde_json::Value, retry: bool) -> Answer {
    let mut headers = vec![("content-type", "application/json".to_owned())];
    if retry {
        headers.push(("retry-after", "1".to_owned()));
    }
    answer(status, &headers, Bytes::from(body.to_string()))
}

/// The `503` of a flush that gave up, at `level`, after waiting at most `wait`.
fn gave_up(level: AckLevel, gave: &GaveUp, wait: Duration) -> Answer {
    let kept: Vec<&str> = gave.waits.kept.iter().map(|k| k.key.as_str()).collect();
    let body = json!({
        "level": level.as_str(),
        "through": gave.through.0,
        "waiting": gave.waits.unpassed,
        "kept_records": kept.len(),
        "kept": kept.iter().take(KEPT_NAMED).collect::<Vec<_>>(),
        "message": gave.text("the flush", wait),
    });
    json_answer(StatusCode::SERVICE_UNAVAILABLE, &body, true)
}

impl Server {
    /// Does the call of a signed request: see the module. The body is read here, whole, up to
    /// [`BODY_LIMIT`], and checked against the hash the signature covers.
    pub(in crate::server) async fn flush<B>(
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
        if !matches!(signed.role, Role::Full) {
            return Err(S3Error::from(NOT_FULL));
        }
        let check = Check::new(&signed.payload, &parts.headers, false)?;
        let config = &self.config;
        let limit = config.max_request_bytes.min(BODY_LIMIT);
        let reader = Reader::new(body, limit, config.body_idle_timeout);
        let (bytes, _held) = self.whole_body(reader, check).await?;
        let request: Flush =
            serde_json::from_slice(&bytes).map_err(|_| S3Error::invalid_request(SHAPE))?;
        let cache = config.cache.as_ref();
        let reached = cache.map_or(AckLevel::Hot, |cache| cache.config().upstream_level);
        let asked = match request.level.as_deref() {
            None => AckLevel::Hot,
            Some(name) => AckLevel::named(name)
                .ok_or_else(|| S3Error::invalid("level must be one of page, disk, hot and cold"))?,
        };
        if asked > reached {
            let why = format!(
                "a flush to {} is more than this node confirms; its writes are answered at {}",
                asked.as_str(),
                reached.as_str()
            );
            return Err(S3Error::unsupported(why));
        }
        // An outbox this process handed over with the cache lock is not open to a flush either.
        let Some(outbox) = cache.and_then(|cache| cache.owned_outbox()) else {
            if cache.is_some_and(|cache| cache.config().outbox.is_some()) {
                let text = "This tierstore does not hold the lock of its cache directory now, so \
                            its outbox is not open; retry after a moment.";
                let busy = S3Error::new(StatusCode::SERVICE_UNAVAILABLE, "SlowDown", text);
                return Err(busy.with("retry-after", "1"));
            }
            let body = json!({"level": reached.as_str(), "through": 0});
            return Ok(json_answer(StatusCode::OK, &body, false));
        };
        let scope = match (request.group, request.prefix) {
            (Some(_), Some(_)) => {
                return Err(S3Error::invalid("give \"group\" or \"prefix\", not both"));
            }
            (Some(name), None) => Scope::Group(outbox.named_group(&name).ok_or_else(|| {
                S3Error::invalid(format!("no [[policy]] names the order group {name:?}"))
            })?),
            (None, Some(prefix)) => Scope::Group(outbox.group_under(&prefix).ok_or_else(|| {
                S3Error::invalid(format!("no [[policy]] holds the keys under {prefix:?}"))
            })?),
            (None, None) => Scope::All,
        };
        let wait = deadline(request.deadline_ms, outbox.barrier_wait())?;
        let upto = outbox.arrived();
        match outbox.barrier(&scope, None, upto, wait).await {
            Ok(through) => {
                let body = json!({"level": reached.as_str(), "through": through.0});
                Ok(json_answer(StatusCode::OK, &body, false))
            }
            Err(gave) => Ok(gave_up(reached, &gave, wait)),
        }
    }
}

/// How long a flush that asks for `deadline_ms` waits: `most`, the outbox's `barrier_wait`, when
/// it asks for none, and what it asks for up to `most`. A larger one is refused, so a caller holds
/// a connection of the front no longer than a barrier may wait.
fn deadline(asked: Option<u64>, most: Duration) -> Result<Duration, S3Error> {
    let Some(ms) = asked else {
        return Ok(most);
    };
    let wait = Duration::from_millis(ms);
    if wait > most {
        return Err(S3Error::invalid(format!(
            "deadline_ms {ms} is more than this node waits: a flush waits at most the outbox's \
             barrier_wait, {} ms",
            most.as_millis()
        )));
    }
    Ok(wait)
}

#[cfg(test)]
#[path = "flush_tests.rs"]
mod tests;
