//! The buffers of the replies to FUSE's READ of a file of the cache: a run of reads allocates no
//! buffer of its own past the pool's.

use crate::server::allocations_testing::Allocated;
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
    (0..4 * MIB).map(|i| ((i % 251) ^ (i >> 20)) as u8).collect()
}

/// Asserts that 1,000 READs of 1 MiB of an open file of the cache give its bytes, and that at
/// most [`READ_BUFFERS`] of them, the size of the pool, allocate 512 KiB or more on the heap: the
/// others reply from a buffer the pool already has.
#[test]
fn fuse_reads_allocate_at_most_the_pools_buffers() {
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
