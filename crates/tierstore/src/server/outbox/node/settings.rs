//! The settings of an outbox and the prefixes it writes behind: what `[local_cache.outbox]` and the
//! policies of the file make of them (`docs/design/ack-levels.md`, section 14).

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
    /// The prefixes whose keys may be written behind. None from the configuration in this
    /// release: `writers = "node"`, which opens one, is refused at load; the tests open prefixes
    /// themselves, with their claim segments (`docs/design/write-behind-ownership.md` 4.1).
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
    /// The name of the node in the claims it writes (`docs/design/write-behind-ownership.md`
    /// 4.4): [`OutboxSettings::NODE`], the name its report is under, until slice C2 of that design
    /// generates an id; the tests give each node of theirs a name.
    pub(crate) node: String,
}

impl OutboxSettings {
    /// The most a barrier waits by default: 30 s.
    pub(crate) const BARRIER_WAIT: Duration = Duration::from_secs(30);

    /// How often a report is written by default: 10 s.
    pub(crate) const REPORT_INTERVAL: Duration = Duration::from_secs(10);

    /// How many keys a report names by default.
    pub(crate) const REPORT_KEYS: usize = 10_000;

    /// The name of a node in its claims and its report until slice C2 of
    /// `docs/design/write-behind-ownership.md` generates an id: a placeholder, so a
    /// `state_prefix` is one node's own.
    pub(crate) const NODE: &str = "unclaimed";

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
            node: Self::NODE.to_owned(),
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
    /// slices 5 to 8 open without claims: the configuration opens none in this release, and
    /// `claim_segments` is required with `writers = "node"` once it does.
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
