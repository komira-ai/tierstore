//! The heap one span of a tree in memory takes, measured: the constant the bound of the spans is
//! derived with (`server/limits_tables.rs`) is it.

use std::fs::File;
use std::sync::Arc;

use tierstore_testkit::dir::TestDir;

use super::Loaded;
use crate::server::allocations_testing::{Allocated, alone, assert_measured};
use crate::server::runtime::limits::tables::SPAN_BYTES;
use crate::server::treefs::core::read::FileBytes;
use crate::server::treefs::tree::Tree;
use crate::tree_manifest::TreeDigest;

/// The spans kept while the heap is counted: past 4,096, so that a table that grows by doubling
/// has grown last at the end of the count.
const SPANS: u64 = 4_097;

/// Asserts that the heap one span a tree keeps takes is [`SPAN_BYTES`] (rounded up to the next 8
/// bytes at most an eighth above it): the measure the bound of the spans is derived with, not a
/// guess. The count runs alone in a child process ([`counted_spans`]). Catches a cost the map of
/// spans grew past.
#[test]
fn span_costs_its_measured_bytes() {
    alone(module_path!(), "counted_spans");
}

/// The body of [`span_costs_its_measured_bytes`]: [`SPANS`] spans of as many blobs, all of one
/// open pack's file, kept by one tree.
#[test]
#[ignore = "it counts the process's allocations, so it runs alone in a process of its own, started by span_costs_its_measured_bytes"]
fn counted_spans() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-span-cost");
    let path = dir.path().join("pack");
    std::fs::write(&path, b"p").unwrap();
    let bytes = FileBytes {
        file: Arc::new(File::open(&path).unwrap()),
        base: 0,
        size: 1,
    };
    let loaded = Loaded::new(TreeDigest::of(b"tree"), Tree::new(Vec::new()), 0);
    let blobs: Vec<TreeDigest> = (0..SPANS)
        .map(|n| TreeDigest::of(&n.to_le_bytes()))
        .collect();
    let mut counted = Allocated::now();
    for blob in &blobs {
        loaded.keep_span(blob, &bytes);
    }
    let kept = counted.kept();
    assert_eq!(loaded.span_count(), blobs.len());
    assert_measured("span of a tree in memory", kept / SPANS, SPAN_BYTES);
}
