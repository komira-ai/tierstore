//! The keys of the configuration file for the levels of acknowledgement of a write (see
//! [`ack`](super) and `docs/design/ack-levels.md`, sections 4.4 and 14): `ack`, `writers`,
//! `order` and `claim_segments` of a `[[policy]]`, `local_cache.upstream_level`, and the table
//! `[local_cache.outbox]`.
//!
//! ```toml
//! [local_cache]
//! upstream_level = "cold"          # the upstream is the final store (left out: "hot")
//!
//! [local_cache.outbox]             # needs write_through = true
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
//! peer_listen  = "192.0.2.10:9100" # where the node serves the peer channel (left out: it serves none)
//! peer_advertise = "192.0.2.10:9100" # the address written in its claim objects (left out: the bound address)
//! peer_key_file = "/etc/tierstore/peer-key" # the key file the peer channel is signed with
//! peer_read_wait = "1s"            # the most a read waits for the nodes it asks (left out: 1s)
//! claim_cache  = "1s"              # how long a claim object read for such a read is kept (left out: 1s)
//!
//! [[policy]]
//! prefix = "tables/"
//! ack    = "cold"                  # a floor for the writes under the prefix
//! order  = "tables"                # the policy's order group (left out: its own)
//! claim_segments = 1               # a claimable prefix is tables/<one more segment>/
//! writers = "node"                 # the prefix is open to write-behind (needs claim_segments and a state_prefix)
//! ```
//!
//! What a policy may say is the table of legal combinations: `ack = "page"` or `"disk"` (a write
//! answered before the upstream has it) needs `writers = "node"`, and `writers` has no other
//! value. A prefix is open to write-behind only with `writers = "node"`, which needs the policy's
//! `claim_segments`, a node with `[local_cache.outbox]` and that table's `state_prefix`; each
//! policy with it opens its prefix in the outbox's settings. A write under a prefix that is not
//! open is answered at the node's own level even if it asks for `page` or `disk`. `ack = "cold"`
//! is refused where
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
//! there, and makes it with the first write behind. `state_prefix` is a prefix of keys of the upstream and
//! ends in `/`; the node writes its report under it (`docs/design/ack-levels.md` 9) at most every
//! `report_interval` (above zero), and names at most `report_keys` keys (1 to 1,000,000) in each
//! list of it. The node's id, which names its claims and its report, is generated into `path` at
//! the first start with a `state_prefix` (`server::outbox::node_id`): it is no key, and a file that
//! still gives `node`, a key of no release, is warned of as any key this release does not know.
//! `earlier_max` (1 to [`MOST_EARLIER`], 8 when left out) is the most earlier claimants a claim of
//! the node lets a claim object list (`docs/design/write-behind-ownership.md` 4.4).
//!
//! The peer channel (`docs/design/write-behind-ownership.md` 9; `server::peer`) is
//! `peer_listen`, a socket address `ip:port` the node serves it at (port 0: the system picks one),
//! `peer_key_file`, the path of the key file every node of a cluster signs it with, `peer_advertise`,
//! the `host:port` the node writes as its `peer` in its claim objects (left out: the address
//! `peer_listen` is bound to), `peer_read_wait` and `claim_cache`, durations above zero (1 s each).
//! `peer_listen` needs `peer_key_file`, `peer_advertise` needs `peer_listen`, and a `peer_listen` with
//! an unspecified address (`0.0.0.0`, `::`) needs `peer_advertise`; `peer_key_file` alone makes a node
//! that asks other nodes and serves none.

use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;

use serde::Deserialize;

use super::AckLevel;
use crate::server::config::{ConfigError, invalid, require, within};
use crate::server::config_cache::LocalCacheTable;
use crate::server::config_combined::normalised;
use crate::server::config_policy::Policy;
use crate::server::config_units::{Dur, Size};
use crate::server::outbox::node::{OpenPrefix, Ordered, OutboxSettings, PeerSettings};

/// The one value of `policy.writers`.
const NODE: &str = "node";

/// The name of the outbox table, as its keys are named in a refusal.
const OUTBOX: &str = "local_cache.outbox";

/// Why a policy with `writers = "node"` is refused on a node with no `[local_cache]`, or no
/// `[local_cache.outbox]`.
const NEEDS_OUTBOX: &str = "needs [local_cache.outbox] with a state_prefix: a prefix is written behind into the node's outbox, whose claims and report are kept under the state_prefix";

/// Why a policy with `writers = "node"` is refused on a node whose outbox has no `state_prefix`.
const NEEDS_STATE_PREFIX: &str =
    "needs local_cache.outbox.state_prefix: the node's claims and report are kept under it";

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
    /// The address the node serves the peer channel at, `ip:port` (port 0: the system picks one).
    /// Left out, the node serves none.
    #[serde(default)]
    pub peer_listen: Option<String>,
    /// The `host:port` the node writes as its `peer` in its claim objects; left out, the address
    /// `peer_listen` is bound to.
    #[serde(default)]
    pub peer_advertise: Option<String>,
    /// The key file the peer channel is signed with, the same on every node of a cluster.
    #[serde(default)]
    pub peer_key_file: Option<PathBuf>,
    /// The most a read waits for the nodes it asks (`1s` if left out).
    #[serde(default)]
    pub peer_read_wait: Option<Dur>,
    /// How long a claim object read for such a read is kept (`1s` if left out).
    #[serde(default)]
    pub claim_cache: Option<Dur>,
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
/// its writes at `hot`, and opens no prefix to write-behind).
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
    if writers.is_some() && policy.claim_segments.is_none() {
        let why = "required with writers = \"node\": a prefix is written behind only under a claimable prefix, the policy's prefix and this many more segments of a key";
        return Err(invalid(&format!("{key}.claim_segments"), why));
    }
    if writers.is_some() && !caching {
        return Err(invalid(&format!("{key}.writers"), NEEDS_OUTBOX));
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
    let opens = policies
        .iter()
        .position(|policy| policy.writers.as_deref() == Some(NODE));
    let Some(outbox) = &table.outbox else {
        return match opens {
            Some(at) => Err(invalid(&format!("policy[{at}].writers"), NEEDS_OUTBOX)),
            None => Ok(None),
        };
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
    if let Some(at) = opens
        && settings.state_prefix.is_none()
    {
        return Err(invalid(
            &format!("policy[{at}].writers"),
            NEEDS_STATE_PREFIX,
        ));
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
    settings.peer = check_peer(outbox)?;
    settings.open = open_prefixes(policies);
    settings.ordered = policies
        .iter()
        .map(|policy| Ordered {
            prefix: policy.prefix.clone(),
            order: policy.order.clone(),
        })
        .collect();
    Ok(Some(settings))
}

/// The prefixes the policies of `policies` with `writers = "node"` open to write-behind, each with
/// its order group and its `claim_segments` (which the policy's check has found given and not 0).
fn open_prefixes(policies: &[Policy]) -> Vec<OpenPrefix> {
    let opens = policies
        .iter()
        .filter(|policy| policy.writers.as_deref() == Some(NODE));
    opens
        .map(|policy| OpenPrefix {
            prefix: policy.prefix.clone(),
            order: policy.order.clone(),
            claim_segments: policy.claim_segments.and_then(NonZeroU32::new),
        })
        .collect()
}

/// Whether `text` is a `host:port` another node can connect to: a non-empty host of printable
/// characters with no `/`, and a port number.
fn is_host_port(text: &str) -> bool {
    let Some((host, port)) = text.rsplit_once(':') else {
        return false;
    };
    let printable = host.chars().all(|c| c.is_ascii_graphic());
    !host.is_empty() && printable && !host.contains('/') && port.parse::<u16>().is_ok()
}

/// The settings of the peer channel that the keys of `outbox` give (see the module): the rules
/// between `peer_listen`, `peer_advertise` and `peer_key_file`, and the two durations above zero.
fn check_peer(outbox: &OutboxTable) -> Result<PeerSettings, ConfigError> {
    let mut peer = PeerSettings::default();
    let listen = format!("{OUTBOX}.peer_listen");
    let advertise = format!("{OUTBOX}.peer_advertise");
    if let Some(text) = &outbox.peer_listen {
        let why = "must be a socket address, ip:port (port 0 lets the system pick one)";
        let addr: SocketAddr = text.parse().map_err(|_| invalid(&listen, why))?;
        if outbox.peer_key_file.is_none() {
            let why = "needs peer_key_file: the peer channel is signed with it";
            return Err(invalid(&listen, why));
        }
        peer.listen = Some(addr);
    }
    match (&outbox.peer_advertise, peer.listen) {
        (Some(_), None) => {
            let why = "needs peer_listen: it is the address the node serves the peer channel at";
            return Err(invalid(&advertise, why));
        }
        (Some(_), Some(addr)) if addr.port() == 0 => {
            let why = "cannot be given with port 0 in peer_listen: the port the system picks is known only once it is bound, and is the one written";
            return Err(invalid(&advertise, why));
        }
        (Some(text), Some(_)) if !is_host_port(text) => {
            let why = "must be host:port, the address other nodes reach the peer channel at";
            return Err(invalid(&advertise, why));
        }
        (None, Some(addr)) if addr.ip().is_unspecified() => {
            let why = "needed when peer_listen is an unspecified address (0.0.0.0 or ::): other nodes cannot connect to that";
            return Err(invalid(&advertise, why));
        }
        _ => peer.advertise.clone_from(&outbox.peer_advertise),
    }
    peer.key_file.clone_from(&outbox.peer_key_file);
    if let Some(Dur(wait)) = outbox.peer_read_wait {
        if wait.is_zero() {
            let why = "must be above zero: a read waits this long for the nodes it asks";
            return Err(invalid(&format!("{OUTBOX}.peer_read_wait"), why));
        }
        peer.read_wait = wait;
    }
    if let Some(Dur(keep)) = outbox.claim_cache {
        if keep.is_zero() {
            let why = "must be above zero: a claim object is kept this long";
            return Err(invalid(&format!("{OUTBOX}.claim_cache"), why));
        }
        peer.claim_cache = keep;
    }
    Ok(peer)
}

#[cfg(test)]
#[path = "config_ack_tests.rs"]
mod tests;
