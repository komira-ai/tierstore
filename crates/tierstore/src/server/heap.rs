//! The heap of a `tierstore` process: mimalloc is its global allocator, and `/metricz` shows the
//! bytes of memory the allocator has committed, `tierstore_heap_resident_bytes`.
//!
//! glibc's `malloc`, the allocator before this one, kept the memory a thread freed in that
//! thread's arena. A node reads into a fresh 1 MiB buffer on whichever of the runtime's many
//! blocking threads serves the read, so that memory piled up in arenas that were never trimmed,
//! and a node's resident memory rose with its load and never came back down, while every
//! gauge of what the node holds read about 0. mimalloc gives a freed page back to the kernel
//! once it has stayed free for its purge delay (1 s, `MADV_DONTNEED` on Linux), from whichever
//! thread freed it, so the resident memory follows what the node holds. When it does so is
//! mimalloc's behaviour, and no test of this crate times it: what bounds the memory of a node's
//! reads is the cap on its blocking threads, `server.max_blocking_threads` (`src/blocking.rs`),
//! which the tests of that module hold the process to.
//!
//! The figure is mimalloc's own count of the bytes it has committed from the system, the
//! `commit_current` of its statistics (what `mi_process_info` gives as `current_commit`). A
//! release build of mimalloc keeps no count of the bytes allocated (that needs its statistics
//! build, a cost on every allocation), so there is no gauge of them. It is the heap alone: the
//! process's whole resident memory, mapped files and stacks included, is
//! `process_resident_memory_bytes`.
//!
//! A binary installs the allocator with [`global_allocator!`](crate::global_allocator): the
//! node's two binaries (`crates/tierstore`'s `tierstore` and `crates/tierstore-node`'s) do; the
//! crate's unit tests run it behind the counters of their allocations (`allocations_testing`).
//! The library does not install it itself, so a program that links two copies of it (the
//! compatibility tests link earlier releases beside this one) or wants another allocator can, as
//! a program may have one global allocator only. In a program that has not installed it the gauge
//! reads what mimalloc has committed for its own statistics alone.

/// The global allocator of a `tierstore` process, mimalloc.
pub use mimalloc::MiMalloc as Allocator;

/// Installs [`Allocator`](crate::server::heap::Allocator), mimalloc, as the global allocator of
/// the program that invokes it, at the top level of its crate: `tierstore::global_allocator!();`.
#[macro_export]
macro_rules! global_allocator {
    () => {
        #[global_allocator]
        static TIERSTORE_HEAP: $crate::server::heap::Allocator = $crate::server::heap::Allocator;
    };
}

/// The family of the gauge.
const RESIDENT: &str = "tierstore_heap_resident_bytes";

/// The lines of `/metricz` for the heap: the gauge of the bytes mimalloc has committed now, or
/// nothing when its statistics cannot be read.
pub(super) fn gauge() -> String {
    let stats = mimalloc::MiMalloc::stats_json().ok();
    let committed = stats
        .as_deref()
        .and_then(|text| text.to_str().ok())
        .and_then(commit_current);
    render(committed)
}

/// The `# TYPE` line and the sample of the gauge for `committed` bytes; nothing for none.
pub(super) fn render(committed: Option<u64>) -> String {
    committed.map_or_else(String::new, |bytes| {
        format!("# TYPE {RESIDENT} gauge\n{RESIDENT} {bytes}\n")
    })
}

/// The `commit_current` of the text of mimalloc's statistics (`"commit_current": <n>,` in its
/// `process` object), or `None` when the text has no such number.
pub(super) fn commit_current(stats: &str) -> Option<u64> {
    let (_, after) = stats.split_once("\"commit_current\":")?;
    let after = after.trim_start();
    let end = after
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len());
    after[..end].parse().ok()
}

#[cfg(test)]
#[path = "heap_tests.rs"]
mod tests;
