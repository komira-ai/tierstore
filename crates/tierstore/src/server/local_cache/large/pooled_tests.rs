//! The buffers the S3 front reads present cells into: a run of reads of cells already on disk
//! allocates no buffer of its own past the pool's.

use futures::StreamExt as _;
use tierstore_testkit::dir::TestDir;

use super::testing::{LargeRig, MIB, READ_BUFFERS, generation, object, span};
use crate::server::allocations_testing::Allocated;

/// The reads of the run.
const READS: u64 = 1000;

/// Asserts that 1,000 reads of 1 MiB (one whole cell each) of an object whose cells are all on
/// disk give the object's bytes, and that at most [`READ_BUFFERS`] of them, the size of the
/// pool, allocate 512 KiB or more on the heap: the others take a buffer the pool already has.
#[tokio::test]
async fn reads_of_cells_on_disk_allocate_at_most_the_pools_buffers() {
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
