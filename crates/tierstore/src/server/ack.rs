//! The levels of acknowledgement of a write (`docs/design/ack-levels.md`): `page`, `disk`, `hot`
//! and `cold`, weakest first, and what the S3 front does with them.
//!
//! A `PUT` or `DELETE` of an object may ask for a level with the header `x-tierstore-ack`, and on
//! a node with a local cache a `[[policy]]` may set one for the keys under its prefix
//! (`policy.ack`; without a cache a policy has no effect). A level is a floor: a write is answered
//! at the level it asked for or a stronger one, never a weaker one. This release writes nothing
//! behind: every write the front takes reaches the node's upstream before it is answered, as
//! before, so the level a write reaches is the node's own: `cold` on a build node whose
//! `local_cache.upstream_level` says its upstream is the final store, and `hot` on every other
//! node. A `page`, `disk` or `hot` ask is answered at that level.
//!
//! Before the body is read, a header whose value is not a level (or that is given twice) is 400
//! `InvalidArgument`, and a level above the node's own is 501 `NotImplemented`, naming both
//! levels; nothing is stored. The answer to a write that asked for a level, or whose key a policy
//! with `ack` holds on a node with a local cache, names the level it reached in
//! `x-tierstore-ack`; a write with neither is answered exactly as before, without the header. The
//! header is read on no other method.

#[path = "config_ack.rs"]
pub(super) mod config_ack;

use hyper::Method;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::http::request::Parts;
use serde::Deserialize;

use super::ServerConfig;
use super::local_cache::{CacheConfig, LocalCache};
use super::reply::{Answer, S3Error};
use super::request::Target;

/// The header that asks for a level, and that names the level a write reached.
const HEADER: &str = "x-tierstore-ack";

/// The refusal of a value of the header that is not a level.
const NOT_A_LEVEL: &str = "x-tierstore-ack must be one of page, disk, hot and cold, given once";

/// A level of acknowledgement, weakest first: a level orders above every level it is stronger
/// than.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum AckLevel {
    /// The write is in the node's own disk file, in the page cache, not yet synced.
    Page,
    /// The node's disk file that holds the write has been synced.
    Disk,
    /// The node's upstream acknowledged the write: a storage node's hot tier, or an upstream
    /// that is not known to be the final store.
    Hot,
    /// The cold tier, the final store, has the write.
    Cold,
}

impl AckLevel {
    /// The name of the level, as the file and the header spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Disk => "disk",
            Self::Hot => "hot",
            Self::Cold => "cold",
        }
    }

    /// The level whose name is `name`, if one is.
    fn named(name: &str) -> Option<Self> {
        [Self::Page, Self::Disk, Self::Hot, Self::Cold]
            .into_iter()
            .find(|level| level.as_str() == name)
    }
}

/// The level the request asks for in its header, if it has the header.
fn asked(headers: &HeaderMap) -> Result<Option<AckLevel>, S3Error> {
    let mut values = headers.get_all(HEADER).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    let level = first.to_str().ok().and_then(AckLevel::named);
    match (level, values.next()) {
        (Some(level), None) => Ok(Some(level)),
        _ => Err(S3Error::invalid(NOT_A_LEVEL)),
    }
}

/// The level the policy that holds `key` sets: the longest prefix that holds it decides.
fn set_for(config: &CacheConfig, key: &str) -> Option<AckLevel> {
    let holding = config
        .acks
        .iter()
        .filter(|(prefix, _)| key.starts_with(prefix.as_str()));
    holding
        .max_by_key(|(prefix, _)| prefix.len())
        .and_then(|(_, level)| *level)
}

/// The level to name in the answer to the request `parts` of `target` on a server with the
/// settings `config` (whose local cache, if it has one, sets the level its writes reach; without
/// one they reach `hot`): none for a request that is not a `PUT` or `DELETE` of an object, or one
/// that neither asks for a level nor falls under a policy that sets one.
///
/// # Errors
/// 400 `InvalidArgument` for a header that is not a level or is given twice; 501 `NotImplemented`
/// for a level above the one the node's writes reach.
pub(super) fn level_of(
    config: &ServerConfig,
    parts: &Parts,
    target: &Target,
) -> Result<Option<AckLevel>, S3Error> {
    let Target::Object(key) = target else {
        return Ok(None);
    };
    if !matches!(parts.method, Method::PUT | Method::DELETE) {
        return Ok(None);
    }
    let asked = asked(&parts.headers)?;
    let (reached, set) = match config.cache.as_ref().map(LocalCache::config) {
        Some(config) => (config.upstream_level, set_for(config, key)),
        None => (AckLevel::Hot, None),
    };
    if let Some(level) = asked.filter(|level| *level > reached) {
        let why = format!(
            "x-tierstore-ack: {} is more than this node confirms; its writes are answered at {}",
            level.as_str(),
            reached.as_str()
        );
        return Err(S3Error::unsupported(why));
    }
    Ok((asked.is_some() || set.is_some()).then_some(reached))
}

/// What `answer` answers, naming `level` in its header if there is one.
pub(super) async fn answered(
    level: Option<AckLevel>,
    answer: impl Future<Output = Result<Answer, S3Error>>,
) -> Result<Answer, S3Error> {
    answer.await.map(|answer| stamped(answer, level))
}

/// `answer`, naming `level` in its header if there is one.
fn stamped(mut answer: Answer, level: Option<AckLevel>) -> Answer {
    if let Some(level) = level {
        let value = HeaderValue::from_static(level.as_str());
        answer
            .headers_mut()
            .insert(HeaderName::from_static(HEADER), value);
    }
    answer
}

#[cfg(test)]
#[path = "ack_tests.rs"]
mod tests;
