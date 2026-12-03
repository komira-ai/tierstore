//! The heap allocations of this crate's tests, counted: the test binary's global allocator is the
//! system's behind `stats_alloc`'s counters, so that a test can tell how many of a run of reads
//! allocated a buffer of their size.
//!
//! The counters are the process's: a count is exact only for a test that is alone in its process,
//! as every test is under nextest, the runner of the workspace (one process per test). A read
//! that allocates [`LARGE`] bytes or more is one that took a buffer of its own, not one of a pool:
//! the reads the tests count are 1 MiB, and everything else a read allocates is far smaller.

use std::alloc::System;

use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static COUNTED: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// The bytes at which a read is said to have allocated a buffer: 512 KiB.
pub(in crate::server) const LARGE: usize = 512 << 10;

/// The heap bytes allocated by the whole process, from now on.
pub(in crate::server) struct Allocated(Region<'static, System>);

impl Allocated {
    /// Begins to count.
    pub(in crate::server) fn now() -> Self {
        Self(Region::new(COUNTED))
    }

    /// Whether at least [`LARGE`] bytes were allocated (or grown by `realloc`) since the count
    /// began or was last taken; the count begins again.
    pub(in crate::server) fn took_large(&mut self) -> bool {
        self.0.change_and_reset().bytes_allocated >= LARGE
    }
}
