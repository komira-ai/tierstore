//! The renewal of a placement's lease, on the injected clock: it moves the end of the lease to the
//! time asked from now, at most `trees.ttl_max`, never earlier than it was; the placement's file
//! says so, so a restart keeps it; a placement that is not alive, or a store that may not change
//! its directory, is refused; a held placement whose lease ended is renewed; and a file that
//! cannot be written leaves the renewal in memory.

use std::time::Duration;

use super::files::{placement_file, placements_dir};
use super::testing::{Bench, fs_at};
use super::{LifeError, PlacementId, SweepReport};

const HOUR: u64 = 3600 * 1000;

/// The lease of a placement made with no `ttl`: `trees.ttl` of the default settings.
const TTL: u64 = 4 * HOUR;

/// A bench with the files of its tree filled and the tree placed at `jobs/1` with the default
/// lease, and the placement.
async fn placed(name: &str) -> (Bench, PlacementId) {
    let bench = Bench::new(name).await;
    bench.fill_all().await;
    let made = bench
        .store
        .create(bench.request(vec![fs_at("jobs/1")]))
        .unwrap();
    (bench, made.placement)
}

/// Hours, as a duration.
fn hours(count: u64) -> Duration {
    Duration::from_secs(count * 3600)
}

/// Asserts that a renewal three hours into a lease of four moves its end to four hours from the
/// renewal and answers that time, that the placement is then found past the end of its first
/// lease and not taken by a sweep, and that a store read again from the directory at that time
/// keeps it with the renewed lease. Catches a renewal kept only in memory, which a restart of the
/// node undoes, dropping a placement whose first lease had ended.
#[tokio::test]
async fn a_renewal_moves_the_lease_and_a_restart_keeps_it() {
    let (bench, id) = placed("trees-renew").await;
    let (store, clock) = (&bench.store, &bench.rig.clock);
    let made = clock.now();
    assert_eq!(store.placement(&id).unwrap().expires_ms, made + TTL);
    clock.advance(3 * HOUR);
    let renewed = clock.now();
    assert_eq!(store.renew(&id, hours(4)), Ok(renewed + TTL));
    assert_eq!(store.placement(&id).unwrap().expires_ms, renewed + TTL);

    clock.advance(2 * HOUR);
    assert!(clock.now() > made + TTL);
    assert_eq!(store.sweep(), SweepReport::default());
    assert!(store.locate_fs("jobs/1").is_some());
    let reopened = Bench::reopen(bench.rig.reopen());
    let info = reopened.placement(&id).expect("kept by the restart");
    assert_eq!(info.expires_ms, renewed + TTL);
    assert_eq!(info.created_ms, made);
}

/// Asserts that a renewal longer than `trees.ttl_max` is taken as that, and that a shorter
/// renewal after it leaves the later end. Catches a renewal that passes the node's longest lease,
/// or one that shortens a lease.
#[tokio::test]
async fn a_renewal_takes_at_most_ttl_max_and_never_shortens_a_lease() {
    let (bench, id) = placed("trees-renew-bounds").await;
    let (store, clock) = (&bench.store, &bench.rig.clock);
    let now = clock.now();
    let longest = 24 * HOUR;
    assert_eq!(store.renew(&id, hours(48)), Ok(now + longest));
    clock.advance(HOUR);
    assert_eq!(store.renew(&id, hours(1)), Ok(now + longest));
    assert_eq!(store.placement(&id).unwrap().expires_ms, now + longest);
}

/// Asserts that a renewal of a placement that was never made, that was released, or whose lease
/// ended with nothing holding it is refused as an unknown placement, and brings none of them
/// back. Catches a renewal that brings back a placement that has ended.
#[tokio::test]
async fn a_renewal_of_a_placement_that_is_not_alive_is_refused() {
    let (bench, id) = placed("trees-renew-gone").await;
    let (store, clock) = (&bench.store, &bench.rig.clock);
    let never = PlacementId::parse(&"cd".repeat(16)).unwrap();
    assert_eq!(
        store.renew(&never, hours(1)),
        Err(LifeError::UnknownPlacement)
    );

    let other = store.create(bench.request(vec![fs_at("jobs/2")])).unwrap();
    store.release(&other.placement).unwrap();
    assert_eq!(
        store.renew(&other.placement, hours(1)),
        Err(LifeError::UnknownPlacement)
    );
    assert!(store.locate_fs("jobs/2").is_none());

    clock.advance(TTL);
    assert_eq!(store.renew(&id, hours(1)), Err(LifeError::UnknownPlacement));
    assert!(store.locate_fs("jobs/1").is_none());
    assert_eq!(store.placement(&id), None);
}

/// Asserts that a placement whose lease ended while an attachment held it is renewed, and once
/// the attachment ends is kept by the renewed lease alone. Catches a renewal refused for a
/// placement the file system still holds, which then ends when the file system lets go.
#[tokio::test]
async fn a_held_placement_whose_lease_ended_is_renewed() {
    let (bench, id) = placed("trees-renew-held").await;
    let (store, clock) = (&bench.store, &bench.rig.clock);
    store.attach(&id, "run").unwrap();
    clock.advance(TTL + HOUR);
    let renewed = clock.now();
    assert_eq!(store.renew(&id, hours(4)), Ok(renewed + TTL));
    assert!(store.detach(&id, "run"));
    assert_eq!(store.placement(&id).unwrap().expires_ms, renewed + TTL);
    assert!(store.locate_fs("jobs/1").is_some());
}

/// Asserts that a store over a cache that does not hold the lock of its directory refuses a
/// renewal as read-only and leaves the lease. Catches a store that changes a lease, and writes a
/// placement's file, that another instance owns.
#[tokio::test]
async fn a_renewal_by_a_store_without_the_lock_is_refused() {
    let (bench, id) = placed("trees-renew-ro").await;
    let holder = bench.rig.locked();
    let waiting = Bench::reopen(bench.rig.locked());
    let before = waiting.placement(&id).unwrap().expires_ms;
    bench.rig.clock.advance(HOUR);
    assert_eq!(waiting.renew(&id, hours(4)), Err(LifeError::ReadOnly));
    assert_eq!(waiting.placement(&id).unwrap().expires_ms, before);
    drop(holder);
}

/// Asserts that a renewal whose placement file cannot be written (the directory of the
/// placements is gone, and a file is in its place) still renews the lease in memory and answers
/// its end. Catches a renewal lost because the file of a restart could not be written.
#[tokio::test]
async fn a_renewal_whose_file_cannot_be_written_renews_in_memory() {
    let (bench, id) = placed("trees-renew-unwritten").await;
    let (store, clock) = (&bench.store, &bench.rig.clock);
    let root = &bench.rig.config.path;
    std::fs::remove_dir_all(placements_dir(root)).unwrap();
    std::fs::write(placements_dir(root), b"not a directory").unwrap();
    clock.advance(HOUR);
    let renewed = clock.now();
    assert_eq!(store.renew(&id, hours(4)), Ok(renewed + TTL));
    assert_eq!(store.placement(&id).unwrap().expires_ms, renewed + TTL);
    assert!(!placement_file(root, &id).exists());
}
