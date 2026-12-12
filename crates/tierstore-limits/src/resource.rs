//! The closed list of the resources a process bounds, the label each is exported under, the unit
//! it is counted in, and how its budget is shared while two processes run (a hand-over).

use std::fmt;

/// A bounded resource. The list is closed: every resource the design names is here from the
/// start, so the `resource` label of `/metricz` never gains a value an adopter did not plan for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Resource {
    /// Process file descriptors that pack entries and mounts hold.
    Descriptors,
    /// Bytes of memory the charged items hold.
    Memory,
    /// Bytes of the cache directory's packs; on the read path an account of holds
    /// ([`Manager::count_holds`](crate::Manager::count_holds)), whose in use is the groups held.
    CacheDisk,
    /// Bytes promised to whole-tree reservations and not yet fetched (the trees read in process).
    CacheReserved,
    /// Bytes of the lane files of the outbox of a node that writes behind.
    OutboxBytes,
    /// Records of the outbox that have not passed.
    OutboxRecords,
    /// Put folders told to the kernel.
    PutDirs,
    /// Open staged files of puts.
    StagedFiles,
    /// Committed names held for deduplication.
    CommittedNames,
    /// Requests in flight to an S3 endpoint.
    S3Connections,
    /// Accepted client connections of the fronts.
    FrontConnections,
    /// Placement slots of the tree store.
    Placements,
    /// Prepared sources of the mount provider.
    Sources,
    /// (run, tree) attachments.
    Attachments,
    /// Spans of a loaded tree.
    TreeSpans,
    /// Pins of a loaded tree.
    TreePins,
    /// Directories a tree mount knows.
    KnownDirs,
    /// The record of the items let go.
    LetGoRecord,
    /// Reads of a tree in flight.
    TreeReads,
    /// Detached calls of the S3 front.
    DetachedSlots,
    /// Bytes of the records of the tree store.
    RecordBytes,
    /// Bytes of idle loaded trees.
    IdleTreeBytes,
    /// Bytes the concurrent reads of the S3 front hold.
    ConcurrentReadBytes,
    /// Bytes of the fetch engine's buffers.
    FetchBufferBytes,
    /// Bytes of the tree lists that the mount provider's preparations hold in memory.
    TreeLists,
}

/// How a resource's budget is shared while a successor and its predecessor run at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overlap {
    /// Each process has the whole budget: the resource is the process's own.
    PerProcess,
    /// Each process has this many thousandths of the budget: the resource is the machine's. For
    /// [`Resource::Descriptors`] only the system-wide cap is split; the per-process limit is not.
    Split(u32),
    /// The budget is the volume's: both processes count against the same bytes on disk.
    Volume,
}

/// Every resource, in the order of the declaration: what [`Resource::ALL`] is made of, and what
/// [`Resource::COUNT`] counts.
const LISTED: &[Resource] = &[
    Resource::Descriptors,
    Resource::Memory,
    Resource::CacheDisk,
    Resource::CacheReserved,
    Resource::OutboxBytes,
    Resource::OutboxRecords,
    Resource::PutDirs,
    Resource::StagedFiles,
    Resource::CommittedNames,
    Resource::S3Connections,
    Resource::FrontConnections,
    Resource::Placements,
    Resource::Sources,
    Resource::Attachments,
    Resource::TreeSpans,
    Resource::TreePins,
    Resource::KnownDirs,
    Resource::LetGoRecord,
    Resource::TreeReads,
    Resource::DetachedSlots,
    Resource::RecordBytes,
    Resource::IdleTreeBytes,
    Resource::ConcurrentReadBytes,
    Resource::FetchBufferBytes,
    Resource::TreeLists,
];

impl Resource {
    /// The number of resources.
    pub const COUNT: usize = LISTED.len();

    /// Every resource, in the order of the declaration (the order of rendering and of charging).
    pub const ALL: [Resource; Resource::COUNT] = {
        let mut all = [Resource::Descriptors; Resource::COUNT];
        let mut i = 0;
        while i < Resource::COUNT {
            all[i] = LISTED[i];
            i += 1;
        }
        all
    };

    /// The resource's position in [`Resource::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    /// The value of the `resource` label of `/metricz`, and the name a refusal starts with.
    pub fn label(self) -> &'static str {
        match self {
            Resource::Descriptors => "descriptors",
            Resource::Memory => "memory",
            Resource::CacheDisk => "cache_disk",
            Resource::CacheReserved => "cache_reserved",
            Resource::OutboxBytes => "outbox_bytes",
            Resource::OutboxRecords => "outbox_records",
            Resource::PutDirs => "put_dirs",
            Resource::StagedFiles => "staged_files",
            Resource::CommittedNames => "committed_names",
            Resource::S3Connections => "s3_connections",
            Resource::FrontConnections => "front_connections",
            Resource::Placements => "placements",
            Resource::Sources => "sources",
            Resource::Attachments => "attachments",
            Resource::TreeSpans => "tree_spans",
            Resource::TreePins => "tree_pins",
            Resource::KnownDirs => "known_dirs",
            Resource::LetGoRecord => "let_go_record",
            Resource::TreeReads => "tree_reads",
            Resource::DetachedSlots => "detached_slots",
            Resource::RecordBytes => "record_bytes",
            Resource::IdleTreeBytes => "idle_tree_bytes",
            Resource::ConcurrentReadBytes => "concurrent_read_bytes",
            Resource::FetchBufferBytes => "fetch_buffer_bytes",
            Resource::TreeLists => "tree_lists",
        }
    }

    /// What one unit of the resource is, in the plural.
    pub fn unit(self) -> &'static str {
        match self {
            Resource::Descriptors => "descriptors",
            Resource::Memory
            | Resource::CacheDisk
            | Resource::CacheReserved
            | Resource::OutboxBytes
            | Resource::RecordBytes
            | Resource::IdleTreeBytes
            | Resource::ConcurrentReadBytes
            | Resource::FetchBufferBytes
            | Resource::TreeLists => "bytes",
            Resource::PutDirs | Resource::KnownDirs => "directories",
            Resource::StagedFiles => "files",
            Resource::CommittedNames => "names",
            Resource::S3Connections => "requests",
            Resource::FrontConnections => "connections",
            Resource::Placements => "placements",
            Resource::Sources => "sources",
            Resource::Attachments => "attachments",
            Resource::OutboxRecords => "records",
            Resource::TreeSpans => "spans",
            Resource::TreePins => "pins",
            Resource::LetGoRecord => "records",
            Resource::TreeReads => "reads",
            Resource::DetachedSlots => "calls",
        }
    }

    /// How the budget is shared while two processes run (the hand-over).
    pub fn overlap(self) -> Overlap {
        match self {
            Resource::Descriptors | Resource::Memory => Overlap::Split(500),
            Resource::CacheDisk | Resource::CacheReserved | Resource::OutboxBytes => {
                Overlap::Volume
            }
            Resource::OutboxRecords
            | Resource::PutDirs
            | Resource::StagedFiles
            | Resource::CommittedNames
            | Resource::S3Connections
            | Resource::FrontConnections
            | Resource::Placements
            | Resource::Sources
            | Resource::Attachments
            | Resource::TreeSpans
            | Resource::TreePins
            | Resource::KnownDirs
            | Resource::LetGoRecord
            | Resource::TreeReads
            | Resource::DetachedSlots
            | Resource::RecordBytes
            | Resource::IdleTreeBytes
            | Resource::ConcurrentReadBytes
            | Resource::FetchBufferBytes
            | Resource::TreeLists => Overlap::PerProcess,
        }
    }
}

impl fmt::Display for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}
