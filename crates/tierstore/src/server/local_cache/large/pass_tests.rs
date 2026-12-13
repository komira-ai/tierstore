//! The evictor's pass of the read path (`pass.rs`), kept out of `stack.rs`: the start's file
//! stays short of the cap of 1000 lines with room for what the start gains, and the pass is read
//! where it is changed.

/// Asserts that `stack.rs` is under 900 lines: the evictor's pass, its eviction, its target and
/// the room it makes for a writer live in `pass.rs`. Catches a pass moved back into the start's
/// file, which would leave it with no room under the cap of 1000 lines.
#[test]
fn stack_rs_is_under_900_lines() {
    let lines = include_str!("stack.rs").lines().count();
    assert!(lines < 900, "stack.rs has {lines} lines");
}
