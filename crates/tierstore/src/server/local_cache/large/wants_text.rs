//! The cells the fetch engine's fills want, which the read path shows on `/metricz` beside the
//! families of section 12 (`stack.rs`). The engine bounds them (`tierstore_fetch::MOST_WANTS`,
//! 4,194,304 cells, about 170 MB) and counts the wants it declined at the bound; this is the
//! text of what it counts. The families are not in the design's table, which is why they are
//! written here and not registered with the others.
//!
//! - `tierstore_fetch_wants` (a gauge): the cells the fills want now.
//! - `tierstore_fetch_wants_limit` (a gauge): the bound of those.
//! - `tierstore_fetch_fills` (a gauge): the fills the engine holds now.
//! - `tierstore_fetch_wants_declined_total` (a counter): the wants of a cell, other than a
//!   demand read's, that the bound declined; the file is read when first opened.

use std::fmt::Write as _;

use tierstore_fetch::Stats;

/// The text of the families (module docs), each with a `# TYPE` line.
pub(super) fn render(stats: &Stats) -> String {
    let mut out = String::new();
    for (name, kind, value) in [
        ("tierstore_fetch_wants", "gauge", stats.wants_held),
        ("tierstore_fetch_wants_limit", "gauge", stats.wants_limit),
        ("tierstore_fetch_fills", "gauge", stats.fills_held),
        (
            "tierstore_fetch_wants_declined_total",
            "counter",
            stats.wants_declined,
        ),
    ] {
        let _ = writeln!(out, "# TYPE {name} {kind}\n{name} {value}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that the four families render in full, by exact equality, from what the engine
    /// counted.
    #[test]
    fn the_wants_render_in_full() {
        let stats = Stats {
            wants_held: 7,
            wants_limit: 4_194_304,
            fills_held: 2,
            wants_declined: 5,
            ..Stats::default()
        };
        assert_eq!(
            render(&stats),
            "# TYPE tierstore_fetch_wants gauge\n\
             tierstore_fetch_wants 7\n\
             # TYPE tierstore_fetch_wants_limit gauge\n\
             tierstore_fetch_wants_limit 4194304\n\
             # TYPE tierstore_fetch_fills gauge\n\
             tierstore_fetch_fills 2\n\
             # TYPE tierstore_fetch_wants_declined_total counter\n\
             tierstore_fetch_wants_declined_total 5\n"
        );
    }
}
