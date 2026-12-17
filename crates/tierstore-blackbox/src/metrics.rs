//! The gauges of a node's `/metricz` (the Prometheus text format) that say how full its
//! preparations, its sources and its pool of blocking threads are, each but the preparations beside
//! the limit the node shows for it: what the case of a stalled upstream samples during the stall,
//! and waits on after it. The sources are the resource manager's row of the resource `sources`
//! (`tierstore_resource_held` and, as its limit, `tierstore_resource_budget`); a name that has
//! labels is read as that one series, a name without is the sum of its series.

/// The preparations under way.
pub(crate) const PREPARING: &str = "tierstore_provider_preparing";

/// The sources the provider holds: the series of the resource `sources` in
/// `tierstore_resource_held`.
pub(crate) const SOURCES: &str = "tierstore_resource_held{resource=\"sources\"}";

/// The most sources the provider holds: the series of the resource `sources` in
/// `tierstore_resource_budget`.
pub(crate) const SOURCES_LIMIT: &str = "tierstore_resource_budget{resource=\"sources\"}";

/// The threads of the node's pool of blocking threads.
pub(crate) const BLOCKING_THREADS: &str = "tierstore_blocking_threads";

/// The gauges a node shows beside a limit of its own, each with the series of its limit, in the
/// order a report names them. The preparations are not among them: a node admits them by the bytes
/// of their lists, not by a count, and shows no limit of their number.
pub(crate) const BOUNDED: [(&str, &str); 2] = [
    (SOURCES, SOURCES_LIMIT),
    (BLOCKING_THREADS, "tierstore_blocking_threads_limit"),
];

/// A gauge and the limit the node shows for it; either is none when the text does not have it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounded {
    /// The gauge.
    pub value: Option<u64>,
    /// `<gauge>_limit`.
    pub limit: Option<u64>,
}

/// The gauges of one `/metricz` text; a gauge the text does not have is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gauges {
    /// [`PREPARING`].
    pub preparing: Option<u64>,
    /// Each gauge of [`BOUNDED`] with its limit, in that order.
    pub bounded: [Bounded; 2],
}

impl Gauges {
    /// The gauges of `text`, each the sum of its series.
    #[must_use]
    pub fn of(text: &str) -> Self {
        Self {
            preparing: value(text, PREPARING),
            bounded: BOUNDED.map(|(name, limit)| Bounded {
                value: value(text, name),
                limit: value(text, limit),
            }),
        }
    }

    /// Whether no preparation is under way.
    ///
    /// # Errors
    /// Each gauge that is not 0, or that the node does not show, with its value.
    pub fn idle(&self) -> Result<(), String> {
        let busy: Vec<String> = [(PREPARING, self.preparing)]
            .into_iter()
            .filter_map(|(name, value)| match value {
                Some(0) => None,
                Some(value) => Some(format!("{name} {value}")),
                None => Some(format!("{name} not shown")),
            })
            .collect();
        if busy.is_empty() {
            Ok(())
        } else {
            Err(busy.join(", "))
        }
    }

    /// The gauges of [`BOUNDED`] above the limit the node shows for each, and each gauge or limit
    /// the node does not show (a release that does not show one cannot be held to it): one line
    /// for each, none when every gauge is within its limit.
    #[must_use]
    pub fn over(&self) -> Vec<String> {
        BOUNDED
            .iter()
            .zip(self.bounded)
            .filter_map(
                |((name, limit), bounded)| match (bounded.value, bounded.limit) {
                    (Some(value), Some(limit)) if value > limit => {
                        Some(format!("{name} {value}, over its limit {limit}"))
                    }
                    (Some(_), Some(_)) => None,
                    (None, _) => Some(format!("{name} not shown")),
                    (Some(_), None) => Some(format!("{limit} not shown")),
                },
            )
            .collect()
    }

    /// The gauge of [`BOUNDED`] named `name`, if the node shows it.
    #[must_use]
    pub fn bounded(&self, name: &str) -> Option<u64> {
        let at = BOUNDED.iter().position(|(bounded, _)| *bounded == name)?;
        self.bounded[at].value
    }
}

/// The reads of a key that missed, by what the claimants answered: a node's
/// `tierstore_peer_reads_total{outcome}`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeerReads {
    /// A claimant had the key's record.
    pub record: u64,
    /// A claimant had a delete of the key not yet copied.
    pub tombstone: u64,
    /// Every claimant answered, and none had the key (or there were none).
    pub none: u64,
    /// None had it, and one did not answer.
    pub unreachable: u64,
}

/// The counter of the reads of a key that missed.
pub const PEER_READS: &str = "tierstore_peer_reads_total";

/// The peer reads of `text`, each outcome its own series; none when the text has none of the four
/// (a node with no outbox shows none), and an outcome whose series is missing or does not read
/// counts 0.
#[must_use]
pub fn peer_reads_of(text: &str) -> Option<PeerReads> {
    let outcome = |label: &str| -> Option<u64> {
        let series = format!("{PEER_READS}{{outcome=\"{label}\"}} ");
        let line = text.lines().find_map(|line| line.strip_prefix(&series))?;
        line.trim().parse().ok()
    };
    let reads = [
        outcome("record"),
        outcome("tombstone"),
        outcome("none"),
        outcome("unreachable"),
    ];
    reads.iter().any(Option::is_some).then(|| PeerReads {
        record: reads[0].unwrap_or_default(),
        tombstone: reads[1].unwrap_or_default(),
        none: reads[2].unwrap_or_default(),
        unreachable: reads[3].unwrap_or_default(),
    })
}

/// The sum of the series of the metric `name` in `text`, rounded down; none when it has none. A
/// `name` with labels (`metric{label="value"}`) is the one series that has exactly them.
fn value(text: &str, name: &str) -> Option<u64> {
    let series = text.lines().filter(|line| !line.starts_with('#'));
    let values = series.filter_map(|line| {
        let (key, number) = line.rsplit_once(' ')?;
        let metric = if name.contains('{') {
            key
        } else {
            key.split_once('{').map_or(key, |(metric, _)| metric)
        };
        (metric == name)
            .then(|| number.parse::<f64>().ok())
            .flatten()
    });
    values
        .reduce(|sum, value| sum + value)
        .map(|sum| sum.max(0.0) as u64)
}

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;
