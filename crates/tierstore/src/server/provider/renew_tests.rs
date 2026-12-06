//! A `Mount` of a placed source renews its placement's lease, on the cache's clock, which only the
//! test moves: a placement mounted again before its lease ends lasts `trees.ttl_max` from that
//! `Mount`, though nothing attached it in between, and one nobody mounts again ends `trees.ttl_max`
//! after its `Prepare`. A `Mount` after a restart of the process renews the placement it finds by
//! the source's path; one on a node that does not hold the lock of its cache answers the directory
//! and leaves the lease. A person's `tierstore mount` names the agent `tierstore-mount`, whose
//! sources an agent's `Sweep` leaves alone.

use std::path::{Path, PathBuf};

use tierstore_trees_api::provider::v1::Source;

use super::Provider;
use super::testing::{AGENT, MOUNT, READ_ONLY, Rig, attempt_of, settings, source};
use crate::server::local_cache::trees::testing::Bench;
use crate::server::local_cache::trees::{PlacementId, SweepReport, TreeStore};

/// The lease of a placement the tests' provider makes: its `ttl`, `trees.ttl_max` of a node.
const LEASE_MS: u64 = 3600 * 1000;

/// The agent a person's `tierstore mount` names.
const PERSON: &str = "tierstore-mount";

/// The run a person's `tierstore mount` names for a path: `path.` and 32 hex digits.
const PERSON_RUN: &str = "path.0123456789abcdef0123456789abcdef";

/// The source of a person's `tierstore mount`.
fn person() -> Option<Source> {
    Some(Source {
        agent: PERSON.to_owned(),
        run: PERSON_RUN.to_owned(),
        index: 0,
        attempt: 0,
    })
}

/// The path under the mount where the person's source is placed.
fn person_place() -> String {
    format!(
        "mount-provider/{}/{}/0",
        hex::encode(PERSON),
        hex::encode(PERSON_RUN)
    )
}

/// The placement at `place`, a path under the mount, in `store`.
fn placement_at(store: &TreeStore, place: &str) -> Option<PlacementId> {
    store
        .locate_fs(place)
        .filter(|located| located.path.is_empty())
        .map(|located| located.placement)
}

/// When the lease of the placement at `place` ends.
fn lease_end(store: &TreeStore, place: &str) -> u64 {
    let id = placement_at(store, place).expect("placed");
    store.placement(&id).expect("alive").expires_ms
}

/// Asserts that a placement mounted again two thirds into its lease, with nothing attached to it
/// in between, is the same placement still placed a lease and more after its `Prepare`: the
/// `Mount` moved its lease to a lease from that `Mount`, which ends at exactly that time, and the
/// placement then goes. A second `Mount` past the first lease renews it again from its own time.
/// Catches a `Mount` that answers the directory and leaves the lease of the `Prepare`, which ends
/// an idle person's mount at `trees.ttl_max` however often it renews.
#[tokio::test]
async fn a_placement_mounted_again_before_its_lease_ends_is_placed_past_ttl_max() {
    let rig = Rig::new("prov-renew").await;
    let (store, clock) = (&rig.bench.store, &rig.bench.rig.clock);
    let place = Rig::place_of("js.1", 0);
    let prepared = clock.now();
    rig.mounted("js.1", 0).await;
    let id = placement_at(store, &place).expect("placed");
    assert_eq!(lease_end(store, &place), prepared + LEASE_MS);

    clock.advance(LEASE_MS * 2 / 3);
    let renewed = clock.now();
    let again = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(again, Ok(Rig::path_of("js.1", 0)));
    let info = store.placement(&id).expect("alive");
    assert_eq!((info.attachments, info.reads), (0, 0), "idle");
    assert_eq!(info.created_ms, prepared);
    assert_eq!(info.expires_ms, renewed + LEASE_MS);

    clock.advance(LEASE_MS * 2 / 3);
    assert!(clock.now() > prepared + LEASE_MS);
    assert_eq!(store.sweep(), SweepReport::default());
    assert_eq!(placement_at(store, &place), Some(id.clone()));
    assert!(store.resolve(&id, "bin/tool").is_ok());

    clock.set(renewed + LEASE_MS - 1);
    assert_eq!(placement_at(store, &place), Some(id.clone()));
    let later = clock.now();
    let third = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(third, Ok(Rig::path_of("js.1", 0)));
    assert_eq!(lease_end(store, &place), later + LEASE_MS);

    clock.set(later + LEASE_MS - 1);
    assert_eq!(placement_at(store, &place), Some(id.clone()));
    clock.advance(1);
    assert_eq!(placement_at(store, &place), None);
    assert_eq!(store.placement(&id), None);
}

/// Asserts that a placement nobody mounts again ends at `trees.ttl_max` from its `Prepare`, as
/// before: placed a millisecond before, gone at that time, and taken by the next sweep with its
/// tree. Catches a renewal made by anything but a `Mount` (the store's sweep, a lookup).
#[tokio::test]
async fn a_placement_nobody_mounts_again_ends_at_ttl_max_from_its_prepare() {
    let rig = Rig::new("prov-renew-none").await;
    let (store, clock) = (&rig.bench.store, &rig.bench.rig.clock);
    let place = Rig::place_of("js.1", 0);
    let prepared = clock.now();
    rig.mounted("js.1", 0).await;
    let id = placement_at(store, &place).expect("placed");
    assert_eq!(lease_end(store, &place), prepared + LEASE_MS);

    clock.set(prepared + LEASE_MS - 1);
    assert_eq!(store.sweep(), SweepReport::default());
    assert_eq!(placement_at(store, &place), Some(id.clone()));
    assert_eq!(lease_end(store, &place), prepared + LEASE_MS);
    clock.advance(1);
    assert_eq!(placement_at(store, &place), None);
    assert_eq!(
        store.sweep(),
        SweepReport {
            placements: 1,
            trees: 1
        }
    );
}

/// Asserts that after a restart of the process (a provider with an empty table over the same
/// store) a `Mount` renews the placement it finds at the source's path, and that a `Mount` of an
/// attempt of a source placed without one renews that placement, the one it answers. Catches a
/// renewal made only for the sources this process prepared, which ends a person's mount at
/// `trees.ttl_max` once the node was restarted under it.
#[tokio::test]
async fn a_mount_after_a_restart_renews_the_placement_it_finds() {
    let rig = Rig::new("prov-renew-restart").await;
    let (store, clock) = (&rig.bench.store, &rig.bench.rig.clock);
    rig.mounted("js.1", 0).await;
    let restarted = Provider::with(
        store.clone(),
        (rig.bench.rig.cache.clone(), rig.served.trees.clone()),
        settings(),
    );

    clock.advance(LEASE_MS * 2 / 3);
    let first = clock.now();
    let answer = restarted.mount(source("js.1", 0)).await;
    assert_eq!(answer, Ok(Rig::path_of("js.1", 0)));
    assert_eq!(
        lease_end(store, &Rig::place_of("js.1", 0)),
        first + LEASE_MS
    );

    clock.advance(LEASE_MS * 2 / 3);
    let second = clock.now();
    let answer = restarted.mount(attempt_of("js.1", 0, 3)).await;
    assert_eq!(answer, Ok(Rig::path_of("js.1", 0)));
    assert_eq!(
        lease_end(store, &Rig::place_of("js.1", 0)),
        second + LEASE_MS
    );
}

/// Asserts that a `Mount` on a node whose cache does not hold the lock of its directory (as a new
/// instance during a hand-over) still answers the source's directory, and leaves the lease as it
/// was: the store may not change its files, and the next `Mount` renews it. Catches a renewal the
/// store refused that fails the `Mount`, which a hand-over would turn into a failed start.
#[tokio::test]
async fn a_mount_on_a_node_without_the_lock_answers_and_leaves_the_lease() {
    let rig = Rig::new("prov-renew-ro").await;
    let (store, clock) = (&rig.bench.store, &rig.bench.rig.clock);
    let prepared = clock.now();
    rig.mounted("js.1", 0).await;
    let holder = rig.bench.rig.locked();
    let waiting = rig.bench.rig.locked();
    let provider = Provider::with(
        Bench::reopen(waiting.clone()),
        (waiting, rig.served.trees.clone()),
        settings(),
    );

    clock.advance(LEASE_MS / 2);
    let answer = provider.mount(source("js.1", 0)).await;
    assert_eq!(answer, Ok(Rig::path_of("js.1", 0)));
    assert_eq!(
        lease_end(store, &Rig::place_of("js.1", 0)),
        prepared + LEASE_MS
    );
    drop(holder);
}

/// Asserts that a `Sweep` by an agent that keeps nothing releases its own source and leaves the
/// source of the agent `tierstore-mount` (a person's mount) placed and mounted, both from the
/// table of this process and, after a restart, from the placements under the agent's path; and
/// that the person's source is answered at its own path. Catches a sweep that releases sources
/// beyond the agent it names.
#[tokio::test]
async fn a_sweep_by_an_agent_leaves_the_sources_of_tierstore_mount_alone() {
    let rig = Rig::new("prov-renew-sweep").await;
    let store = &rig.bench.store;
    rig.provider
        .prepare(person(), &rig.key, READ_ONLY)
        .expect("prepared");
    let path = rig.provider.mount(person()).await;
    assert_eq!(path, Ok(Path::new(MOUNT).join(person_place())));
    rig.mounted("js.1", 0).await;

    assert_eq!(rig.provider.sweep(AGENT, &[], &[]), Ok(1));
    assert_eq!(placement_at(store, &Rig::place_of("js.1", 0)), None);
    assert!(placement_at(store, &person_place()).is_some());
    let mounted: Result<PathBuf, _> = rig.provider.mount(person()).await;
    assert_eq!(mounted, Ok(Path::new(MOUNT).join(person_place())));

    rig.mounted("js.2", 0).await;
    let restarted = Provider::with(
        store.clone(),
        (rig.bench.rig.cache.clone(), rig.served.trees.clone()),
        settings(),
    );
    assert_eq!(restarted.sweep(AGENT, &[], &[]), Ok(1));
    assert_eq!(placement_at(store, &Rig::place_of("js.2", 0)), None);
    assert!(placement_at(store, &person_place()).is_some());
    let mounted = restarted.mount(person()).await;
    assert_eq!(mounted, Ok(Path::new(MOUNT).join(person_place())));
}
