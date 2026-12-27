//! The bounds of the tables tierstore keeps in memory, derived once at start from the process's
//! budgets (`limits.rs`) rather than set by constants of the release.
//!
//! Each table may fill a part of the memory budget, [`MEMORY_PART`] (a sixteenth), and its bound
//! is that part divided by the bytes one entry costs ([`Table::entry_bytes`]), each measured by a
//! test that counts the heap a run of entries allocates (named at each cost below). An entry that
//! holds an object of the kernel (a directory of the put directory, an inode and a dentry of the
//! kernel's until it forgets them) is bounded by the descriptors' budget too, the lower of the two
//! being the bound. The bound is never below one.
//!
//! - [`Table::PutDirs`]: the directories the put directory has told the kernel of
//!   (`treefs/put/limits.rs`).
//! - [`Table::CommittedNames`]: the committed names of the put directory's store
//!   (`treefs/put/store_limits.rs`).
//! - [`Table::Attachments`]: the attachments of runs to trees (`treefs/attach.rs`).
//! - [`Table::TreeSpans`]: the spans one tree in memory keeps (`treefs/core/loaded.rs`).
//!
//! Each bound is the budget of its resource in the process's manager ([`Machine::manager`]),
//! with its source, `memory` or `descriptors` ([`By`]); the start logs it with the numbers it was
//! worked out from ([`Machine::log`]), and `/metricz` shows it and its source ([`render`]). The
//! table's own holder takes it from there when it is made. What a table does at its bound is its
//! own and is not changed by where the bound came from.
//!
//! [`Machine::manager`]: super::Machine::manager
//! [`Machine::log`]: super::Machine::log
//! [`render`]: super::render

use std::fmt;

use tierstore_limits::Resource;

/// The part of the memory budget each table may fill: a sixteenth. The put directory's two tables
/// and the attachments together fill at most three sixteenths of it, beside the eighth of the tree
/// lists (`limits.rs`). The bound of the spans is the most one tree keeps, so a tree's map may fill
/// a sixteenth: what the trees hold between them is bounded by the attachments and the cap of the
/// idle trees (`treefs/core/loaded.rs`), not by this part.
pub(in crate::server) const MEMORY_PART: u64 = 16;

/// The heap bytes of one directory the put directory told the kernel of: its entry in the table
/// of directories (its path, a typical job's `cas/b/<64 hex>/<32 hex>`), its item on the manager's
/// list and the handle the list finds it by. Measured at 4,100 directories: 559 bytes, rounded up
/// to 560, and on macOS 571, rounded up to 576 (`put_directory_costs_its_measured_bytes`,
/// `treefs/put/limits_cost_tests.rs`). An entry holds its charge, a `tierstore_limits::Lease`,
/// whose `std::sync::Mutex` is 8 bytes larger on macOS (a pointer to a lock of the system) than on
/// Linux (a futex), and a node of the table has room for 11 entries, not all of them filled.
pub(in crate::server) const PUT_DIR_HEAP_BYTES: u64 =
    if cfg!(target_os = "macos") { 576 } else { 560 };

/// The kernel's bytes of one directory it was told of, held until it forgets it: an inode of FUSE
/// (`struct fuse_inode`, 864 bytes, rounded to 896 by its cache's alignment to 64-byte lines), a
/// dentry (`struct dentry`, 192) and the forget the kernel allocates with each inode
/// (`struct fuse_forget_link`, 24, from the 32-byte cache), on Linux 6.17 for x86_64, read from
/// the kernel's own type information (`/sys/kernel/btf`). A name of 40 bytes or more takes an
/// allocation of its own besides (a dentry holds 39 bytes and the end of the name), not counted
/// here: a job's nonce of 32 hex digits does not. A process that is not root cannot read the
/// sizes of the kernel's caches, so this is a constant.
pub(in crate::server) const PUT_DIR_KERNEL_BYTES: u64 = 896 + 192 + 32;

/// The heap bytes of one committed name of the put directory's store: its entries in the store's
/// tables, for a name of a typical job's directory. Measured at 4,097 names: 584 bytes
/// (`committed_name_costs_its_measured_bytes`, `treefs/put/store_limits_cost_tests.rs`).
pub(in crate::server) const COMMITTED_NAME_BYTES: u64 = 584;

/// The heap bytes of one attachment of a run to a tree, for a run of the longest name
/// (`attach::MAX_RUN`, 128 bytes), each the one attachment of its run, the most one costs: its
/// record, the run's name, the run's own map of trees (a node of a B-tree, whole, for its one
/// entry) and the tree's entry of failures. Measured at 4,097 attachments: 1,996 bytes, rounded
/// up to 2,000, and on macOS 2,084, rounded up to 2,088: the 8 bytes a lease is larger there
/// ([`PUT_DIR_HEAP_BYTES`]) in each of the 11 entries the node has room for
/// (`attachment_costs_its_measured_bytes`, `treefs/attach_cost_tests.rs`). A run of several trees
/// costs less for each.
pub(in crate::server) const ATTACHMENT_HEAP_BYTES: u64 = if cfg!(target_os = "macos") {
    2_088
} else {
    2_000
};

/// The bytes of one attachment's line in the attachments file of the runtime directory (memory,
/// on the tmpfs of `/run`): a digest of 64 hex digits, a space, a run of the longest name (128
/// bytes) and the newline.
pub(in crate::server) const ATTACHMENT_LINE_BYTES: u64 = 64 + 1 + 128 + 1;

/// The heap bytes of one span a tree in memory keeps: its entry in the tree's map of spans (the
/// blob's digest, the base and the weak handle of the pack's file). Measured at 4,097 spans: 97
/// bytes, rounded up to 104 (`span_costs_its_measured_bytes`, `treefs/core/loaded_cost_tests.rs`).
pub(in crate::server) const SPAN_BYTES: u64 = 104;

/// A table whose bound the start derives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Table {
    /// The directories the put directory told the kernel of.
    PutDirs,
    /// The committed names of the put directory's store.
    CommittedNames,
    /// The attachments of runs to trees.
    Attachments,
    /// The spans of one tree in memory.
    TreeSpans,
}

impl Table {
    /// Every table, in the order the start logs them.
    pub(in crate::server) const ALL: [Table; 4] = [
        Table::PutDirs,
        Table::CommittedNames,
        Table::Attachments,
        Table::TreeSpans,
    ];

    /// The resource of the process's manager whose budget is the table's bound.
    pub(in crate::server) fn resource(self) -> Resource {
        match self {
            Table::PutDirs => Resource::PutDirs,
            Table::CommittedNames => Resource::CommittedNames,
            Table::Attachments => Resource::Attachments,
            Table::TreeSpans => Resource::TreeSpans,
        }
    }

    /// The bytes one entry of the table costs, every part of it counted: the heap's, and the
    /// kernel's for a directory of the put directory and the file's for an attachment.
    pub(in crate::server) fn entry_bytes(self) -> u64 {
        match self {
            Table::PutDirs => PUT_DIR_HEAP_BYTES + PUT_DIR_KERNEL_BYTES,
            Table::CommittedNames => COMMITTED_NAME_BYTES,
            Table::Attachments => ATTACHMENT_HEAP_BYTES + ATTACHMENT_LINE_BYTES,
            Table::TreeSpans => SPAN_BYTES,
        }
    }

    /// Whether an entry holds an object of the kernel, and so is bounded by the descriptors'
    /// budget too: a directory the kernel was told of, which it holds until it forgets it.
    fn holds_kernel_object(self) -> bool {
        self == Table::PutDirs
    }
}

/// What a derived bound came from: the budget that is the lower.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum By {
    /// The table's part of the memory budget, divided by the bytes of an entry.
    Memory,
    /// The descriptors' budget, lower than what the memory allows.
    Descriptors,
}

impl fmt::Display for By {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            By::Memory => "memory",
            By::Descriptors => "descriptors",
        })
    }
}

/// The bound of a table, derived at start, and the numbers it was derived from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct Bound {
    /// The table.
    pub(in crate::server) table: Table,
    /// The most entries the table holds.
    pub(in crate::server) most: u64,
    /// What the bound came from.
    pub(in crate::server) by: By,
    /// The bytes of the memory budget the table may fill ([`MEMORY_PART`] of it).
    pub(in crate::server) share: u64,
    /// The descriptors' budget, for a table bounded by it too; `None` for the others.
    pub(in crate::server) descriptors: Option<u64>,
}

/// The bound of `table` in a process whose memory budget is `memory` bytes and whose descriptors'
/// budget is `descriptors`: its part of the memory divided by the bytes of an entry, at most the
/// descriptors for a table whose entries hold an object of the kernel, and at least one.
pub(in crate::server) fn derive(table: Table, memory: u64, descriptors: u64) -> Bound {
    let share = memory / MEMORY_PART;
    let by_memory = share / table.entry_bytes();
    let descriptors = table.holds_kernel_object().then_some(descriptors);
    let (most, by) = match descriptors {
        Some(descriptors) if descriptors < by_memory => (descriptors, By::Descriptors),
        _ => (by_memory, By::Memory),
    };
    Bound {
        table,
        most: most.max(1),
        by,
        share,
        descriptors,
    }
}
