//! The cut of a plan to the cache's budget.

use super::*;

fn plan(put_count: u32, miss_count: u32, objects: u32) -> Plan {
    Plan {
        put_count,
        miss_count,
        objects,
        readers: 16,
        hit_rounds: 4,
        object_bytes: 8 << 20,
    }
}

/// Asserts that a plan that fits is kept as it is, with no note.
#[test]
fn a_plan_that_fits_is_kept() {
    let (kept, notes) = plan(30, 30, 32).fit(1024).unwrap();
    assert_eq!(kept, plan(30, 30, 32));
    assert!(notes.is_empty());
}

/// Asserts the order of the cuts for the cache a 1 GiB scratch gives (512 MiB, room for 51
/// objects): the PUTs and the misses are cut first, the larger one first, and the objects of the
/// 16-reader passes stay.
#[test]
fn the_puts_and_misses_are_cut_before_the_objects() {
    let (cut, notes) = plan(30, 30, 32).fit(512).unwrap();
    assert_eq!(cut, plan(9, 10, 32));
    assert_eq!(notes.len(), 2);
    assert_eq!(
        notes[0],
        "put-count cut from 30 to 9: the cache's budget of 512 MiB holds 51 objects of 8 MiB at 80%"
    );
    assert!(
        notes[1].starts_with("miss-count cut from 30 to 10: "),
        "{}",
        notes[1]
    );
}

/// Asserts that the objects are cut only once the PUTs and the misses are at their least (8
/// each), and then down to what the cache holds or to one for each reader at the least, and that a
/// count already under the least is not cut.
#[test]
fn the_objects_are_cut_last_and_to_the_readers() {
    let (cut, notes) = plan(30, 30, 32).fit(360).unwrap();
    assert_eq!(cut, plan(8, 8, 20));
    assert_eq!(notes.len(), 3);
    let (cut, _) = plan(30, 30, 32).fit(320).unwrap();
    assert_eq!(cut, plan(8, 8, 16));
    let (cut, notes) = plan(3, 30, 8).fit(200).unwrap();
    assert_eq!(cut, plan(3, 9, 8));
    assert_eq!(notes.len(), 1);
}

/// Asserts that a cache that cannot hold the least plan is refused, naming its budget, the room
/// and what the least plan takes.
#[test]
fn a_cache_that_holds_less_than_the_least_run_is_refused() {
    let refused = plan(30, 30, 32).fit(128).unwrap_err();
    assert_eq!(
        refused,
        "the scratch is too small: the cache's budget of 128 MiB holds 12 objects of 8 MiB at 80%, and the least run takes 32"
    );
}
