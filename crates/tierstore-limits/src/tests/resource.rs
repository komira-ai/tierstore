//! The table of resources: label, unit and overlap of each.

use crate::{Overlap, Resource};

/// Every resource's label, unit and overlap, as the design's table gives them. Catches an arm
/// that names another resource's label (a `resource` label on `/metricz` that lies), a wrong
/// unit, or a resource shared the wrong way during a hand-over.
#[test]
fn every_resource_has_its_label_unit_and_overlap() {
    use Overlap::{PerProcess, Split, Volume};
    use Resource::*;
    let table = [
        (Descriptors, "descriptors", "descriptors", Split(500)),
        (Memory, "memory", "bytes", Split(500)),
        (CacheDisk, "cache_disk", "bytes", Volume),
        (CacheReserved, "cache_reserved", "bytes", Volume),
        (OutboxBytes, "outbox_bytes", "bytes", Volume),
        (OutboxRecords, "outbox_records", "records", PerProcess),
        (PutDirs, "put_dirs", "directories", PerProcess),
        (StagedFiles, "staged_files", "files", PerProcess),
        (CommittedNames, "committed_names", "names", PerProcess),
        (S3Connections, "s3_connections", "requests", PerProcess),
        (
            FrontConnections,
            "front_connections",
            "connections",
            PerProcess,
        ),
        (Placements, "placements", "placements", PerProcess),
        (Sources, "sources", "sources", PerProcess),
        (Attachments, "attachments", "attachments", PerProcess),
        (TreeSpans, "tree_spans", "spans", PerProcess),
        (TreePins, "tree_pins", "pins", PerProcess),
        (KnownDirs, "known_dirs", "directories", PerProcess),
        (LetGoRecord, "let_go_record", "records", PerProcess),
        (TreeReads, "tree_reads", "reads", PerProcess),
        (DetachedSlots, "detached_slots", "calls", PerProcess),
        (RecordBytes, "record_bytes", "bytes", PerProcess),
        (IdleTreeBytes, "idle_tree_bytes", "bytes", PerProcess),
        (
            ConcurrentReadBytes,
            "concurrent_read_bytes",
            "bytes",
            PerProcess,
        ),
        (FetchBufferBytes, "fetch_buffer_bytes", "bytes", PerProcess),
        (TreeLists, "tree_lists", "bytes", PerProcess),
    ];
    assert_eq!(table.len(), Resource::COUNT);
    for (resource, label, unit, overlap) in table {
        assert_eq!(
            (resource.label(), resource.unit(), resource.overlap()),
            (label, unit, overlap),
            "{resource:?}"
        );
        assert_eq!(resource.to_string(), label);
    }
}

/// `ALL` lists each resource once, at its own index, and no two share a label. Catches a
/// resource missing from `ALL` (never rendered) or two resources exported under one label.
#[test]
fn all_lists_each_resource_at_its_index_under_its_own_label() {
    for (i, resource) in Resource::ALL.into_iter().enumerate() {
        assert_eq!(resource.index(), i);
    }
    let mut labels: Vec<&str> = Resource::ALL.iter().map(|r| r.label()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), Resource::COUNT);
}
