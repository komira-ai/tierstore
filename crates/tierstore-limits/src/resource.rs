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
    /// Bytes of the cache directory's packs.
    CacheDisk,
    /// Bytes promised to whole-tree reservations and not yet fetched.
    CacheReserved,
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

impl Resource {
    /// The number of resources.
    pub const COUNT: usize = 22;

    /// Every resource, in the order of the declaration (the order of rendering and of charging).
    pub const ALL: [Resource; Resource::COUNT] = [
        Resource::Descriptors,
        Resource::Memory,
        Resource::CacheDisk,
        Resource::CacheReserved,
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
    ];

    /// The resource's position in [`Resource::ALL`].
    pub fn index(self) -> usize {
        todo!("not built yet")
    }

    /// The value of the `resource` label of `/metricz`, and the name a refusal starts with.
    pub fn label(self) -> &'static str {
        todo!("not built yet")
    }

    /// What one unit of the resource is, in the plural.
    pub fn unit(self) -> &'static str {
        todo!("not built yet")
    }

    /// How the budget is shared while two processes run (the hand-over).
    pub fn overlap(self) -> Overlap {
        todo!("not built yet")
    }
}

impl fmt::Display for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}
