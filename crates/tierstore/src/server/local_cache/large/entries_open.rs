//! The open entries of the read path's entry store against their bound, which the read path
//! shows on `/metricz` beside the families of section 12 (`stack.rs`). Each open entry holds its
//! data file's descriptor, and the store never holds more than `OPEN_MOST` of them, those a
//! let-go is still closing included; an open at the bound lets go of the least recently used
//! entry nothing uses, and is refused when every entry is in use (`tierstore-entry`'s
//! `InProcStore::with_open_most`). The read path sets no bound, on any system, and the limit shown is `usize::MAX`.
//!
//! - `tierstore_cache_entries_open` (a gauge): the entries whose data file is open now.
//! - `tierstore_cache_entries_open_limit` (a gauge): the bound of those.
//! - `tierstore_cache_entries_open_refused_total` (a counter): the opens refused at the bound
//!   because every entry was in use; each fails the fill that asked for it.

use std::fmt::Write as _;

use tierstore_entry::inproc::OpenCounts;

/// The text of the families (module docs), each with a `# TYPE` line.
pub(super) fn render(counts: OpenCounts) -> String {
    let mut out = String::new();
    for (name, kind, value) in [
        ("tierstore_cache_entries_open", "gauge", counts.open as u64),
        (
            "tierstore_cache_entries_open_limit",
            "gauge",
            counts.limit as u64,
        ),
        (
            "tierstore_cache_entries_open_refused_total",
            "counter",
            counts.refused,
        ),
    ] {
        let _ = writeln!(out, "# TYPE {name} {kind}\n{name} {value}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that the three families render in full, by exact equality, from the store's
    /// counts.
    #[test]
    fn the_open_entries_render_in_full() {
        let counts = OpenCounts {
            open: 1_200,
            limit: 1_536,
            refused: 3,
        };
        assert_eq!(
            render(counts),
            "# TYPE tierstore_cache_entries_open gauge\n\
             tierstore_cache_entries_open 1200\n\
             # TYPE tierstore_cache_entries_open_limit gauge\n\
             tierstore_cache_entries_open_limit 1536\n\
             # TYPE tierstore_cache_entries_open_refused_total counter\n\
             tierstore_cache_entries_open_refused_total 3\n"
        );
    }
}
