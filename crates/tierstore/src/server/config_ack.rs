//! The keys of the configuration file for the levels of acknowledgement of a write (see
//! [`ack`](super) and `docs/design/ack-levels.md`, sections 4.4 and 14): `ack`, `writers`,
//! `order` and `claim_segments` of a `[[policy]]`, `local_cache.upstream_level`, and the table
//! `[local_cache.outbox]`.
//!
//! ```toml
//! [local_cache]
//! upstream_level = "cold"          # the upstream is the final store (left out: "hot")
//!
//! [local_cache.outbox]             # needs write_through = true; no prefix is open to it yet
//! path         = "/var/lib/tierstore-outbox"
//! budget       = "20GiB"
//! barrier_wait = "30s"             # the most a write at hot waits for its group (left out: 30s)
//! high_water   = 80                # percent of the budget past which a write goes through
//! max_records  = 1000000           # the records not yet copied
//! max_age      = "60s"             # the age of the oldest record not yet copied
//! state_prefix = "nodes-state/"    # where the node's report is written upstream (left out: no report)
//! report_interval = "10s"          # the most often the report is written (left out: 10s)
//! report_keys  = 10000             # the keys the report names of each list (left out: 10000)
//! earlier_max  = 8                 # the earlier claimants a claim object lists (left out: 8)
//!
//! [[policy]]
//! prefix = "tables/"
//! ack    = "cold"                  # a floor for the writes under the prefix
//! order  = "tables"                # the policy's order group (left out: its own)
//! claim_segments = 1               # a claimable prefix is tables/<one more segment>/
//! ```
//!
//! What a policy may say is the table of legal combinations: `ack = "page"` or `"disk"` (a write
//! answered before the upstream has it) needs `writers = "node"`, and `writers` has no other
//! value. A prefix is open to write-behind only with `writers = "node"`, and in this release none
//! is: `writers = "node"` is refused, so `page` and `disk` are refused as a policy's level, and a
//! write that asks for them is answered at the node's own level. `ack = "cold"` is refused where
//! the node's writes do not reach `cold` (every node but a cache node with
//! `upstream_level = "cold"`). `order` names a group and may not be empty: on a node with an
//! outbox, a write at `hot` or `cold` of a key under the policy waits for the records of the group
//! written behind before it (`server::outbox::node::barrier`), as a flush of the group does.
//! `claim_segments` (`docs/design/write-behind-ownership.md` 4.1) is at least 1, and every policy
//! of an order group with a `writers = "node"` policy gives the same value
//! ([`check_claim_segments`]).
//!
//! `upstream_level` is `"hot"` or `"cold"`, and `"cold"` is refused in a file with `[hot_store]`,
//! whose cache's upstream is the node's own proxy, which answers when its hot tier has a write.
//! `[local_cache.outbox]` needs `write_through = true` (left out or given, in a file with
//! `[hot_store]`), an absolute `path` that is not the cache directory, inside it or around it,
//! a `budget` above zero, and a `barrier_wait`, if it is given, above zero. Its bounds
//! (`docs/design/ack-levels.md` 7.3) are `high_water`, a percent from 1 to 100 (80 if left out),
//! `max_records`, at least 1 (1,000,000), and `max_age`, above zero (`60s`). The node opens it at
//! start once its cache holds the lock, and refuses to start with a `budget` larger than its file
//! system less the cache's `budget` when the two share one: it replays the directory if one is
//! there, and makes it with the first write behind, which no write is while no prefix is open, so
//! this release makes no directory of it. `state_prefix` is a prefix of keys of the upstream and
//! ends in `/`; the node writes its report under it (`docs/design/ack-levels.md` 9) at most every
//! `report_interval` (above zero), and names at most `report_keys` keys (1 to 1,000,000) in each
//! list of it. The node's id, which names its claims and its report, is generated into `path` at
//! the first start with a `state_prefix` (`server::outbox::node_id`): it is no key, and a file that
//! still gives `node`, a key of no release, is warned of as any key this release does not know.
//! `earlier_max` (1 to [`MOST_EARLIER`], 8 when left out) is the most earlier claimants a claim of
//! the node lets a claim object list (`docs/design/write-behind-ownership.md` 4.4).

use std::num::NonZeroUsize;
use std::path::PathBuf;

use serde::Deserialize;

use super::AckLevel;
use crate::server::config::{ConfigError, invalid, require, within};
use crate::server::config_cache::LocalCacheTable;
use crate::server::config_combined::normalised;
use crate::server::config_policy::Policy;
use crate::server::config_units::{Dur, Size};
use crate::server::outbox::node::{Ordered, OutboxSettings};

/// The one value of `policy.writers`.
const NODE: &str = "node";

/// The name of the outbox table, as its keys are named in a refusal.
const OUTBOX: &str = "local_cache.outbox";

/// The most keys `report_keys` may name.
const MOST_REPORT_KEYS: u64 = 1_000_000;

/// The most `earlier_max` may be: a reader asks every earlier claimant at once (section 9 of the
/// design), so the list stays short.
const MOST_EARLIER: u64 = 64;

/// `[local_cache.outbox]`: the directory and the budget of the outbox of a node that writes
/// behind.
#[derive(Debug, Deserialize)]
pub(in crate::server) struct OutboxTable {
    /// The directory of the outbox: absolute, apart from the cache directory.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// The bytes the outbox may hold.
    #[serde(default)]
    pub budget: Option<Size>,
    /// The percent of `budget` past which a write goes through (80 if left out).
    #[serde(default)]
    pub high_water: Option<u8>,
    /// The most records not yet copied (1,000,000 if left out).
    #[serde(default)]
    pub max_records: Option<u64>,
    /// The age of the oldest record not yet copied past which a write goes through (`60s` if
    /// left out).
    #[serde(default)]
    pub max_age: Option<Dur>,
    /// The most a write at `hot` or `cold`, and a flush with no deadline of its own, waits for the
    /// records of its order group written behind before it; left out, 30 s.
    #[serde(default)]
    pub barrier_wait: Option<Dur>,
    /// The prefix of the upstream's keys the node's report is written under: it ends in `/`. Left
    /// out, the node writes no report.
    #[serde(default)]
    pub state_prefix: Option<String>,
    /// The most often the report is written, when it changed (`10s` if left out).
    #[serde(default)]
    pub report_interval: Option<Dur>,
    /// The keys the report names of each of its lists (10,000 if left out).
    #[serde(default)]
    pub report_keys: Option<u64>,
    /// The most earlier claimants a claim of the node lets a claim object list (8 if left out).
    #[serde(default)]
    pub earlier_max: Option<u64>,
}

/// Refuses the `claim_segments` of `policies` that the rules of the claimable prefixes
/// (`docs/design/write-behind-ownership.md` 4.1) refuse, naming the policies: a value of 0, and,
/// in an order group that holds a policy with `writers = "node"`, two policies of the group that
/// do not give the same value (one that gives none included), so that every key of a group that
/// writes behind has a claimable prefix of the same depth. They are checked before the policies'
/// levels, so a file's `claim_segments` is judged while `writers = "node"` is still refused.
pub(in crate::server) fn check_claim_segments(policies: &[Policy]) -> Result<(), ConfigError> {
    for (at, policy) in policies.iter().enumerate() {
        if policy.claim_segments == Some(0) {
            let why = "must be at least 1: a claimable prefix is the policy's prefix and that many more segments of a key";
            return Err(invalid(&format!("policy[{at}].claim_segments"), why));
        }
    }
    for (at, policy) in policies.iter().enumerate() {
        let Some(group) = policy.order.as_deref() else {
            continue;
        };
        let grouped = || {
            let members = policies.iter().enumerate();
            members.filter(move |(_, other)| other.order.as_deref() == Some(group))
        };
        if !grouped().any(|(_, other)| other.writers.as_deref() == Some(NODE)) {
            continue;
        }
        // The group's first policy is looked at first, and finds any value that differs: a later
        // one of the group is reached only when none does.
        let first = grouped().find(|(_, other)| other.claim_segments != policy.claim_segments);
        if let Some((other, _)) = first {
            let shown =
                |segments: Option<u32>| segments.map_or("none".to_owned(), |k| k.to_string());
            let why = format!(
                "policy[{at}] and policy[{other}] are in the order group {group:?}, which writes behind: they need the same claim_segments, and give {} and {}",
                shown(policy.claim_segments),
                shown(policies[other].claim_segments)
            );
            return Err(invalid(&format!("policy[{other}].claim_segments"), why));
        }
    }
    Ok(())
}

/// Refuses the `ack`, `writers` and `order` of `policy`, whose keys are named `key.<name>`
/// (`policy[3]`), where the table of legal combinations does not allow them, or this release
/// cannot do them; `caching` says whether the node has a local cache (a node without one answers
/// its writes at `hot`).
pub(in crate::server) fn check_policy_levels(
    policy: &Policy,
    key: &str,
    caching: bool,
) -> Result<(), ConfigError> {
    let writers = policy.writers.as_deref();
    if writers.is_some_and(|writers| writers != NODE) {
        let why = "the one value is \"node\": the prefix is this node's alone";
        return Err(invalid(&format!("{key}.writers"), why));
    }
    if let Some(level) = policy.ack.filter(|level| *level < AckLevel::Hot)
        && writers.is_none()
    {
        let why = format!(
            "\"{}\" is answered before the upstream has the write, which only a prefix one node owns may be: it needs writers = \"node\"",
            level.as_str()
        );
        return Err(invalid(&format!("{key}.ack"), why));
    }
    if writers.is_some() {
        let why = "no prefix is open to write-behind in this release: it waits for the node claims of docs/design/write-behind-ownership.md (slices C1 to C4); leave it out";
        return Err(invalid(&format!("{key}.writers"), why));
    }
    if policy.ack == Some(AckLevel::Cold) && !caching {
        let why = "\"cold\" is more than a node without [local_cache] confirms: its writes are answered when its hot tier has them";
        return Err(invalid(&format!("{key}.ack"), why));
    }
    if policy.order.as_deref() == Some("") {
        return Err(invalid(
            &format!("{key}.order"),
            "it names an order group: give a name",
        ));
    }
    Ok(())
}

/// The level a write of a cache reaches once its upstream has it (`local_cache.upstream_level` of
/// `table`, `hot` if left out), with each policy of `policies` that sets a level above it refused.
pub(in crate::server) fn upstream_level(
    table: &LocalCacheTable,
    policies: &[Policy],
) -> Result<AckLevel, ConfigError> {
    let level = table.upstream_level.unwrap_or(AckLevel::Hot);
    if level < AckLevel::Hot {
        let why = "the upstream is a store: \"hot\" or \"cold\"";
        return Err(invalid("local_cache.upstream_level", why));
    }
    for (at, policy) in policies.iter().enumerate() {
        if policy.ack.is_some_and(|ack| ack > level) {
            let why = format!(
                "\"cold\" is more than this node confirms: its writes are answered when its upstream has them, which counts as \"{}\"",
                level.as_str()
            );
            return Err(invalid(&format!("policy[{at}].ack"), why));
        }
    }
    Ok(level)
}

/// Refuses the `[local_cache.outbox]` of `table` if it cannot be the outbox of the cache; its
/// settings name the order group of each of `policies`.
pub(in crate::server) fn check_outbox(
    table: &LocalCacheTable,
    policies: &[Policy],
) -> Result<Option<OutboxSettings>, ConfigError> {
    let Some(outbox) = &table.outbox else {
        return Ok(None);
    };
    if table.write_through != Some(true) {
        let why = "a node writes behind only the writes it takes: it needs write_through = true";
        return Err(invalid(OUTBOX, why));
    }
    let path = require(OUTBOX, "path", outbox.path.as_deref())?;
    let budget = require(OUTBOX, "budget", outbox.budget)?.0;
    within(OUTBOX, "budget", budget, 1, u64::MAX)?;
    let Some(path) = normalised(path) else {
        return Err(invalid(
            &format!("{OUTBOX}.path"),
            "must be an absolute path",
        ));
    };
    if let Some(cache) = normalised(&table.path)
        && (path.starts_with(&cache) || cache.starts_with(&path))
    {
        let why = "must not be the cache directory, inside it or around it: the outbox has a directory of its own";
        return Err(invalid(&format!("{OUTBOX}.path"), why));
    }
    let mut settings = OutboxSettings::at(path, budget);
    if let Some(wait) = outbox.barrier_wait {
        if wait.0.is_zero() {
            let why = "must be above 0: a write at hot waits this long for its order group";
            return Err(invalid(&format!("{OUTBOX}.barrier_wait"), why));
        }
        settings.barrier_wait = wait.0;
    }
    if let Some(high_water) = outbox.high_water {
        settings.high_water = within(OUTBOX, "high_water", high_water, 1, 100)?;
    }
    if let Some(max_records) = outbox.max_records {
        let most = u64::try_from(usize::MAX).unwrap_or(u64::MAX);
        let max_records = within(OUTBOX, "max_records", max_records, 1, most)?;
        let max_records = usize::try_from(max_records)
            .ok()
            .and_then(NonZeroUsize::new);
        settings.copier.max_records = max_records.unwrap_or(settings.copier.max_records);
    }
    if let Some(Dur(max_age)) = outbox.max_age {
        if max_age.is_zero() {
            let why = "must be above zero: a record not yet copied is never too old at once";
            return Err(invalid(&format!("{OUTBOX}.max_age"), why));
        }
        settings.max_age = max_age;
    }
    if let Some(prefix) = &outbox.state_prefix {
        if !prefix.ends_with('/') {
            let why = "a prefix of keys of the upstream ending in /";
            return Err(invalid(&format!("{OUTBOX}.state_prefix"), why));
        }
        settings.state_prefix = Some(prefix.clone());
    }
    if let Some(Dur(interval)) = outbox.report_interval {
        if interval.is_zero() {
            let why = "must be above zero: the report is written at most once in this time";
            return Err(invalid(&format!("{OUTBOX}.report_interval"), why));
        }
        settings.report_interval = interval;
    }
    if let Some(keys) = outbox.report_keys {
        let keys = within(OUTBOX, "report_keys", keys, 1, MOST_REPORT_KEYS)?;
        settings.report_keys = usize::try_from(keys).unwrap_or(settings.report_keys);
    }
    if let Some(most) = outbox.earlier_max {
        let most = within(OUTBOX, "earlier_max", most, 1, MOST_EARLIER)?;
        settings.earlier_max = usize::try_from(most).unwrap_or(settings.earlier_max);
    }
    settings.ordered = policies
        .iter()
        .map(|policy| Ordered {
            prefix: policy.prefix.clone(),
            order: policy.order.clone(),
        })
        .collect();
    Ok(Some(settings))
}

#[cfg(test)]
#[path = "config_ack_tests.rs"]
mod tests;
