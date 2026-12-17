//! The asking side of the peer channel (`docs/design/write-behind-ownership.md` 9): a read that
//! missed asks the claimants of its key's claimable prefix, all at once, and decides by rank.
//!
//! Each claimant is asked over a connection of its own, a `GET` or a `HEAD` of
//! `/_tierstore/v1/peer/<key>` signed with the peer key, with the client's `Range` on a `GET`.
//! The asks share one deadline, the outbox's `sleeper` for `peer_read_wait`, begun before the
//! claim object of the prefix is read (`Server::read_claimants`), which a test releases by hand. The claimants are ranked, the current claimant first and then the earlier ones in the
//! order of the claim object, and decide as follows:
//!
//! - a record or a delete at rank `r` decides as soon as every rank below `r` has answered that
//!   it has nothing, or failed;
//! - at the deadline the best-ranked record or delete that has come decides; a rank that has not
//!   answered then counts as failed;
//! - with no record and no delete, the verdict is [`Verdict::Nothing`] when every claimant
//!   answered that it has nothing, and [`Verdict::Unreachable`] when one failed or did not
//!   answer.
//!
//! The answers that are not chosen are dropped, and with them their connections: the task that
//! drives a connection ends with the guard it is held by ([`Link`]). A chosen record keeps its
//! connection until its body ends or is dropped, and the body is passed on as it arrives.

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use http_body_util::{BodyExt as _, Full};
use hyper::http::response::Parts;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

use super::{ANSWER, PATH, REGION};
use crate::server::auth::{Signer, UNRESERVED, encode};
use crate::server::ops::ack::HEADER;
use crate::server::outbox::node::Outbox;
use crate::server::time::parse_http_date;
use crate::{Error, ReadBody};

/// The hash of an empty body, which a request with none claims as its payload.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// What is asked of the claimants.
pub(crate) struct Question<'a> {
    /// The key.
    pub(crate) key: &'a str,
    /// Whether the client sent a `HEAD`: the claimants are asked with one, and no body comes.
    pub(crate) head: bool,
    /// The client's `Range` header, passed on to a `GET`.
    pub(crate) range: Option<&'a str>,
}

/// How much of a record a claimant answered.
pub(crate) enum Shape {
    /// All of it (`200`): the body is the object's bytes, or none for a `HEAD`.
    Whole(ReadBody),
    /// The part the `Range` asked for (`206`): the `content-range` text, the bytes of the part
    /// and the body.
    Part {
        /// The `content-range` header as the claimant gave it.
        range: String,
        /// The bytes of the part (its `content-length`).
        len: u64,
        /// The bytes, as they arrive.
        body: ReadBody,
    },
    /// The `Range` starts past the end of the record (`416`).
    Unsatisfiable,
}

/// A live record a claimant has: what the front answers a record with, and its body.
pub(crate) struct Record {
    /// The content tag, the SHA-256 of the body in hex, unquoted.
    pub(crate) tag: String,
    /// The time the record was committed, in milliseconds (whole seconds).
    pub(crate) modified: u64,
    /// The level of the record, `x-tierstore-ack`.
    pub(crate) ack: String,
    /// The size of the object.
    pub(crate) size: u64,
    /// How much of it the claimant answered.
    pub(crate) shape: Shape,
}

/// What the claimants came to, once the read decided.
pub(crate) enum Verdict {
    /// A claimant has a record of the key.
    Record(Record),
    /// A claimant has a delete of the key not yet copied.
    Tombstone,
    /// Every claimant answered that it has nothing.
    Nothing,
    /// None had the key, and one failed or did not answer in time.
    Unreachable,
}

/// What one claimant answered.
enum Answered {
    Record(Box<Record>),
    Tombstone,
    Nothing,
}

/// What the ask of one rank has come to.
enum Slot {
    /// Not answered yet.
    Waiting,
    /// The ask failed.
    Failed,
    /// Answered that it has nothing.
    Nothing,
    /// A record or a delete, until the verdict takes it.
    Decided(Option<Verdict>),
}

/// The task that drives a connection, which ends when this is dropped: an ask that is cut, or an
/// answer that is not chosen, closes its connection.
struct Link(JoinHandle<()>);

impl Drop for Link {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The verdict the slots decide, if they do: the first rank that has a record or a delete, once
/// every rank before it has answered or failed; and, once no rank waits (or, at the deadline,
/// `timed_out`), what none having one comes to. `None` while a rank before the first record waits.
fn decide(slots: &mut [Slot], timed_out: bool) -> Option<Verdict> {
    let mut failed = false;
    for slot in slots.iter_mut() {
        match slot {
            Slot::Waiting if !timed_out => return None,
            Slot::Waiting | Slot::Failed => failed = true,
            Slot::Nothing => {}
            Slot::Decided(verdict) => return verdict.take(),
        }
    }
    Some(if failed {
        Verdict::Unreachable
    } else {
        Verdict::Nothing
    })
}

/// The bytes of the object, from the `content-range` text `bytes <first>-<last>/<size>` or
/// `bytes */<size>`.
fn total_of(range: &str) -> Option<u64> {
    range.rsplit_once('/')?.1.parse().ok()
}

/// The record the answer `parts` is, with `body` that holds the connection `keep` for as long as
/// it is read, or none if the headers do not say one.
fn record_of(
    parts: &Parts,
    body: hyper::body::Incoming,
    keep: impl Send + 'static,
) -> Option<Record> {
    let text = |name: &str| parts.headers.get(name)?.to_str().ok();
    let tag = text("etag")?.trim_matches('"').to_owned();
    let modified = parse_http_date(text("last-modified")?)?;
    let ack = text(HEADER)?.to_owned();
    let len: u64 = text("content-length")?.parse().ok()?;
    let range = text("content-range");
    let chunks: ReadBody = body
        .into_data_stream()
        .map(move |chunk| {
            let _held = &keep;
            chunk.map_err(|why| Error::Other(format!("the peer's body: {why}")))
        })
        .boxed();
    let (size, shape) = match parts.status {
        StatusCode::OK => (len, Shape::Whole(chunks)),
        StatusCode::PARTIAL_CONTENT => {
            let range = range?;
            let part = Shape::Part {
                range: range.to_owned(),
                len,
                body: chunks,
            };
            (total_of(range)?, part)
        }
        _ => (total_of(range?)?, Shape::Unsatisfiable),
    };
    Some(Record {
        tag,
        modified,
        ack,
        size,
        shape,
    })
}

/// What the answer `parts` says, if it is one a claimant gives: a record (`200`, `206`, `416`), a
/// delete or nothing (`404` with the header [`ANSWER`]).
fn interpret(
    parts: &Parts,
    body: hyper::body::Incoming,
    keep: impl Send + 'static,
) -> Result<Answered, String> {
    match parts.status {
        StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {
            record_of(parts, body, keep)
                .map(|record| Answered::Record(Box::new(record)))
                .ok_or_else(|| format!("its {} answer lacks what a record has", parts.status))
        }
        StatusCode::NOT_FOUND => match parts.headers.get(ANSWER).map(|word| word.as_bytes()) {
            Some(b"tombstone") => Ok(Answered::Tombstone),
            Some(b"none") => Ok(Answered::Nothing),
            _ => Err("its 404 does not say whether it has a delete".to_owned()),
        },
        other => Err(format!("it answered {other}")),
    }
}

/// Asks `target` (`host:port`) for the key of `question`, signed with `key` at `now`.
async fn ask_one(
    target: &str,
    key: (&str, &str),
    now: u64,
    question: &Question<'_>,
) -> Result<Answered, String> {
    let signer = Signer {
        host: target,
        region: REGION,
        key,
    };
    let uri = format!("{PATH}{}", encode(question.key, UNRESERVED));
    let method = if question.head { "HEAD" } else { "GET" };
    let range: Vec<(&str, &str)> = question
        .range
        .map(|text| ("range", text))
        .into_iter()
        .collect();
    let request: Request<Full<Bytes>> = signer
        .request(now, (method, uri.as_str()), &range, EMPTY_SHA256, b"")
        .map_err(|why| why.to_string())?;
    let stream = TcpStream::connect(target)
        .await
        .map_err(|why| format!("connecting: {why}"))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|why| format!("the handshake: {why}"))?;
    // How the connection ended is what the answer said: a failure shows in it.
    let link = Link(tokio::spawn(async move {
        let _ = connection.await;
    }));
    let response = sender
        .send_request(request)
        .await
        .map_err(|why| format!("the call: {why}"))?;
    let (parts, body) = response.into_parts();
    interpret(&parts, body, (sender, link))
}

/// Asks every claimant of `targets` (`host:port`, best first) for the key of `question`, signed
/// with `key`, and gives the verdict of the module's rules by `deadline`, the outbox's sleeper
/// for the channel's `read_wait`. With no target the verdict is [`Verdict::Nothing`].
pub(crate) async fn ask(
    outbox: &Outbox,
    key: (&str, &str),
    question: &Question<'_>,
    targets: &[String],
    deadline: &mut (impl Future<Output = ()> + Unpin),
) -> Verdict {
    let now = outbox.clock().now();
    let mut asks: FuturesUnordered<_> = targets
        .iter()
        .enumerate()
        .map(|(rank, target)| async move { (rank, ask_one(target, key, now, question).await) })
        .collect();
    let mut slots: Vec<Slot> = targets.iter().map(|_| Slot::Waiting).collect();
    loop {
        if let Some(verdict) = decide(&mut slots, false) {
            return verdict;
        }
        tokio::select! {
            Some((rank, answered)) = asks.next() => {
                slots[rank] = match answered {
                    Ok(Answered::Record(record)) => Slot::Decided(Some(Verdict::Record(*record))),
                    Ok(Answered::Tombstone) => Slot::Decided(Some(Verdict::Tombstone)),
                    Ok(Answered::Nothing) => Slot::Nothing,
                    Err(why) => {
                        tracing::debug!("tierstore: peer: asking {}: {why}", targets[rank]);
                        Slot::Failed
                    }
                };
            }
            () = &mut *deadline => {
                return decide(&mut slots, true).unwrap_or(Verdict::Unreachable);
            }
        }
    }
}

#[cfg(test)]
#[path = "ask_tests.rs"]
mod tests;
