//! The buffers of the replies to FUSE's READ of a file of the cache: a run of reads allocates no
//! buffer of its own past the pool's, and READs past the pool's size wait for a buffer and all
//! finish.

use std::sync::Arc;

use crate::server::allocations_testing::{Allocated, alone};
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Built, READ_BUFFERS, Rig, file, open_cached};

const RUN: &str = "run-1";

/// 1 MiB.
const MIB: usize = 1 << 20;

/// The reads of the run.
const READS: usize = 1000;

/// A rig whose one tree, attached, holds `huge.bin` (inode index 1), `bytes`.
fn holding(name: &str, bytes: &[u8]) -> Rig {
    let rig = Rig::new(name, Built::of(vec![("huge.bin", file(bytes))]));
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.core.attach(&root, RUN).unwrap();
    rig
}

/// Four MiB of bytes that differ from one MiB to the next.
fn four_mib() -> Vec<u8> {
    (0..4 * MIB)
        .map(|i| ((i % 251) ^ (i >> 20)) as u8)
        .collect()
}

/// Asserts that 1,000 READs of 1 MiB of an open file of the cache give its bytes, and that at
/// most [`READ_BUFFERS`] of them, the size of the pool, allocate 512 KiB or more on the heap: the
/// others reply from a buffer the pool already has.
/// The READs run alone in a child process ([`counted_fuse_reads`]), so that no other test's
/// allocations are counted.
#[test]
fn fuse_reads_allocate_at_most_the_pools_buffers() {
    alone(module_path!(), "counted_fuse_reads");
}

/// The body of [`fuse_reads_allocate_at_most_the_pools_buffers`].
#[test]
#[ignore = "it counts the process's allocations, so it runs alone in a process of its own, started by fuse_reads_allocate_at_most_the_pools_buffers"]
fn counted_fuse_reads() {
    let bytes = four_mib();
    let rig = holding("tfs-pooled", &bytes);
    let fh = open_cached(&rig.core, ino::of(1, 1), false).unwrap();
    let mut allocated = Allocated::now();
    let mut large = 0;
    for read in 0..READS {
        let at = (read % 4) * MIB;
        let reply = rig.core.read(fh, at as u64, MIB as u32).unwrap();
        assert_eq!(reply[..], bytes[at..at + MIB]);
        drop(reply);
        large += usize::from(allocated.took_large());
    }
    assert!(
        large <= READ_BUFFERS,
        "{large} of {READS} reads allocated a buffer of their own; the pool has {READ_BUFFERS}"
    );
}

/// Asserts that READs past the pool's size, on threads of their own as the kernel's requests are
/// served, all finish with the file's bytes: while replies not yet sent hold every buffer, the
/// six READs begun then wait, each counted once, in the core and in the families the mount
/// reports to the node; once those replies are dropped every READ finishes, and every buffer is
/// back in the pool.
#[test]
fn reads_past_the_pool_wait_for_a_buffer_and_all_finish() {
    let bytes = Arc::new(four_mib());
    let rig = holding("tfs-pool-waits", &bytes);
    let fh = open_cached(&rig.core, ino::of(1, 1), false).unwrap();
    let held: Vec<_> = (0..READ_BUFFERS)
        .map(|_| rig.core.read(fh, 0, 16).unwrap())
        .collect();
    let pool = &rig.core.read_buffers;
    assert_eq!((pool.in_use(), pool.waits()), (READ_BUFFERS, 0));
    let readers: Vec<_> = (0..6)
        .map(|n| {
            let (core, bytes) = (Arc::clone(&rig.core), Arc::clone(&bytes));
            std::thread::spawn(move || {
                let at = (n % 4) * MIB;
                let reply = core.read(fh, at as u64, MIB as u32).unwrap();
                reply[..] == bytes[at..at + MIB]
            })
        })
        .collect();
    while pool.waits() < 6 {
        std::thread::yield_now();
    }
    assert_eq!(pool.in_use(), READ_BUFFERS);
    drop(held);
    for reader in readers {
        assert!(reader.join().unwrap());
    }
    assert_eq!((pool.in_use(), pool.waits()), (0, 6));
    rig.core.report_bounds();
    let metrics = rig.node.metrics();
    for line in [
        "tierstore_fs_read_buffer_waits_total{mount=\"mount-1\"} 6",
        "tierstore_fs_read_buffers_in_use{mount=\"mount-1\"} 0",
    ] {
        assert!(
            metrics.lines().any(|seen| seen == line),
            "{line}\n{metrics}"
        );
    }
}
