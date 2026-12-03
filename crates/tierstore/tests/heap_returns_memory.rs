//! The heap of a node gives freed memory back to the kernel: after many threads have each
//! allocated and freed waves of 1 MiB buffers, the process's anonymous resident memory
//! (`RssAnon`) comes back to within 64 MiB of what it was before them.
//!
//! This is the shape of a node's reads: a fresh 1 MiB buffer for each piece of a read, on
//! whichever of the runtime's many blocking threads runs it, while small allocations made beside
//! them (a task's state, a map entry) live on. An allocator that keeps freed buffers in the
//! arena of the thread that freed them, as glibc's `malloc` does, holds them for the life of
//! the process, and the resident memory of a node ratchets up with its load.
//!
//! The test is its own binary, so no other test allocates in the process while it measures,
//! and it links the `tierstore` library, so that it measures the global allocator that library
//! gives the node's binary (the system's, when it gives none). It reads `/proc/self/status`, so
//! it is for Linux.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

// The node's global allocator is the library's: link it, though nothing of it is called.
extern crate tierstore;

use std::sync::{Arc, Barrier};
use std::time::Duration;

/// The threads that allocate, as many as a busy node's blocking pool runs at once.
const THREADS: usize = 128;
/// The waves of buffers each thread allocates and frees.
const WAVES: usize = 4;
/// The 1 MiB buffers each thread holds at once in a wave.
const BUFFERS: usize = 8;
const MIB: usize = 1 << 20;
/// How far above its baseline the resident memory may stay once the buffers are freed.
const SLACK_KIB: u64 = 64 * 1024;
/// How often the resident memory is read again while it has not come back.
const POLL: Duration = Duration::from_millis(100);
/// The reads it gets: 10 s at most, a bound on the wait for the condition, never a pause whose
/// length is the test.
const POLLS: u32 = 100;

/// `RssAnon` of this process, in KiB.
fn rss_anon_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("RssAnon:"))
        .expect("an RssAnon line");
    let kib = line.trim().strip_suffix("kB").expect("RssAnon in kB");
    kib.trim().parse().expect("RssAnon a number")
}

/// One thread's work: `WAVES` times, `BUFFERS` buffers of 1 MiB written whole (so each page is
/// resident), and one small allocation made after each that outlives the wave, then the buffers
/// freed. Returns the small allocations, which the caller keeps until it has measured.
fn waves(start: &Barrier) -> Vec<Vec<u8>> {
    start.wait();
    let mut kept = Vec::with_capacity(WAVES * BUFFERS);
    for wave in 0..WAVES {
        let mut buffers = Vec::with_capacity(BUFFERS);
        for _ in 0..BUFFERS {
            buffers.push(vec![u8::try_from(wave + 1).unwrap(); MIB]);
            kept.push(vec![0u8; 64]);
        }
        let sum: usize = buffers.iter().map(|b| usize::from(b[MIB - 1])).sum();
        assert_eq!(std::hint::black_box(sum), BUFFERS * (wave + 1));
    }
    kept
}

#[test]
fn buffers_freed_by_many_threads_go_back_to_the_kernel() {
    let baseline = rss_anon_kib();
    let start = Arc::new(Barrier::new(THREADS));
    let threads: Vec<_> = (0..THREADS)
        .map(|_| {
            let start = Arc::clone(&start);
            std::thread::spawn(move || waves(&start))
        })
        .collect();
    let kept: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(
        kept.iter().map(Vec::len).sum::<usize>(),
        THREADS * WAVES * BUFFERS
    );

    let after = rss_anon_kib();
    let mut last = after;
    for _ in 0..POLLS {
        if last <= baseline + SLACK_KIB {
            break;
        }
        std::thread::sleep(POLL);
        last = rss_anon_kib();
    }
    assert!(
        last <= baseline + SLACK_KIB,
        "RssAnon stayed at {last} KiB, {} KiB above its baseline of {baseline} KiB (allowed \
         {SLACK_KIB} KiB) for {:?} after {THREADS} threads freed their buffers; it was \
         {after} KiB when they had all ended",
        last - baseline,
        POLL * POLLS,
    );
    drop(kept);
}
