//! The heap one directory the kernel is told of takes in the put directory, measured: the
//! constant the bound of the directories is derived with (`server/limits_tables.rs`) is it.

use super::super::super::testing::SpaceRig;
use super::super::dirs_tests::walk;
use crate::server::allocations_testing::{Allocated, alone, assert_measured};
use crate::server::runtime::limits::tables::PUT_DIR_HEAP_BYTES;

/// The new directories told of while the heap is counted: with the three above them, past 4,096,
/// so that a table that grows by doubling has grown last at the end of the count.
const DIRS: u64 = 4_100;

/// Asserts that the heap a new directory of a job takes in the put directory, told of by a
/// lookup of its name as the kernel makes it, is [`PUT_DIR_HEAP_BYTES`] (rounded up to the next 8
/// bytes at most an eighth above it): the measure the bound of the directories is derived with,
/// not a guess. The count runs alone in a child process ([`counted_put_dirs`]). Catches a cost the
/// directories' table grew past, which would let the table fill more of the memory than its part.
#[test]
fn put_directory_costs_its_measured_bytes() {
    alone(module_path!(), "counted_put_dirs");
}

/// The body of [`put_directory_costs_its_measured_bytes`]: [`DIRS`] directories of a job's shape,
/// `cas/b/<64 hex>/<32 hex>`, each looked up once under the build's directory.
#[test]
#[ignore = "it counts the process's allocations, so it runs alone in a process of its own, started by put_directory_costs_its_measured_bytes"]
fn counted_put_dirs() {
    let rig = SpaceRig::new("tfs-put-dir-cost");
    let build = walk(&rig.space, &format!("cas/b/{}", "b".repeat(64)));
    let nonces: Vec<String> = (0..DIRS).map(|n| format!("{n:032x}")).collect();
    let mut counted = Allocated::now();
    for nonce in &nonces {
        let attr = rig.space.lookup(build, nonce).unwrap().unwrap();
        assert!(attr.dir, "{nonce}");
    }
    let kept = counted.kept();
    assert_measured(
        "directory of the put directory",
        kept / DIRS,
        PUT_DIR_HEAP_BYTES,
    );
}
