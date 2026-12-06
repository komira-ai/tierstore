use super::{Allocator, commit_current, render};
use crate::server::allocations_testing::{Allocated, LARGE, alone};

// The global allocator of this test binary is mimalloc, the node's, behind the counters of
// `server::allocations_testing` (a program has one global allocator only); the node's two
// binaries install it with the macro `tierstore::global_allocator!`. No test here reads how much
// memory mimalloc has committed or the process holds: those figures are what the allocator chose
// to do with memory, which other tests of the same process change at the same time.

/// Asserts that the number is read from the `commit_current` line of mimalloc's statistics,
/// whether a comma, a newline or the end of the text follows it, and that a text without the key,
/// with no number after it or with a number too large for 64 bits gives none.
#[test]
fn the_committed_bytes_are_the_commit_current_of_the_statistics() {
    let stats = "{\n  \"process\": {\n    \"rss_current\": 7,\n    \"commit_current\": 123456,\n    \
                 \"commit_peak\": 999\n  }\n}\n";
    assert_eq!(commit_current(stats), Some(123_456));
    assert_eq!(commit_current("\"commit_current\": 42"), Some(42));
    assert_eq!(commit_current("\"commit_current\":7\n"), Some(7));
    assert_eq!(commit_current("{\"commit_peak\": 999}"), None);
    assert_eq!(commit_current("\"commit_current\": ,"), None);
    assert_eq!(commit_current("\"commit_current\": -1,"), None);
    assert_eq!(
        commit_current("\"commit_current\": 99999999999999999999,"),
        None
    );
}

/// Asserts the gauge's lines in full: its `# TYPE` line and its sample, and nothing when the
/// statistics could not be read.
#[test]
fn the_gauge_is_its_type_line_and_its_sample_or_nothing() {
    assert_eq!(
        render(Some(4096)),
        "# TYPE tierstore_heap_resident_bytes gauge\ntierstore_heap_resident_bytes 4096\n"
    );
    assert_eq!(render(None), "");
}

/// Asserts that the mimalloc the node's binaries install, [`Allocator`], is of major version 3,
/// the one that gives a page freed by any thread back to the kernel (`Cargo.toml`, the `mimalloc`
/// line); version 2 (the crate's `v2` feature) keeps what a thread frees for that thread, as
/// glibc's `malloc` did.
#[test]
fn the_allocator_is_mimalloc_of_major_version_3() {
    // `MiMalloc::version` is mimalloc's `mi_version`: `major * 10000 + minor * 100 + patch`.
    assert_eq!(Allocator.version() / 10_000, 3);
}

/// Asserts that this test binary's allocations go through its global allocator, the counters of
/// `allocations_testing` around [`Allocator`]: a request of 1 MiB is counted, and one of less than
/// [`LARGE`] is not taken for one. The counters add up the bytes asked for, so the count does not
/// depend on what mimalloc does with them. Run alone in a child process
/// ([`counted_allocations`]), as every count of `allocations_testing` is.
#[test]
fn the_test_binarys_allocations_go_through_the_counted_allocator() {
    alone(module_path!(), "counted_allocations");
}

/// The body of [`the_test_binarys_allocations_go_through_the_counted_allocator`].
#[test]
#[ignore = "it counts the process's allocations, so it runs alone in a process of its own, started by the_test_binarys_allocations_go_through_the_counted_allocator"]
fn counted_allocations() {
    let mut allocated = Allocated::now();
    let small = std::hint::black_box(vec![1u8; LARGE - 1]);
    assert!(!allocated.took_large());
    drop(small);
    let buffer = std::hint::black_box(vec![1u8; 1 << 20]);
    assert!(allocated.took_large());
    assert_eq!(buffer[(1 << 20) - 1], 1);
}
