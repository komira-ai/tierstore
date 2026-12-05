//! The counters of the node's `/metricz` the bench reports: the families that say what the cache
//! and the upstream did (`tierstore_cache_*`, `tierstore_s3_*` and any family naming the
//! upstream), as `name{labels}` and a value, and their change over a pass.

use std::collections::BTreeMap;

use hyper::Method;

/// The series of the families the bench reports, by `name{labels}`.
pub(super) type Series = BTreeMap<String, f64>;

/// Whether the family `name` is one the bench reports.
fn reported(name: &str) -> bool {
    name.starts_with("tierstore_cache_")
        || name.starts_with("tierstore_s3_")
        || name.contains("upstream")
}

/// The reported series of a `/metricz` text. A bucket of a histogram is left out (its sum and
/// count stay), and so is a line that is no series.
pub(super) fn parse(text: &str) -> Series {
    let mut series = Series::new();
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let Some((name, value)) = line.trim().rsplit_once(' ') else {
            continue;
        };
        let family = name.split('{').next().unwrap_or(name);
        let Ok(value) = value.parse::<f64>() else {
            continue;
        };
        if reported(family) && !family.ends_with("_bucket") {
            series.insert(name.trim_end().to_owned(), value);
        }
    }
    series
}

/// Each series whose value changed from `before` to `after` (one that is new counts from 0, one
/// that is gone is not shown), with the change, in the order of their names.
pub(super) fn delta(before: &Series, after: &Series) -> Vec<(String, f64)> {
    after
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                value - before.get(name).copied().unwrap_or(0.0),
            )
        })
        .filter(|(_, change)| *change != 0.0)
        .collect()
}

/// A number as a whole number when it is one, with three decimals otherwise.
fn number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.3}")
    }
}

/// The line of the changes of a pass: `name{labels}=change` each, or `none`.
pub(super) fn line(pass: &str, changes: &[(String, f64)]) -> String {
    let shown: Vec<String> = changes
        .iter()
        .map(|(name, change)| format!("{name}={}", number(*change)))
        .collect();
    let all = if shown.is_empty() {
        "none".to_owned()
    } else {
        shown.join(" ")
    };
    format!("COUNTERS {pass} {all}")
}

/// The reported series of the `/metricz` of the node at `address`.
///
/// # Errors
/// The request failed, or the node answered other than 200.
pub(super) async fn fetch(address: &str) -> Result<Series, String> {
    let (status, body) = crate::http::call(address, Method::GET, "/metricz", Vec::new()).await?;
    if status != 200 {
        return Err(format!("GET http://{address}/metricz answered {status}"));
    }
    Ok(parse(&String::from_utf8_lossy(&body)))
}

#[cfg(test)]
#[path = "counters_tests.rs"]
mod tests;
