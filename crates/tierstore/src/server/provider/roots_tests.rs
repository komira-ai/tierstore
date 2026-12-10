//! A mount keeps a tree with a time to live (`docs/design/trees-for-users.md`, section 5.2): the
//! provider writes the root `<lease end>` of a tree whose roots are all times at its `Prepare` and
//! at each renewal of its placement, on the cache's clock, which only the test moves, over a store
//! held in memory. A tree with no root, or with a root `never`, gets none; a tree past its expiry
//! is refused at its `Prepare` and gets none; a failed write at `Prepare` fails it, and a failed
//! write at a renewal is tried again while the `Mount` answers.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use super::roots::{FIRST_WAIT, Lifetime, look, prepared, renewed};
use super::testing::{READ_ONLY, Rig, list_of, node_bounds, source, unavailable};
use super::{DEFAULT_FETCH_TIMEOUT, Provider, ProviderError};
use crate::server::local_cache::testing::TURNS;
use crate::server::local_cache::trees::{PlacementId, TreeStore};
use crate::{Backend as _, Error, Op, RecordingSleeper, Sleeper, TreeDigest, tree_list_digest};

/// The lease of a placement the tests' provider makes: its `ttl`, `trees.ttl_max` of a node.
const LEASE_MS: u64 = 3600 * 1000;

/// A minute, in milliseconds.
const MINUTE_MS: u64 = 60 * 1000;

/// The time the tests begin at, in milliseconds since the Unix epoch: a time of this release, so
/// that a root before it has a time to be at.
const T0: u64 = 1_798_000_000_000;

/// How long past its expiry a collection still keeps a tree (section 5.2): an hour.
const COLLECTION_GRACE_MS: u64 = 60 * MINUTE_MS;

/// A provider over a cache that takes writes, its tries waiting on `sleeper`, at [`T0`].
async fn rig(name: &str, sleeper: &Arc<RecordingSleeper>) -> Rig {
    let rig = Rig::writing(name, Arc::clone(sleeper) as _).await;
    rig.bench.rig.clock.set(T0);
    rig
}

/// The id of the tree whose list is at `key`.
fn id_of(key: &str) -> TreeDigest {
    tree_list_digest(key).expect("a tree list key")
}

/// The folder of the roots of tree `id`.
fn prefix(id: &TreeDigest) -> String {
    format!("cas/roots/{id}/")
}

/// The name of the root that keeps a tree until `at`.
fn name(at: u64) -> String {
    format!("{at:020}")
}

/// The key of the root `at` of tree `id`.
fn root(id: &TreeDigest, at: u64) -> String {
    format!("{}{}", prefix(id), name(at))
}

/// Puts the root `name` of tree `id` in the store, as `tree put` writes one.
async fn put_root(rig: &Rig, id: &TreeDigest, name: &str) {
    rig.bench
        .rig
        .put(&format!("{}{name}", prefix(id)), b"")
        .await;
}

/// The names of the roots of tree `id` in the store, read without the provider's cache.
async fn roots(rig: &Rig, id: &TreeDigest) -> BTreeSet<String> {
    let under = prefix(id);
    let listed = rig.bench.rig.tamper.memory.list(&under).await;
    let listed = listed.expect("a listing");
    let names = listed
        .into_iter()
        .map(|object| object.key[under.len()..].to_owned());
    names.collect()
}

/// Waits until the store holds an object at `key`.
async fn appears(rig: &Rig, key: &str) {
    for _ in 0..TURNS {
        if rig.bench.rig.tamper.memory.head(key).await.is_ok() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("after {TURNS} turns of the scheduler, {key} was never written");
}

/// Whether a collection at `now` keeps a tree whose roots are `names`, by the rule of section 5.2:
/// a tree with no root, with a root `never`, or with a root not more than an hour past, is in use.
fn in_use(names: &BTreeSet<String>, now: u64) -> bool {
    names.is_empty()
        || names.iter().any(|name| match name.as_str() {
            "never" => true,
            time => time.parse::<u64>().expect("a time") + COLLECTION_GRACE_MS >= now,
        })
}

/// The placement of the source `index` of `run`.
fn placement_of(rig: &Rig, run: &str, index: u32) -> Option<PlacementId> {
    rig.bench
        .store
        .locate_fs(&Rig::place_of(run, index))
        .filter(|located| located.path.is_empty())
        .map(|located| located.placement)
}

/// Asserts that a tree put with the root `now + 30m`, prepared and then mounted again every third
/// of a lease for three hours, gets the root of its lease end at its `Prepare` (before the `Mount`
/// answers) and at each renewal, so that a collection three hours on keeps it, every object of it
/// still in the store, where the put's root alone would have let it go. Catches a mount that writes
/// no root (the tree is collectable an hour after its put's expiry while it is mounted), one that
/// writes it only at `Prepare`, and a root that is not the lease end.
#[tokio::test]
async fn a_tree_with_a_time_to_live_gets_a_root_at_prepare_and_each_renewal_for_three_hours() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-ttl", &sleeper).await;
    let (id, clock) = (id_of(&rig.key), &rig.bench.rig.clock);
    put_root(&rig, &id, &name(T0 + 30 * MINUTE_MS)).await;

    rig.prepared("js.1", 0);
    let mounted = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(mounted, Ok(Rig::path_of("js.1", 0)));
    let mut expected = BTreeSet::from([name(T0 + 30 * MINUTE_MS), name(T0 + LEASE_MS)]);
    assert_eq!(roots(&rig, &id).await, expected, "the root of Prepare");

    for _ in 0..9 {
        clock.advance(LEASE_MS / 3);
        let again = rig.provider.mount(source("js.1", 0)).await;
        assert_eq!(again, Ok(Rig::path_of("js.1", 0)));
        let end = clock.now() + LEASE_MS;
        appears(&rig, &root(&id, end)).await;
        expected.insert(name(end));
    }

    let now = clock.now();
    assert_eq!(now, T0 + 3 * LEASE_MS);
    let found = roots(&rig, &id).await;
    assert_eq!(found, expected);
    assert!(found.contains(&name(now + LEASE_MS)));
    assert!(in_use(&found, now), "a collection at now + 3h keeps it");
    let put_alone = BTreeSet::from([name(T0 + 30 * MINUTE_MS)]);
    assert!(!in_use(&put_alone, now), "the put's root alone lets it go");
    let memory = &rig.bench.rig.tamper.memory;
    let objects = [
        rig.key.clone(),
        super::testing::sidecar_key_of(&rig.key),
        rig.bench.pack.key.clone(),
    ];
    for key in objects {
        assert!(memory.head(&key).await.is_ok(), "{key} is in the store");
    }
    assert_eq!(sleeper.asked(), Vec::<Duration>::new());
}

/// Asserts that a tree whose roots include `never`, and a tree with no root, are mounted and
/// renewed and get no root, and that a renewal of either writes none. Catches a mount that gives
/// a tree kept until it is deleted a time to live, or one kept by having no root a root that would
/// let it be collected.
#[tokio::test]
async fn a_tree_rooted_never_and_a_tree_with_no_root_get_no_root() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-never", &sleeper).await;
    let clock = &rig.bench.rig.clock;
    let never = id_of(&rig.key);
    put_root(&rig, &never, &name(T0 + 30 * MINUTE_MS)).await;
    put_root(&rig, &never, "never").await;
    let mut other = list_of(&rig.bench.pack);
    other.entries.retain(|entry| entry.path != "zero");
    let rootless_key = rig.put_list_v2(&other).await;
    let rootless = id_of(&rootless_key);

    rig.prepared("js.1", 0);
    rig.provider
        .prepare(source("js.2", 0), &rootless_key, READ_ONLY)
        .expect("prepared");
    for (run, round) in [("js.1", 0), ("js.2", 0), ("js.1", 1), ("js.2", 1)] {
        clock.advance(round * LEASE_MS / 3);
        let mounted = rig.provider.mount(source(run, 0)).await;
        assert_eq!(mounted, Ok(Rig::path_of(run, 0)));
    }
    for run in ["js.1", "js.2"] {
        let placement = placement_of(&rig, run, 0).expect("placed");
        renewed(&rig.provider.shared, &placement, clock.now() + LEASE_MS).await;
    }

    let kept = BTreeSet::from(["never".to_owned(), name(T0 + 30 * MINUTE_MS)]);
    assert_eq!(roots(&rig, &never).await, kept);
    assert_eq!(roots(&rig, &rootless).await, BTreeSet::new());
    assert_eq!(sleeper.asked(), Vec::<Duration>::new());
}

/// Asserts that a tree whose every root is past is refused at its `Prepare` with `tree <id> has
/// expired`, is not placed, and gets no root. Catches a node that brings an expired tree back,
/// which a collection may be deleting.
#[tokio::test]
async fn a_tree_past_its_expiry_is_refused_at_prepare_and_gets_no_root() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-expired", &sleeper).await;
    let id = id_of(&rig.key);
    put_root(&rig, &id, &name(T0 - 2 * LEASE_MS)).await;
    put_root(&rig, &id, &name(T0 - 1)).await;

    rig.prepared("js.1", 0);
    let mounted = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(
        mounted,
        Err(ProviderError::Refused(format!("tree {id} has expired")))
    );
    assert_eq!(placement_of(&rig, "js.1", 0), None);
    let left = BTreeSet::from([name(T0 - 2 * LEASE_MS), name(T0 - 1)]);
    assert_eq!(roots(&rig, &id).await, left);
}

/// Asserts that a tree whose largest root is exactly now is not yet past, whatever its other roots
/// say: it is mounted, and gets the root of its lease end. Catches an expiry judged on the smallest
/// root, or a root of now taken as past.
#[tokio::test]
async fn a_tree_whose_largest_root_is_now_is_mounted_and_gets_a_root() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-now", &sleeper).await;
    let id = id_of(&rig.key);
    put_root(&rig, &id, &name(T0 - LEASE_MS)).await;
    put_root(&rig, &id, &name(T0)).await;

    rig.prepared("js.1", 0);
    let mounted = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(mounted, Ok(Rig::path_of("js.1", 0)));
    let found = BTreeSet::from([name(T0 - LEASE_MS), name(T0), name(T0 + LEASE_MS)]);
    assert_eq!(roots(&rig, &id).await, found);
}

/// Asserts that a root write that fails at `Prepare` fails the preparation: the `Mount` answers
/// `UNAVAILABLE` naming the root, the tree is not left placed, and no root is written; the next
/// `Mount` prepares it again, writes the root and answers the directory. Catches a tree with a
/// time to live mounted without a root that covers its lease.
#[tokio::test]
async fn a_failed_root_write_at_prepare_fails_the_prepare() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-prepare-fails", &sleeper).await;
    let id = id_of(&rig.key);
    put_root(&rig, &id, &name(T0 + 30 * MINUTE_MS)).await;
    let key = root(&id, T0 + LEASE_MS);
    let refused = Error::Unavailable("the store is down".to_owned());
    rig.bench.rig.upstream.fail_next_on(Op::Put, &key, refused);

    rig.prepared("js.1", 0);
    let failed = rig.provider.mount(source("js.1", 0)).await;
    let why = unavailable(failed.expect_err("the Prepare failed"));
    assert!(
        why.starts_with(&format!("the root {key} was not written: ")),
        "{why}"
    );
    assert_eq!(placement_of(&rig, "js.1", 0), None);
    let put_alone = BTreeSet::from([name(T0 + 30 * MINUTE_MS)]);
    assert_eq!(roots(&rig, &id).await, put_alone);

    let mounted = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(mounted, Ok(Rig::path_of("js.1", 0)));
    assert!(roots(&rig, &id).await.contains(&name(T0 + LEASE_MS)));
}

/// Asserts that a listing of the roots that fails at `Prepare` fails the preparation, which places
/// nothing, and that the next `Mount` prepares it again and writes the root. Catches a tree taken
/// as having no root (kept without one) when its roots could not be read.
#[tokio::test]
async fn a_failed_listing_of_the_roots_at_prepare_fails_the_prepare() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-list-fails", &sleeper).await;
    let id = id_of(&rig.key);
    put_root(&rig, &id, &name(T0 + 30 * MINUTE_MS)).await;
    let refused = Error::Unavailable("the store is down".to_owned());
    rig.bench
        .rig
        .upstream
        .fail_next_on(Op::List, &prefix(&id), refused);

    rig.prepared("js.1", 0);
    let failed = rig.provider.mount(source("js.1", 0)).await;
    let why = unavailable(failed.expect_err("the Prepare failed"));
    let listed = format!("the roots {} were not listed: ", prefix(&id));
    assert!(why.starts_with(&listed), "{why}");
    assert_eq!(placement_of(&rig, "js.1", 0), None);

    let mounted = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(mounted, Ok(Rig::path_of("js.1", 0)));
    assert!(roots(&rig, &id).await.contains(&name(T0 + LEASE_MS)));
}

/// Asserts that a renewal whose listing of the roots and then whose root write fail answers the
/// `Mount` with the directory all the same, and tries again, after a wait of [`FIRST_WAIT`] and
/// then of twice it, until the root is written. Catches a failed write at a renewal that fails the
/// `Mount`, or that is not tried again, leaving the tree with only the root of the renewal before.
#[tokio::test]
async fn a_failed_root_write_at_a_renewal_is_tried_again_and_the_mount_answers() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-renew-fails", &sleeper).await;
    let (id, clock) = (id_of(&rig.key), &rig.bench.rig.clock);
    put_root(&rig, &id, &name(T0 + 30 * MINUTE_MS)).await;
    rig.mounted("js.1", 0).await;
    // That `Mount`'s lease ends where the `Prepare`'s root does: it wrote and listed nothing.
    let upstream = &rig.bench.rig.upstream;
    assert_eq!(upstream.calls_on(Op::List, &prefix(&id)), 1);
    clock.advance(LEASE_MS / 3);
    let end = clock.now() + LEASE_MS;
    let down = || Error::Unavailable("the store is down".to_owned());
    upstream.fail_next_on(Op::List, &prefix(&id), down());
    upstream.fail_next_on(Op::Put, &root(&id, end), down());

    let again = rig.provider.mount(source("js.1", 0)).await;
    assert_eq!(again, Ok(Rig::path_of("js.1", 0)));
    appears(&rig, &root(&id, end)).await;
    assert_eq!(sleeper.asked(), vec![FIRST_WAIT, FIRST_WAIT * 2]);
    assert_eq!(upstream.calls_on(Op::List, &prefix(&id)), 4);
}

/// Asserts that after a restart of the process (a provider with an empty table over the same
/// store), a `Mount` that renews the placement it finds reads the tree's roots and writes the root
/// of its new lease end. Catches roots written only for the sources this process prepared, which
/// lets a person's tree expire under a mount once the node was restarted.
#[tokio::test]
async fn a_mount_after_a_restart_writes_the_root_of_a_tree_with_a_time_to_live() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-restart", &sleeper).await;
    let (id, clock) = (id_of(&rig.key), &rig.bench.rig.clock);
    put_root(&rig, &id, &name(T0 + 30 * MINUTE_MS)).await;
    rig.mounted("js.1", 0).await;
    let (store, cache) = (rig.bench.store.clone(), rig.bench.rig.cache.clone());
    let restarted = Provider::with_sleeper(store, cache, super::testing::settings(), sleeper);

    clock.advance(LEASE_MS / 3);
    let answer = restarted.mount(source("js.1", 0)).await;
    assert_eq!(answer, Ok(Rig::path_of("js.1", 0)));
    appears(&rig, &root(&id, clock.now() + LEASE_MS)).await;
}

/// Asserts that a renewal of a tree that was deleted while it was mounted (`tree delete` wrote the
/// root of the time 0 and deleted the others) writes no root, and waits for nothing. Catches a node
/// that brings a deleted tree back by renewing its mount.
#[tokio::test]
async fn a_renewal_of_a_tree_deleted_while_mounted_writes_no_root() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-deleted", &sleeper).await;
    let (id, clock) = (id_of(&rig.key), &rig.bench.rig.clock);
    put_root(&rig, &id, &name(T0 + 30 * MINUTE_MS)).await;
    rig.mounted("js.1", 0).await;
    put_root(&rig, &id, &name(0)).await;
    for name in roots(&rig, &id).await {
        if name != self::name(0) {
            let key = format!("{}{name}", prefix(&id));
            rig.bench
                .rig
                .tamper
                .memory
                .delete(&key)
                .await
                .expect("a delete");
        }
    }

    clock.advance(LEASE_MS / 3);
    let placement = placement_of(&rig, "js.1", 0).expect("placed");
    renewed(&rig.provider.shared, &placement, clock.now() + LEASE_MS).await;
    assert_eq!(roots(&rig, &id).await, BTreeSet::from([name(0)]));
    assert_eq!(sleeper.asked(), Vec::<Duration>::new());
}

/// A sleeper that records the waits it is asked for and, at the first, releases a placement, as a
/// `Release` of the source while a renewal waits to try its root again.
struct Releasing {
    store: TreeStore,
    placement: PlacementId,
    asked: Mutex<Vec<Duration>>,
}

#[async_trait]
impl Sleeper for Releasing {
    async fn sleep(&self, duration: Duration) {
        self.asked.lock().expect("the waits").push(duration);
        let _ = self.store.release_now(&self.placement);
    }
}

/// Asserts that a renewal whose root write fails is not tried again once the placement is gone
/// (released while it waited): the root would keep nothing, and it is not written. Catches tries
/// that go on for a mount that ended.
#[tokio::test]
async fn a_failed_root_write_is_not_tried_again_once_the_placement_is_gone() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-gone", &sleeper).await;
    let (id, clock) = (id_of(&rig.key), &rig.bench.rig.clock);
    put_root(&rig, &id, &name(T0 + 30 * MINUTE_MS)).await;
    rig.mounted("js.1", 0).await;
    let placement = placement_of(&rig, "js.1", 0).expect("placed");
    clock.advance(LEASE_MS / 3);
    let end = clock.now() + LEASE_MS;
    let down = Error::Unavailable("the store is down".to_owned());
    rig.bench
        .rig
        .upstream
        .fail_next_on(Op::Put, &root(&id, end), down);
    let releasing = Arc::new(Releasing {
        store: rig.bench.store.clone(),
        placement: placement.clone(),
        asked: Mutex::new(Vec::new()),
    });
    let (store, cache) = (rig.bench.store.clone(), rig.bench.rig.cache.clone());
    let settings = super::testing::settings();
    let provider = Provider::with_sleeper(store, cache, settings, Arc::clone(&releasing) as _);

    renewed(&provider.shared, &placement, end).await;
    assert_eq!(
        *releasing.asked.lock().expect("the waits"),
        vec![FIRST_WAIT]
    );
    assert_eq!(rig.bench.store.placement(&placement), None);
    assert!(!roots(&rig, &id).await.contains(&name(end)));
}

/// Asserts that a listing of the roots, and a root write, that the store answers only past a
/// node's fetch timeout (each a second past 60 s, on a paused clock that the store's waits move)
/// are not cut: the listing says what the roots say, and the root is written. Catches a
/// preparation whose call of the store is cut while the store is still answering it, so that a
/// node whose store is slow fails every start whose tree has a time to live.
#[tokio::test(start_paused = true)]
async fn a_listing_of_the_roots_or_a_root_write_slower_than_the_fetch_timeout_completes() {
    let sleeper = Arc::new(RecordingSleeper::new());
    let rig = rig("prov-roots-slow", &sleeper).await;
    let id = id_of(&rig.key);
    let expiry = T0 + 30 * MINUTE_MS;
    put_root(&rig, &id, &name(expiry)).await;
    let upstream = &rig.bench.rig.upstream;
    let slower = DEFAULT_FETCH_TIMEOUT + Duration::from_secs(1);
    upstream.set_delay(Op::List, Some(slower));
    upstream.set_delay(Op::Put, Some(slower));
    let mut settings = super::testing::settings();
    node_bounds(&mut settings);
    let (store, cache) = (rig.bench.store.clone(), rig.bench.rig.cache.clone());
    let provider = Provider::with_sleeper(store, cache, settings, sleeper as _);

    let looked = look(&provider.shared, &id).await;
    assert_eq!(looked, Ok(Lifetime::Until(expiry)));
    let end = T0 + LEASE_MS;
    assert_eq!(prepared(&provider.shared, &id, expiry, end).await, Ok(()));
    assert!(roots(&rig, &id).await.contains(&name(end)));
}
