//! The gauges of a node's `/metricz` (the Prometheus text format) that say how full its queues of
//! preparations and reads and its pool of blocking threads are, each but the preparations beside
//! the limit the node shows for it: what the case of a stalled upstream samples during the stall, and waits on after
//! it.

/// The heap bytes held by the reads of preparations not yet sent upstream.
pub(crate) const QUEUED_BYTES: &str = "tierstore_provider_prefetch_queued_bytes";

/// The preparations under way.
pub(crate) const PREPARING: &str = "tierstore_provider_preparing";

/// The sources the provider holds.
pub(crate) const SOURCES: &str = "tierstore_provider_sources";

/// The threads of the node's pool of blocking threads.
pub(crate) const BLOCKING_THREADS: &str = "tierstore_blocking_threads";

/// The gauges a node shows beside a limit of its own, each named `<gauge>_limit`, in the order a
/// report names them. The preparations are not among them: a node admits them by the bytes of
/// their lists, not by a count, and shows no limit of their number.
pub(crate) const BOUNDED: [&str; 3] = [QUEUED_BYTES, SOURCES, BLOCKING_THREADS];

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
    /// [`QUEUED_BYTES`].
    pub queued_bytes: Option<u64>,
    /// [`PREPARING`].
    pub preparing: Option<u64>,
    /// Each gauge of [`BOUNDED`] with its limit, in that order.
    pub bounded: [Bounded; 3],
}

impl Gauges {
    /// The gauges of `text`, each the sum of its series.
    #[must_use]
    pub fn of(text: &str) -> Self {
        Self {
            queued_bytes: value(text, QUEUED_BYTES),
            preparing: value(text, PREPARING),
            bounded: BOUNDED.map(|name| Bounded {
                value: value(text, name),
                limit: value(text, &format!("{name}_limit")),
            }),
        }
    }

    /// Whether every queue is empty.
    ///
    /// # Errors
    /// Each gauge that is not 0, or that the node does not show, with its value.
    pub fn idle(&self) -> Result<(), String> {
        let busy: Vec<String> = [
            (QUEUED_BYTES, self.queued_bytes),
            (PREPARING, self.preparing),
        ]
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
            .filter_map(|(name, bounded)| match (bounded.value, bounded.limit) {
                (Some(value), Some(limit)) if value > limit => {
                    Some(format!("{name} {value}, over its limit {limit}"))
                }
                (Some(_), Some(_)) => None,
                (None, _) => Some(format!("{name} not shown")),
                (Some(_), None) => Some(format!("{name}_limit not shown")),
            })
            .collect()
    }

    /// The gauge of [`BOUNDED`] named `name`, if the node shows it.
    #[must_use]
    pub fn bounded(&self, name: &str) -> Option<u64> {
        let at = BOUNDED.iter().position(|bounded| *bounded == name)?;
        self.bounded[at].value
    }
}

/// The sum of the series of the metric `name` in `text`, rounded down; none when it has none.
fn value(text: &str, name: &str) -> Option<u64> {
    let series = text.lines().filter(|line| !line.starts_with('#'));
    let values = series.filter_map(|line| {
        let (metric, rest) = line.split_once([' ', '{'])?;
        let number = rest.rsplit(' ').next()?;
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
