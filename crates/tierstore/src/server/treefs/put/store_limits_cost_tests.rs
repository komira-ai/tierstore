//! The heap one committed name takes in the put directory's store, measured: the constant the
//! bound of the committed names is derived with (`server/limits_tables.rs`) is it.

use super::super::commit::PutOutcome;
use super::super::testing::{Rig, commit, dir, staged};
use crate::server::allocations_testing::{Allocated, alone, assert_measured};
use crate::server::runtime::limits::tables::COMMITTED_NAME_BYTES;

/// The names committed while the heap is counted: past 4,096, so that a table that grows by
/// doubling has grown last at the end of the count.
const NAMES: u64 = 4_097;

/// Asserts that the heap one committed name of a job's directory takes in the store, once its
/// staged file is committed, is [`COMMITTED_NAME_BYTES`] (rounded up to the next 8 bytes at most
/// an eighth above it): the measure the bound of the committed names is derived with, not a
/// guess. The count runs alone in a child process ([`counted_committed_names`]). Catches a cost the
/// store's tables grew past.
#[test]
fn committed_name_costs_its_measured_bytes() {
    alone(module_path!(), "counted_committed_names");
}

/// The body of [`committed_name_costs_its_measured_bytes`]: [`NAMES`] names of 14 bytes
/// (`obj-<8 digits>.o`) in a job's directory, `cas/b/<64 hex>/<32 hex>`, each staged and
/// committed; one committed before the count, so that the directory's own entries are not counted.
#[test]
#[ignore = "it counts the process's allocations, so it runs alone in a process of its own, started by committed_name_costs_its_measured_bytes"]
fn counted_committed_names() {
    let rig = Rig::new("tfs-put-committed-cost");
    let store = rig.open();
    let out = dir(&format!("cas/b/{}/{}", "b".repeat(64), "n".repeat(32)));
    staged(&store, &out, "first.part", b"1");
    commit(&store, &out, "first.part", "first", PutOutcome::Created).unwrap();
    let names: Vec<(String, String)> = (0..NAMES)
        .map(|n| (format!("obj-{n:08}.o.part"), format!("obj-{n:08}.o")))
        .collect();
    let mut counted = Allocated::now();
    for (part, name) in &names {
        staged(&store, &out, part, b"x");
        commit(&store, &out, part, name, PutOutcome::Created).unwrap();
    }
    let kept = counted.kept();
    assert_measured(
        "committed name of the put directory",
        kept / NAMES,
        COMMITTED_NAME_BYTES,
    );
}
