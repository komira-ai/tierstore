//! The levels of acknowledgement of a write (`docs/design/ack-levels.md`): `page`, `disk`, `hot`
//! and `cold`, weakest first, and what the S3 front does with them.
//!
//! A `PUT` or `DELETE` of an object may ask for a level with the header `x-tierstore-ack`, and on
//! a node with a local cache a `[[policy]]` may set one for the keys under its prefix
//! (`policy.ack`; without a cache a policy has no effect). A level is a floor: a write is answered
//! at the level it asked for or a stronger one, never a weaker one. A write whose key is under a
//! prefix open to write-behind, on a node whose cache has an outbox, and that asks for `page` or
//! `disk` (or whose policy sets it) goes behind: it is answered once the outbox has it, at the
//! level it asked for (`server::ops::behind`). On a node with an outbox, a `PUT` or `DELETE` of
//! an object at `hot` or `cold`, or at no level, is a barrier: it is sent upstream only once the
//! records of its order group, and of its key, written behind before it have passed
//! (`server::outbox::node::barrier`). No prefix is open while `writers = "node"` is
//! refused at load, so in this release every write the front takes reaches the node's upstream
//! before it is answered, as before, and the level a write reaches is the node's own: `cold` on a
//! cache node whose `local_cache.upstream_level` says its upstream is the final store, and `hot`
//! on every other node. A `page`, `disk` or `hot` ask is answered at that level.
//!
//! Before the body is read, a header whose value is not a level (or that is given twice) is 400
//! `InvalidArgument`, and a level above the node's own is 501 `NotImplemented`, naming both
//! levels; nothing is stored. The answer to a write that asked for a level, or whose key a policy
//! with `ack` holds on a node with a local cache, names the level it reached in
//! `x-tierstore-ack`; a write with neither is answered exactly as before, without the header. The
//! header is read on no other method.

#[path = "config_ack.rs"]
pub(in crate::server) mod config_ack;

use std::sync::Arc;

use hyper::Method;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::http::request::Parts;
use serde::Deserialize;

use crate::outbox_copier::Group;
use crate::server::ServerConfig;
use crate::server::local_cache::{CacheConfig, LocalCache};
use crate::server::outbox::format::Level;
use crate::server::outbox::node::{Behind, Outbox};
use crate::server::reply::{Answer, S3Error};
use crate::server::request::Target;

/// The header that asks for a level, and that names the level a write reached.
pub(in crate::server) const HEADER: &str = "x-tierstore-ack";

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
    pub(in crate::server) fn named(name: &str) -> Option<Self> {
        [Self::Page, Self::Disk, Self::Hot, Self::Cold]
            .into_iter()
            .find(|level| level.as_str() == name)
    }
}

impl From<Level> for AckLevel {
    /// The level of a write behind.
    fn from(level: Level) -> Self {
        match level {
            Level::Page => Self::Page,
            Level::Disk => Self::Disk,
        }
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
fn level_of(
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

/// What `dispatch` answers to the request `parts` of `target` on a server with the settings
/// `config`, naming in its header the level a write reached (`level_of`); a request whose level
/// is refused is answered with the refusal, and `dispatch` is not called, so no body is read.
/// `dispatch` is told where a `PUT` or `DELETE` of an object goes ([`Route`]). On a node with an
/// outbox, each such write that is answered 2xx counts in `tierstore_outbox_acks_total` under
/// the level its answer names, or the level the node's writes reach when it names none.
///
/// # Errors
/// The refusal of `level_of`, or the error `dispatch` answers with.
pub(in crate::server) async fn answered<F>(
    config: &ServerConfig,
    parts: &Parts,
    target: Target,
    dispatch: impl FnOnce(Target, Route) -> F,
) -> Result<Answer, S3Error>
where
    F: Future<Output = Result<Answer, S3Error>>,
{
    let level = level_of(config, parts, &target)?;
    let writes = matches!(parts.method, Method::PUT | Method::DELETE);
    let acks = counting(config).filter(|_| is_object_write(parts, &target));
    let route = match &target {
        Target::Object(key) if writes => {
            let asked = asked(&parts.headers)?;
            route_of(config, key, asked)
        }
        _ => Route::default(),
    };
    let answer = stamped(dispatch(target, route).await?, level);
    if let Some((outbox, reached)) = acks
        && answer.status().is_success()
    {
        let named = answer
            .headers()
            .get(HEADER)
            .and_then(|name| name.to_str().ok());
        outbox.acked(named.and_then(AckLevel::named).unwrap_or(reached));
    }
    Ok(answer)
}

/// The outbox of the node, if its cache has one, and the level the node's writes reach: what a
/// `PUT` or `DELETE` answered with no level named is counted at.
pub(in crate::server) fn counting(config: &ServerConfig) -> Option<(Arc<Outbox>, AckLevel)> {
    let cache = config.cache.as_ref()?;
    let outbox = cache.outbox()?;
    Some((Arc::clone(outbox), cache.config().upstream_level))
}

/// Whether the request `parts` of `target` is a `PUT` or `DELETE` of an object that writes it
/// whole: not a part of an upload (nor the abort of one), which writes the key only when the
/// upload is completed.
fn is_object_write(parts: &Parts, target: &Target) -> bool {
    let names = parts.uri.query().unwrap_or_default().split('&');
    let mut names = names.map(|pair| pair.split_once('=').map_or(pair, |(name, _)| name));
    let multipart = names.any(|name| matches!(name, "partNumber" | "uploadId" | "uploads"));
    let writes = matches!(parts.method, Method::PUT | Method::DELETE);
    writes && matches!(target, Target::Object(_)) && !multipart
}

/// Where a `PUT` or `DELETE` of an object goes: behind, or through after the barrier of its order
/// group; neither for every other request, and for a write on a node with no outbox.
#[derive(Default)]
pub(in crate::server) struct Route {
    /// The outbox and the place in it, for a write that may go behind.
    pub(in crate::server) behind: Option<WriteBehind>,
    /// The barrier, for a write at `hot` or `cold`, or at no level.
    pub(in crate::server) barrier: Option<Barrier>,
}

/// A write that is a barrier (`docs/design/ack-levels.md` 5.2): it is sent upstream only once
/// the records of its order group, and of its key, committed before it arrived have passed.
pub(in crate::server) struct Barrier {
    /// The node's outbox.
    pub(in crate::server) outbox: Arc<Outbox>,
    /// The order group of the write's key.
    pub(in crate::server) group: Group,
}

/// The barrier of a write of `key` that asked for `asked` (or none) on a server with the
/// settings `config`: on a node whose cache holds its lock and has an outbox, a write whose
/// level, asked or set by the key's policy, is `hot`, `cold` or none. A write that asked for `page` or `disk` names
/// nothing, and is no barrier wherever it goes.
fn barrier_of(config: &ServerConfig, key: &str, asked: Option<AckLevel>) -> Option<Barrier> {
    let cache = config.cache.as_ref()?;
    let level = asked.or_else(|| set_for(cache.config(), key));
    if level.is_some_and(|level| level < AckLevel::Hot) {
        return None;
    }
    // Only the process that holds the cache lock orders the outbox's records: one that handed the
    // lock over keeps its stopped outbox, whose records it no longer copies.
    let outbox = cache.owned_outbox()?;
    Some(Barrier {
        outbox: Arc::clone(outbox),
        group: outbox.group_of(key),
    })
}

/// A write that may go behind: the outbox, and where in it.
pub(in crate::server) struct WriteBehind {
    /// The node's outbox.
    pub(in crate::server) outbox: Arc<Outbox>,
    /// The level and the order group of the write.
    pub(in crate::server) behind: Behind,
}

/// Where a write of `key` that asked for `asked` (or none) goes on a server with the settings
/// `config`: behind ([`behind_of`]), or through after its barrier ([`barrier_of`]). A write at
/// `page` or `disk` that may not go behind for want of the node's claim on its key's claimable
/// prefix (`docs/design/write-behind-ownership.md` 4.2) goes through as a write at `hot` does,
/// after its barrier, and is answered at the level the node's writes reach.
pub(in crate::server) fn route_of(
    config: &ServerConfig,
    key: &str,
    asked: Option<AckLevel>,
) -> Route {
    match behind_of(config, key, asked) {
        Goes::Behind(write) => Route {
            behind: Some(write),
            barrier: None,
        },
        Goes::Unclaimed => Route {
            behind: None,
            barrier: barrier_of(config, key, Some(AckLevel::Hot)),
        },
        Goes::Through => Route {
            behind: None,
            barrier: barrier_of(config, key, asked),
        },
    }
}

/// Where [`behind_of`] sends a write.
enum Goes {
    /// Behind, there.
    Behind(WriteBehind),
    /// Through, as a write at `hot`: the node holds no live claim on the key's claimable prefix,
    /// or the key has none.
    Unclaimed,
    /// Through, at the level asked.
    Through,
}

/// Where a write of `key` that asked for `asked` (or none) goes behind on a server with the
/// settings `config`: on a node whose cache owns an outbox that takes writes (it holds the cache
/// lock), under a prefix open to write-behind, at `page` or `disk`, asked or set by the key's
/// policy, and, under a prefix with claim segments, while the node holds a live claim on the key's
/// claimable prefix. [`Goes::Through`] for a write that goes through, or that the front refuses
/// because another process owns the outbox (`LocalCache::unowned_open`). A write at `page` or
/// `disk` of a key under no open prefix goes through, and the outbox counts it
/// (`Outbox::not_open`); one under a prefix with claim segments the node holds no claim for goes
/// through as a write at `hot`, and the outbox counts it (`Outbox::unclaimed`).
fn behind_of(config: &ServerConfig, key: &str, asked: Option<AckLevel>) -> Goes {
    let Some(cache) = config.cache.as_ref() else {
        return Goes::Through;
    };
    let level = match asked.or_else(|| set_for(cache.config(), key)) {
        Some(AckLevel::Page) => Level::Page,
        Some(AckLevel::Disk) => Level::Disk,
        Some(AckLevel::Hot | AckLevel::Cold) | None => return Goes::Through,
    };
    let Some(outbox) = cache.owned_outbox() else {
        return Goes::Through;
    };
    let Some(open) = outbox.open_for(key).cloned() else {
        // The write asked for `page` or `disk` and is written through: no prefix is open to it.
        outbox.not_open();
        return Goes::Through;
    };
    if outbox.gate_for(key).is_none() {
        outbox.unclaimed();
        return Goes::Unclaimed;
    }
    Goes::Behind(WriteBehind {
        outbox: Arc::clone(outbox),
        behind: Behind { level, open },
    })
}

/// The name of a level of the outbox, as the header spells it.
pub(in crate::server) fn level_name(level: Level) -> &'static str {
    AckLevel::from(level).as_str()
}

/// `answer`, naming `level` in its header if there is one and the answer does not name one
/// already (a write that went behind names its own).
fn stamped(mut answer: Answer, level: Option<AckLevel>) -> Answer {
    if answer.headers().contains_key(HEADER) {
        return answer;
    }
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
