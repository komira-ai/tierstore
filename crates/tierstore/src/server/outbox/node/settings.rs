//! The settings of an outbox and the prefixes it writes behind: what `[local_cache.outbox]` and the
//! policies of the file make of them (`docs/design/ack-levels.md`, section 14).

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use super::super::format::Level;
use super::super::lanes::LaneConfig;
use crate::outbox_copier::{CopierConfig, Group};

/// The settings of an outbox (`[local_cache.outbox]`, section 14).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutboxSettings {
    /// The directory of the lane files.
    pub(crate) path: PathBuf,
    /// The bytes the lane files may hold (`budget`): past `high_water` percent of it a write goes
    /// through, and at it a write that cannot go through is refused (7.3).
    pub(crate) budget: u64,
    /// The percent of `budget` past which a write goes through (`high_water`, 80 by default).
    pub(crate) high_water: u8,
    /// How old the oldest record not yet passed may be before a write goes through (`max_age`,
    /// 60 s by default).
    pub(crate) max_age: Duration,
    /// The number and the size of the lanes.
    pub(crate) lanes: LaneConfig,
    /// The copier's settings; its `max_records` bounds the records not yet passed (the budget
    /// of `outbox_records`).
    pub(crate) copier: CopierConfig,
    /// The prefixes whose keys may be written behind: one for each policy with
    /// `writers = "node"`, with its claim segments (`docs/design/write-behind-ownership.md` 4.1).
    /// The tests open prefixes of their own.
    pub(crate) open: Vec<OpenPrefix>,
    /// The most a barrier waits for the records before it (`barrier_wait`, 5.2).
    pub(crate) barrier_wait: Duration,
    /// Every policy's prefix and the order group it names: the group of a barrier's key.
    pub(crate) ordered: Vec<Ordered>,
    /// The prefix of the upstream's keys the node's report is written under (`state_prefix`, 9):
    /// it ends in `/`. None: the outbox writes no report.
    pub(crate) state_prefix: Option<String>,
    /// How often the report is written when it changed (`report_interval`, 10 s by default).
    pub(crate) report_interval: Duration,
    /// How many keys the report names of the records not passed, and of those lost
    /// (`report_keys`, 10,000 by default); it counts the rest.
    pub(crate) report_keys: usize,
    /// The most earlier claimants a claim of this node lets a claim object list (`earlier_max`,
    /// `docs/design/write-behind-ownership.md` 4.4; 8 by default). The node's id is not a setting:
    /// it is generated into the outbox directory (`super::super::node_id`).
    pub(crate) earlier_max: usize,
    /// The peer channel: how a node reads a key another node has written and not yet copied
    /// (`docs/design/write-behind-ownership.md` 9).
    pub(crate) peer: PeerSettings,
}

/// The settings of the peer channel (`peer_listen`, `peer_advertise`, `peer_key_file`,
/// `peer_read_wait` and `claim_cache` of `[local_cache.outbox]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeerSettings {
    /// The address the node serves the channel at; none: it serves none. Port 0 lets the system
    /// pick one.
    pub(crate) listen: Option<SocketAddr>,
    /// The address the node writes as its `peer` in its claim objects; none: the address
    /// `listen` is bound to.
    pub(crate) advertise: Option<String>,
    /// The key file the channel is signed with; none: the node asks no one and serves none.
    pub(crate) key_file: Option<PathBuf>,
    /// The most a read waits for the nodes it asks.
    pub(crate) read_wait: Duration,
    /// How long a claim object read for such a read is kept.
    pub(crate) claim_cache: Duration,
}

impl PeerSettings {
    /// The most a read waits for the nodes it asks by default: 1 s.
    pub(crate) const READ_WAIT: Duration = Duration::from_secs(1);

    /// How long a claim object is kept by default: 1 s.
    pub(crate) const CLAIM_CACHE: Duration = Duration::from_secs(1);
}

impl Default for PeerSettings {
    /// No channel: nothing to listen at, no key, and the waits of the design.
    fn default() -> Self {
        Self {
            listen: None,
            advertise: None,
            key_file: None,
            read_wait: Self::READ_WAIT,
            claim_cache: Self::CLAIM_CACHE,
        }
    }
}

impl OutboxSettings {
    /// The most a barrier waits by default: 30 s.
    pub(crate) const BARRIER_WAIT: Duration = Duration::from_secs(30);

    /// How often a report is written by default: 10 s.
    pub(crate) const REPORT_INTERVAL: Duration = Duration::from_secs(10);

    /// How many keys a report names by default.
    pub(crate) const REPORT_KEYS: usize = 10_000;

    /// The most earlier claimants a claim object lists by default.
    pub(crate) const EARLIER_MAX: usize = super::super::claims::EARLIER_MAX;

    /// An outbox in `path` of `budget` bytes, with the defaults of the design for the rest, no
    /// prefix open, no policy and no state prefix.
    pub(crate) fn at(path: PathBuf, budget: u64) -> Self {
        Self {
            path,
            budget,
            high_water: 80,
            max_age: Duration::from_secs(60),
            lanes: LaneConfig::default(),
            copier: CopierConfig::default(),
            open: Vec::new(),
            barrier_wait: Self::BARRIER_WAIT,
            ordered: Vec::new(),
            state_prefix: None,
            report_interval: Self::REPORT_INTERVAL,
            report_keys: Self::REPORT_KEYS,
            earlier_max: Self::EARLIER_MAX,
            peer: PeerSettings::default(),
        }
    }

    /// The open prefix `key` is under, if one is: the longest that holds it.
    pub(crate) fn open_for(&self, key: &str) -> Option<&OpenPrefix> {
        under(&self.open, key)
    }
}

/// A policy's prefix and the order group it names with `order` (none: its own), for the order
/// group of a barrier's key (5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ordered {
    /// The policy's prefix.
    pub(crate) prefix: String,
    /// The order group it names; none for its own.
    pub(crate) order: Option<String>,
}

/// A prefix whose keys may be written behind: a policy with `writers = "node"`, its order group if
/// it names one (`policy.order`), and its `claim_segments`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenPrefix {
    /// The policy's prefix.
    pub(crate) prefix: String,
    /// The order group it names; none for its own.
    pub(crate) order: Option<String>,
    /// `k` of `policy.claim_segments` (`docs/design/write-behind-ownership.md` 4.1): a key is
    /// written behind only under a claimable prefix, the prefix and `k` more segments, that this
    /// node holds a live claim on (`super::super::claims`). None only for a prefix the tests of
    /// slices 5 to 8 open without claims: the configuration always gives it, since
    /// `claim_segments` is required with `writers = "node"`.
    pub(crate) claim_segments: Option<NonZeroU32>,
}

/// Where a write goes behind: its level, and the order group of its key's policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Behind {
    /// `page` or `disk`.
    pub(crate) level: Level,
    /// The open prefix the key is under.
    pub(crate) open: OpenPrefix,
}

impl Behind {
    /// The order group the record's header names: the policy's `order`, or none (its own).
    pub(super) fn header_group(&self) -> String {
        self.open.order.clone().unwrap_or_default()
    }
}

/// The copier's name of an order group: the one `order` names, if it names one, or else the own
/// group of the policy of `prefix`.
pub(super) fn order_group(prefix: &str, order: Option<&str>) -> Group {
    match order.filter(|order| !order.is_empty()) {
        Some(order) => Group(format!("order:{order}")),
        None => Group(format!("prefix:{prefix}")),
    }
}

/// The copier's name of the order group of a record under `open` whose header names
/// `header_group` (empty for the policy's own).
pub(super) fn copy_group(open: Option<&OpenPrefix>, header_group: &str) -> Group {
    let prefix = open.map_or("", |open| open.prefix.as_str());
    order_group(prefix, Some(header_group))
}

/// The longest prefix of `open` that holds `key`.
pub(super) fn under<'a>(open: &'a [OpenPrefix], key: &str) -> Option<&'a OpenPrefix> {
    open.iter()
        .filter(|open| key.starts_with(open.prefix.as_str()))
        .max_by_key(|open| open.prefix.len())
}
