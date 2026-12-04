//! The tree lists the mount provider refused as not mountable through tierstore
//! (`docs/design/fetch-cache-serve.md`, 3.5 and 12): `tierstore_list_refused_total{reason}`, for
//! the cache's `/metricz`.
//!
//! The provider reads a tree's L2 sidecar (`<prefix>l2/<id>`), and refuses a tree whose sidecar is
//! not one it can read with `ListVersionUnsupported` ([`Refusal`]): the sidecar is not there
//! (`missing_sidecar`: no list `<prefix>l/<id>` is read or placed for it), the object there is a
//! list of another version (`v1_list`, `unknown_version`) or names a digest function this release
//! does not know (`unknown_cell_digest`). Each refusal of a preparation counts once under its
//! reason. A sidecar that is there and refused as malformed is not a refusal of the version, and
//! is not counted here: the preparation's log line says why.

use std::fmt::Write as _;
use std::sync::atomic::AtomicU64;

use tierstore_fetch_api::list::Refusal;

// A module of `starts`, whose `Starts` holds the counters beside the mounts' reports.
use super::super::LocalCache;
use super::super::metrics::{bump, read};

/// The family, with its `# TYPE` line, written out for `docs/metrics.md`.
pub(in crate::server::local_cache) const REFUSED: &str = "tierstore_list_refused_total";

/// The reasons, in the order of their counters: the labels of [`Refusal::label`].
const REASONS: [Refusal; 4] = [
    Refusal::V1List,
    Refusal::MissingSidecar,
    Refusal::UnknownCellDigest(0),
    Refusal::UnknownVersion(0),
];

/// The place of `refusal` in [`REASONS`], whatever its payload.
const fn place(refusal: Refusal) -> usize {
    match refusal {
        Refusal::V1List => 0,
        Refusal::MissingSidecar => 1,
        Refusal::UnknownCellDigest(_) => 2,
        Refusal::UnknownVersion(_) => 3,
    }
}

/// The refusals of one cache's provider.
#[derive(Debug, Default)]
pub(in crate::server::local_cache) struct ListRefusals {
    /// By reason, in the order of [`REASONS`].
    refused: [AtomicU64; REASONS.len()],
}

impl ListRefusals {
    /// Counts a refusal for `refusal`.
    fn refused(&self, refusal: Refusal) {
        bump(&self.refused[place(refusal)]);
    }

    /// The family in the Prometheus text format: every reason, counted or not.
    pub(in crate::server::local_cache) fn render(&self) -> String {
        let mut text = format!("# TYPE {REFUSED} counter\n");
        for (refusal, count) in REASONS.iter().zip(&self.refused) {
            let label = refusal.label();
            let _ = writeln!(text, "{REFUSED}{{reason=\"{label}\"}} {}", read(count));
        }
        text
    }
}

impl LocalCache {
    /// The mount provider refused a tree's list for `refusal`: one preparation, counted once.
    pub(in crate::server) fn list_refused(&self, refusal: Refusal) {
        self.inner.starts.list_refusals.refused(refusal);
    }
}

#[cfg(test)]
#[path = "list_refusals_tests.rs"]
mod tests;
