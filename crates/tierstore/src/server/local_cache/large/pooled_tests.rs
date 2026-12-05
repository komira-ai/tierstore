//! The buffers the S3 front reads present cells into: a run of reads of cells already on disk
//! allocates no buffer of its own past the pool's, and reads past the pool's size wait for
//! buffers and all finish.

use futures::StreamExt as _;
use tierstore_testkit::dir::TestDir;

use super::cells::LANE;
use super::testing::{LargeRig, MIB, READ_BUFFERS, generation, object, span};
use crate::server::allocations_testing::{Allocated, alone};

/// The reads of the run.
const READS: u64 = 1000;

/// Asserts that 1,000 reads of 1 MiB (one whole cell each) of an object whose cells are all on
/// disk give the object's bytes, and that at most [`READ_BUFFERS`] of them, the size of the
/// pool, allocate 512 KiB or more on the heap: the others take a buffer the pool already has.
/// The reads run alone in a child process ([`counted_reads_of_cells_on_disk`]), so that no other
/// test's allocations are counted.
#[test]
fn reads_of_cells_on_disk_allocate_at_most_the_pools_buffers() {
    alone(module_path!(), "counted_reads_of_cells_on_disk");
}

/// The body of [`reads_of_cells_on_disk_allocate_at_most_the_pools_buffers`].
#[tokio::test]
#[ignore = "it counts the process's allocations, so it runs alone in a process of its own, started by reads_of_cells_on_disk_allocate_at_most_the_pools_buffers"]
async fn counted_reads_of_cells_on_disk() {
    let dir = TestDir::under(std::env::temp_dir(), "cells-pooled");
    let rig = LargeRig::on_disk("cells-pooled", dir.path());
    let (g, bytes) = (generation(5), object(4 * MIB, 3));
    rig.stored("cas/pooled", &bytes, g);
    let (_, _, served) = rig.read("cas/pooled", None).await.unwrap();
    assert_eq!(served, bytes.to_vec());
    let mut allocated = Allocated::now();
    let mut large = 0;
    for read in 0..READS {
        let first = (read % 4) * MIB;
        let opened = rig.open("cas/pooled", span(first, first + MIB - 1));
        let mut body = opened.await.unwrap().body;
        let mut at = first as usize;
        while let Some(piece) = body.next().await {
            let piece = piece.unwrap();
            assert_eq!(piece, bytes.slice(at..at + piece.len()));
            at += piece.len();
        }
        drop(body);
        assert_eq!(at as u64, first + MIB);
        large += usize::from(allocated.took_large());
    }
    assert!(
        large <= READ_BUFFERS,
        "{large} of {READS} reads allocated a buffer of their own; the pool has {READ_BUFFERS}"
    );
}

/// Yields to the runtime until `done` holds: the reads of the test progress meanwhile.
async fn until(mut done: impl FnMut() -> bool) {
    while !done() {
        tokio::task::yield_now().await;
    }
}

/// Asserts that reads of a large object past what the pool holds, all at once, all finish with
/// the object's bytes: the reads that hold every buffer keep their bodies open, the six begun
/// then wait for buffers, each counted once on `/metricz`, and all of them finish once the first
/// reads end, with every buffer back in the pool.
#[tokio::test]
async fn reads_past_the_pool_wait_for_buffers_and_all_finish() {
    let dir = TestDir::under(std::env::temp_dir(), "cells-pool-waits");
    let rig = LargeRig::on_disk("cells-pool-waits", dir.path());
    let (g, bytes) = (generation(5), object(4 * MIB, 3));
    rig.stored("cas/waits", &bytes, g);
    let (_, _, served) = rig.read("cas/waits", None).await.unwrap();
    assert_eq!(served, bytes.to_vec());
    let mut holding = Vec::new();
    for _ in 0..READ_BUFFERS / LANE {
        let mut body = rig.open("cas/waits", None).await.unwrap().body;
        let first = body.next().await.unwrap().unwrap();
        assert_eq!(first, bytes.slice(..first.len()));
        holding.push((body, first));
    }
    let pool = &rig.large.buffers;
    assert_eq!((pool.in_use(), pool.waits()), (READ_BUFFERS, 0));
    let readers = futures::future::join_all((0..6).map(|_| rig.read("cas/waits", None)));
    let (read, ()) = tokio::join!(readers, async {
        until(|| pool.waits() == 6).await;
        assert_eq!(pool.in_use(), READ_BUFFERS);
        drop(holding);
    });
    for each in read {
        assert_eq!(each.unwrap().2, bytes.to_vec());
    }
    assert_eq!((pool.in_use(), pool.waits()), (0, 6));
    let metrics = rig.large.metrics();
    assert!(
        metrics.contains("\ntierstore_cache_read_buffer_waits_total 6\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("\ntierstore_cache_read_buffers_in_use 0\n"),
        "{metrics}"
    );
}
