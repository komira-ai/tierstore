use super::{commit_current, gauge, render};

// The global allocator of this test binary is mimalloc, the node's, behind the counters of
// `server::allocations_testing` (a program has one global allocator only); the macro the node's
// binaries install it with is invoked by `tests/heap_returns_memory.rs`.

/// The committed bytes mimalloc reports now, read through the gauge's own path.
fn committed_now() -> u64 {
    let text = gauge();
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("tierstore_heap_resident_bytes "))
        .unwrap_or_else(|| panic!("no sample of the gauge in {text:?}"));
    value.parse().expect("a whole number of bytes")
}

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

/// Asserts that mimalloc is the global allocator of this test binary: the bytes it reports
/// committed rise by at least most of a 64 MiB buffer while the buffer is allocated and written.
/// Under any other global allocator mimalloc would commit nothing for it, and the gauge would
/// not move.
#[test]
fn the_global_allocator_is_mimalloc_and_its_committed_bytes_are_shown() {
    let before = committed_now();
    assert!(before > 0, "mimalloc reports no committed bytes");
    let buffer = vec![1u8; 64 << 20];
    let during = committed_now();
    assert_eq!(std::hint::black_box(&buffer)[(64 << 20) - 1], 1);
    assert!(
        during >= before + (48 << 20),
        "committed {before} bytes before a 64 MiB buffer and {during} with it"
    );
    drop(buffer);
}
