//! The gauge of a node's `/metricz` (the Prometheus text format) that says whether its preparations
//! are idle: what the case of a stalled upstream waits for after the stall.

/// The preparations under way.
pub(crate) const PREPARING: &str = "tierstore_provider_preparing";

/// The gauges of one `/metricz` text; a gauge the text does not have is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gauges {
    /// [`PREPARING`].
    pub preparing: Option<u64>,
}

impl Gauges {
    /// The gauges of `text`, each the sum of its series.
    #[must_use]
    pub fn of(text: &str) -> Self {
        Self {
            preparing: value(text, PREPARING),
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
