//! The heap allocations of this crate's tests, counted: the test binary's global allocator is the
//! node's, mimalloc ([`Allocator`]), behind `stats_alloc`'s counters, so that a test can tell how
//! many of a run of reads allocated a buffer of their size. A program has one global allocator
//! only, so this is the one of the crate's unit tests, and the tests of the heap
//! (`server::heap`) see mimalloc through it.
//!
//! The counters are the process's: a count is exact only for a test that is alone in its process.
//! So a test that counts is a body marked `#[ignore]`, run by a test of its own with [`alone`] in a
//! child process of the test binary that runs nothing else, whatever runs the tests (nextest, one
//! process per test, or `cargo test`, every test of the binary as threads of one process). The
//! tests that find a lock free once its last descriptor is closed run alone through [`alone`] too:
//! a process that another test of the binary starts holds a copy of every descriptor of the
//! process between its fork and its exec, and with it the lock, and in the child no other test
//! runs. A read that allocates [`LARGE`] bytes or more is one that took a buffer of its own, not
//! one of a pool: the reads the tests count are 1 MiB, and everything else a read allocates is far
//! smaller.

use std::process::Command;

use stats_alloc::{Region, StatsAlloc};

use super::heap::Allocator;

#[global_allocator]
static COUNTED: StatsAlloc<Allocator> = StatsAlloc::new(Allocator);

/// The marker [`alone`] sets for the child it starts.
const ALONE: &str = "TIERSTORE_TEST_ALLOCATIONS_ALONE";

/// Runs the ignored test `body` of the module `module` (the caller's `module_path!()`) alone in a
/// child process of this test binary, and asserts that it ran and passed. The coverage counts of
/// the child are kept by the profile file it inherits.
pub(in crate::server) fn alone(module: &str, body: &str) {
    // The name libtest knows the test by: the module path without the name of the crate.
    let here = module.split_once("::").unwrap().1;
    let name = format!("{here}::{body}");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &name,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let (out, err) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(output.status.success(), "{out}\n{err}");
    // The child ran the body, and did not find nothing to run.
    assert!(out.contains("1 passed"), "{out}\n{err}");
}

/// The bytes at which a read is said to have allocated a buffer: 512 KiB.
pub(in crate::server) const LARGE: usize = 512 << 10;

/// The heap bytes allocated by the whole process, from now on.
pub(in crate::server) struct Allocated(Region<'static, Allocator>);

impl Allocated {
    /// Begins to count, in a child that [`alone`] started; it refuses to count anywhere else.
    #[expect(
        clippy::disallowed_methods,
        reason = "the marker the parent test sets for the child it starts: a test's own plumbing, not configuration"
    )]
    pub(in crate::server) fn now() -> Self {
        assert!(
            std::env::var_os(ALONE).is_some(),
            "a count of the process's allocations runs only alone, in a child process of a test"
        );
        Self(Region::new(&COUNTED))
    }

    /// Whether at least [`LARGE`] bytes were allocated (or grown by `realloc`) since the count
    /// began or was last taken; the count begins again.
    pub(in crate::server) fn took_large(&mut self) -> bool {
        self.0.change_and_reset().bytes_allocated >= LARGE
    }

    /// The heap bytes the process holds more than when the count began or was last taken: those
    /// allocated and grown by `realloc`, less those freed and shrunk (none when it holds fewer);
    /// the count begins again.
    pub(in crate::server) fn kept(&mut self) -> u64 {
        let change = self.0.change_and_reset();
        let kept = change
            .bytes_allocated
            .saturating_sub(change.bytes_deallocated);
        u64::try_from(kept).unwrap()
    }
}

/// Asserts that `constant`, the bytes the bounds of the tables count for one entry of `what`
/// (`server/limits_tables.rs`), is what a test measured, `measured` bytes an entry: at least that,
/// and no more than an eighth and 8 bytes above it, so that it is the measure, rounded up, and not
/// a guess. The message says the measure, for a constant to be set to it.
pub(in crate::server) fn assert_measured(what: &str, measured: u64, constant: u64) {
    let rounded = measured.div_ceil(8) * 8;
    assert!(
        measured <= constant && constant <= measured + measured / 8 + 8,
        "one {what} measured {measured} bytes of heap (rounded up, {rounded}): the constant that \
         counts it is {constant}"
    );
}

mod tests {
    use super::assert_measured;

    /// Asserts that a constant of the measure itself, and one an eighth and 8 bytes above it, the
    /// most it may be, are taken.
    #[test]
    fn a_constant_from_the_measure_to_an_eighth_and_8_bytes_above_it_is_taken() {
        assert_measured("entry", 1_996, 1_996);
        assert_measured("entry", 1_996, 1_996 + 249 + 8);
    }

    /// Asserts that a constant below the measure is refused with both and the measure rounded up:
    /// a table bounded with it would take more than its part of the memory.
    #[test]
    #[should_panic(
        expected = "one entry measured 2084 bytes of heap (rounded up, 2088): the constant that \
                    counts it is 2083"
    )]
    fn a_constant_below_the_measure_is_refused() {
        assert_measured("entry", 2_084, 2_083);
    }

    /// Asserts that a constant one byte past an eighth and 8 bytes above the measure is refused.
    #[test]
    #[should_panic(
        expected = "one entry measured 1996 bytes of heap (rounded up, 2000): the constant that \
                    counts it is 2254"
    )]
    fn a_constant_far_above_the_measure_is_refused() {
        assert_measured("entry", 1_996, 1_996 + 249 + 8 + 1);
    }
}
