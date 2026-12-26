//! The heap one attachment of a run to a tree takes, measured: the constant the bound of the
//! attachments is derived with (`server/limits_tables.rs`) is it.

use tierstore_testkit::dir::TestDir;

use super::{Attachments, MAX_RUN};
use crate::server::allocations_testing::{Allocated, alone, assert_measured};
use crate::server::runtime::limits::tables::ATTACHMENT_HEAP_BYTES;
use crate::tree_manifest::TreeDigest;

/// The attachments made while the heap is counted: past 4,096, so that a table that grows by
/// doubling has grown last at the end of the count.
const ATTACHMENTS: u64 = 4_097;

/// Asserts that the heap one attachment takes, each of a run of its own with a name of the
/// longest a run may have, is [`ATTACHMENT_HEAP_BYTES`] (rounded up to the next 8 bytes at most an
/// eighth above it): the measure the bound of the attachments is derived with, not a guess, at
/// the most an attachment costs (a run of one tree, whose map is its own). The count runs alone in
/// a child process ([`counted_attachments`]). Catches a cost the attachments grew past.
#[test]
fn attachment_costs_its_measured_bytes() {
    alone(module_path!(), "counted_attachments");
}

/// The body of [`attachment_costs_its_measured_bytes`]: [`ATTACHMENTS`] runs of [`MAX_RUN`]
/// bytes, each attached to a tree of its own; the names and digests are made before the count.
#[test]
#[ignore = "it counts the process's allocations, so it runs alone in a process of its own, started by attachment_costs_its_measured_bytes"]
fn counted_attachments() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-cost");
    let mut attachments = Attachments::new(dir.path());
    let made: Vec<(String, TreeDigest)> = (0..ATTACHMENTS)
        .map(|n| {
            let run = format!("{n:0>MAX_RUN$}");
            (run, TreeDigest::of(&n.to_le_bytes()))
        })
        .collect();
    let mut counted = Allocated::now();
    for (number, (run, digest)) in (0..).zip(&made) {
        assert_eq!(attachments.add(run, number, *digest), Ok(true), "{run}");
    }
    let kept = counted.kept();
    assert_eq!(attachments.count(), made.len());
    assert_measured(
        "attachment of a run to a tree",
        kept / ATTACHMENTS,
        ATTACHMENT_HEAP_BYTES,
    );
}
