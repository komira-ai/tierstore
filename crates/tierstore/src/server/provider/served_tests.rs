//! The trees the provider serves from the read path (`serving.rs`, `local_cache::served`): Prepare
//! through the planner, one hold on every pack of a tree until its last source is released,
//! nothing ensured or held by Prepare with `trees.prepare_prefetch = "none"`, the admission's
//! refusals, a session that could not be opened (answered `UNAVAILABLE` and opened again),
//! `launch_before_ready_total`, and the first touches of a served tree
//! (`first_touch_total{ready}`, `first_read_seconds`).

use std::sync::Arc;

use tierstore_entry::inproc::FDS_PER_ENTRY;
use tierstore_evict::ReserveError;
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{CellRun, Class, PackId};
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_limits::{Refusal, Resource, Why};
use tierstore_metrics::labels::AdmissionReason;
use tierstore_tree::ReadStep;

use super::ProviderError;
use super::testing::{Rig, source};
use crate::server::local_cache::served::testing::{Served, read};
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::{PreparePrefetch, TreesConfig};

/// A provider over a cache that serves its trees from a read path with a fake engine, whose
/// budget is `budget` bytes on a device with `free` bytes free, over a tree store of `config`.
async fn served_rig(name: &str, config: TreesConfig, budget: u64, free: u64) -> (Rig, Served) {
    let rig = Rig::with(name, config, |_| {}).await;
    let served = Served::new(&format!("{name}-served"), budget, free);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    (rig, served)
}

/// The same, with room for every tree.
async fn roomy(name: &str) -> (Rig, Served) {
    served_rig(name, TreesConfig::default(), 1 << 30, 1 << 40).await
}

/// The holders of the entry of `pack`, none if no entry is open.
fn holders(served: &Served, pack: &PackId) -> u32 {
    served.store.entry(pack).map_or(0, |entry| entry.holders())
}

/// The size of the rig's pack, the only pack of its tree.
fn pack_size(rig: &Rig) -> u64 {
    rig.bench.pack.bytes().len() as u64
}

/// Sets the budget of the rig's tree lists to nothing, so that no preparation is admitted and none
/// places its tree until the budget it gives is set again: a node whose preparations are slow, as a
/// test sees it.
fn no_lists(rig: &Rig) -> u64 {
    let limits = rig.bench.store.limits();
    let budget = limits.row(Resource::TreeLists).budget;
    limits.set_budget(Resource::TreeLists, 0);
    budget
}

/// The refusal a `Mount` of a tree the admission refused is answered with.
fn refused(why: &ReserveError) -> Result<std::path::PathBuf, ProviderError> {
    Err(ProviderError::Unavailable(format!(
        "the cache cannot hold the tree: {why}"
    )))
}

/// Asserts that with the default `trees.prepare_prefetch`, Prepare opens the tree, holding every
/// pack of it once, and asks the planner's runs at class `prepare` for the tree's client, before the
/// `Mount` is answered; and that the release of the source ends the holds (the session's client
/// hangs up its lifeline).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_prefetch_every_pack_is_held_until_the_release_and_prepare_ensures_its_runs() {
    let (rig, served) = roomy("prov-served-held").await;
    rig.mounted("js.1", 0).await;
    let path = Rig::place_of("js.1", 0);
    let session = served.trees.at(&path).expect("the tree is served");
    let packs: Vec<PackId> = session
        .tree()
        .unwrap()
        .image()
        .packs()
        .iter()
        .map(|pack| pack.id.clone())
        .collect();
    assert_eq!(packs.len(), 1);
    assert_eq!(holders(&served, &packs[0]), 1);
    let ensures = served.engine.ensures();
    assert!(!ensures.is_empty());
    assert!(
        ensures
            .iter()
            .all(|e| e.class == Class::Prepare && e.pack == packs[0])
    );
    let client = ensures[0].client;
    assert!(ensures.iter().all(|e| e.client == client));
    assert_eq!(served.trees.reserved(), pack_size(&rig));
    drop(session);
    rig.provider.release(source("js.1", 0)).expect("released");
    assert!(served.trees.at(&path).is_none());
    served.trees.holders_ended().await;
    until("the holds end with the lifeline", || {
        holders(&served, &packs[0]) == 0
    })
    .await;
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that with `trees.prepare_prefetch = "none"` Prepare places the tree with no ensure and
/// no hold, and that the first `Mount` opens the tree (holding its packs) and still ensures
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_none_prepare_issues_no_ensure_and_takes_no_hold() {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    let (rig, served) = served_rig("prov-served-none", config, 1 << 30, 1 << 40).await;
    let budget = no_lists(&rig);
    rig.prepared("js.1", 0);
    let path = Rig::place_of("js.1", 0);
    assert!(
        !served.trees.holds(&path),
        "nothing is placed without the admission of its list"
    );
    rig.bench
        .store
        .limits()
        .set_budget(Resource::TreeLists, budget);
    rig.placed("js.1", 0).await;
    assert!(served.trees.holds(&path), "the read path holds the tree");
    assert!(served.trees.at(&path).is_none(), "no session");
    assert!(served.store.packs().is_empty(), "no pack opened");
    assert_eq!(served.trees.reserved(), 0);
    rig.provider
        .mount(source("js.1", 0))
        .await
        .expect("mounted");
    let session = served.trees.at(&path).expect("the mount opened the tree");
    let pack = session.tree().unwrap().image().packs()[0].id.clone();
    assert_eq!(holders(&served, &pack), 1);
    assert!(served.engine.ensures().is_empty());
}

/// Asserts that a second job on the same tree shares the first one's session, its one hold on
/// every pack and its reservation, and that the holds last until the last job is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_job_on_the_same_tree_shares_the_pack_holds() {
    let (rig, served) = roomy("prov-served-shared").await;
    rig.mounted("js.1", 0).await;
    rig.mounted("js.2", 0).await;
    let (one, two) = (Rig::place_of("js.1", 0), Rig::place_of("js.2", 0));
    let first = served.trees.at(&one).expect("served");
    assert!(Arc::ptr_eq(&first, &served.trees.at(&two).expect("served")));
    let pack = first.tree().unwrap().image().packs()[0].id.clone();
    drop(first);
    assert_eq!(holders(&served, &pack), 1);
    assert_eq!(served.trees.reserved(), pack_size(&rig));
    rig.provider.release(source("js.1", 0)).expect("released");
    assert!(served.trees.at(&two).is_some(), "the other job keeps it");
    assert_eq!(holders(&served, &pack), 1);
    rig.provider.release(source("js.2", 0)).expect("released");
    served.trees.holders_ended().await;
    until("the holds end with the last job", || {
        holders(&served, &pack) == 0
    })
    .await;
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that the preparation whose open made a session samples the parts of that open once
/// each on `/metricz` (the admission, the handshake's wait for the holder lock, the pack opens'
/// turn, the pack opens), beside the preparation's `open`, and that a second job on the same
/// tree, whose preparation finds the session made, samples its `open` and none of the parts.
/// Catches parts left unsampled, and the parts of one open counted for every source of its tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_parts_of_a_sessions_open_are_sampled_once_by_the_preparation_that_opened_it() {
    let (rig, _served) = roomy("prov-served-open-parts").await;
    let count = |step: &str| {
        let line = format!("tierstore_prepare_step_seconds_count{{step=\"{step}\"}} ");
        let metricz = rig.bench.rig.cache.metrics();
        let at = metricz.find(&line).expect("the step is shown") + line.len();
        metricz[at..].lines().next().map(str::to_owned)
    };
    let parts = ["open_admit", "open_holders", "open_turn", "open_packs"];
    rig.mounted("js.1", 0).await;
    assert_eq!(count("open").as_deref(), Some("1"));
    for part in parts {
        assert_eq!(count(part).as_deref(), Some("1"), "{part}");
    }
    rig.mounted("js.2", 0).await;
    assert_eq!(count("open").as_deref(), Some("2"));
    for part in parts {
        assert_eq!(count(part).as_deref(), Some("1"), "{part}: sampled once");
    }
}

/// Asserts that a tree whose holds need more than the held limit (the low mark, 0.8 of the
/// cache's budget, with nothing that cannot go) is refused `budget` at once, with the resource
/// manager's refusal of the bytes of its holds (`cache_disk`): the limit, what is held and in use,
/// and what was needed; the `Mount` answers `UNAVAILABLE` with it, and nothing is held. Catches a
/// tree admitted past the low mark, which a sweep could never bring back under it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_over_the_held_limit_is_refused_budget_with_the_cache_disk_numbers() {
    let rig = Rig::new("prov-served-held").await;
    let size = pack_size(&rig);
    drop(rig);
    let (rig, served) =
        served_rig("prov-served-held-2", TreesConfig::default(), size, 1 << 40).await;
    rig.prepared("js.1", 0);
    let refusal = Refusal {
        resource: Resource::CacheDisk,
        budget: size * 800 / 1000,
        held: 0,
        needed: size,
        in_use: 0,
        why: Why::Full,
    };
    assert_eq!(
        refusal.to_string(),
        format!(
            "cache_disk: budget {}, held 0 (0 in use), needed {size}: every item that holds it \
             is in use",
            size * 800 / 1000
        )
    );
    let why = ReserveError::Budget(refusal);
    assert_eq!(rig.provider.mount(source("js.1", 0)).await, refused(&why));
    // A `Mount` that found the preparation refused begins it again: one refusal or two.
    assert!(
        served
            .cache
            .admission_refusals_total
            .with(AdmissionReason::Budget)
            .get()
            >= 1
    );
    assert!(served.trees.at(&Rig::place_of("js.1", 0)).is_none());
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that a read of the tree that parks while the cells Prepare ensured are not all present
/// counts in `launch_before_ready_total`, that it goes to the engine as a wait of the tree's client
/// (a demand: the engine ranks it above Prepare's ensures), and that once Prepare's cells are
/// present a read is served with the file's bytes and a park no longer counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launch_before_ready_counts_a_read_before_prepare_finishes() {
    let (rig, served) = roomy("prov-served-launch").await;
    rig.mounted("js.1", 0).await;
    let session = served.trees.at(&Rig::place_of("js.1", 0)).expect("served");
    let tree = Arc::clone(session.tree().unwrap());
    let ReadStep::Park(_, wait) = read(&tree, "bin/tool") else {
        panic!("a read of a cell not present parks");
    };
    session.parked();
    assert_eq!(served.launched_before_ready(), 1);
    let pack = tree.image().packs()[0].id.clone();
    // The fake engine answers a wait it was not told to park as ready.
    tree.wait(&wait).await;
    let client = served.engine.ensures()[0].client;
    assert!(
        served
            .engine
            .waits()
            .iter()
            .any(|(p, _, j)| *p == pack && *j == client)
    );
    let entry = served.store.entry(&pack).expect("the pack's entry");
    let cells = entry.claim(CellRun { first: 0, count: 1 });
    for cell in cells {
        entry
            .publish(cell, rig.bench.pack.bytes())
            .expect("published");
    }
    session.parked();
    assert_eq!(served.launched_before_ready(), 1);
    // Prepare is done for good: a later park asks nothing of the entries.
    session.parked();
    assert_eq!(served.launched_before_ready(), 1);
    let ReadStep::Served(bytes) = read(&tree, "bin/tool") else {
        panic!("a read of present cells is served");
    };
    let (_, offset, size) = &rig.bench.pack.blobs[0];
    let at = usize::try_from(*offset).expect("an offset");
    let len = usize::try_from(*size).expect("a size");
    assert_eq!(bytes, rig.bench.pack.bytes()[at..at + len]);
}

/// Asserts that a served tree counts a first read of a cell not present in
/// `first_touch_total{ready="no"}` and samples nothing for it; that its first served read samples
/// `first_read_seconds` once with the clock's time since the provider's Prepare; and that a second
/// job on the tree, which shares its session, moves neither the Prepare's stamp nor adds a sample.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_served_read_of_a_tree_is_timed_from_its_prepare() {
    let (rig, served) = roomy("prov-served-first-read").await;
    served.clock.advance(1_000);
    rig.mounted("js.1", 0).await;
    let session = served.trees.at(&Rig::place_of("js.1", 0)).expect("served");
    let tree = Arc::clone(session.tree().unwrap());
    served.clock.advance(300);
    assert!(matches!(read(&tree, "bin/tool"), ReadStep::Park(..)));
    assert_eq!(served.touched(), ((0, 1), (0, 0.0)));
    served.publish_first(&tree, rig.bench.pack.bytes());
    served.clock.advance(200);
    assert!(matches!(read(&tree, "bin/tool"), ReadStep::Served(_)));
    assert_eq!(served.touched(), ((0, 1), (1, 0.5)));
    served.clock.advance(4_000);
    rig.mounted("js.2", 0).await;
    let shared = served.trees.at(&Rig::place_of("js.2", 0)).expect("served");
    assert!(Arc::ptr_eq(&session, &shared));
    assert!(matches!(read(&tree, "bin/tool"), ReadStep::Served(_)));
    assert_eq!(served.touched(), ((0, 1), (1, 0.5)));
}

/// Asserts that with `trees.prepare_prefetch = "none"`, where the first `Mount` opens the session,
/// the first served read is still timed from the Prepare, not the `Mount`, and a first read of a
/// present cell counts in `first_touch_total{ready="yes"}`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_none_the_first_read_is_timed_from_the_prepare_not_the_mount() {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    let (rig, served) = served_rig("prov-served-none-first", config, 1 << 30, 1 << 40).await;
    rig.prepared("js.1", 0);
    let path = Rig::place_of("js.1", 0);
    rig.placed("js.1", 0).await;
    served.clock.advance(400);
    rig.provider
        .mount(source("js.1", 0))
        .await
        .expect("mounted");
    let session = served.trees.at(&path).expect("served");
    let tree = Arc::clone(session.tree().unwrap());
    served.publish_first(&tree, rig.bench.pack.bytes());
    served.clock.advance(100);
    assert!(matches!(read(&tree, "bin/tool"), ReadStep::Served(_)));
    assert_eq!(served.touched(), ((1, 0), (1, 0.5)));
}

/// The pack of the rig's tree, the only one, and its size, as the tree's list names them.
#[expect(
    clippy::expect_used,
    reason = "a test helper: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]
fn pack_of(rig: &Rig) -> (PackId, u64) {
    let v2 = super::testing::list_of(&rig.bench.pack)
        .encode_v2()
        .expect("a list");
    let l2 = tierstore_list::TreeListL2::open(super::testing::sidecar_of(&rig.bench.pack, &v2))
        .expect("a sidecar");
    let record = l2.pack_record(0).expect("the pack's record");
    let pack = PackId {
        key: record.key,
        root: l2.pack_root(0).expect("the pack's root"),
    };
    (pack, record.pack_size)
}

/// The pack of the rig's tree, with an entry of it opened in the read path's store at another
/// size than the tree's list says: an open of the tree's session fails on it until it is removed.
#[expect(
    clippy::expect_used,
    reason = "a test helper: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]
fn unopenable(rig: &Rig, served: &Served) -> PackId {
    let (pack, size) = pack_of(rig);
    let spec = EntrySpec {
        pack: pack.clone(),
        size: size + 1,
    };
    served.store.open(&spec).expect("an entry of another size");
    pack
}

/// The count of `Mount`s and `Prepare`s answered `UNAVAILABLE` for `reason`, on the rig's
/// `/metricz`.
#[expect(
    clippy::expect_used,
    reason = "a test helper: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]
fn unavailable(rig: &Rig, reason: &str) -> String {
    let line = format!("tierstore_provider_unavailable_total{{reason=\"{reason}\"}} ");
    rig.bench
        .rig
        .cache
        .metrics()
        .lines()
        .find_map(|each| each.strip_prefix(&line).map(str::to_owned))
        .expect("the reason's line")
}

/// Asserts that the `Mount` of `run` is answered `UNAVAILABLE` because its tree's session could
/// not be opened, counted as `store_failed`, with no session of the tree.
async fn mount_is_unopened(rig: &Rig, served: &Served, run: &str) {
    let Err(ProviderError::Unavailable(why)) = rig.provider.mount(source(run, 0)).await else {
        panic!("a tree whose session cannot be opened is not mounted");
    };
    assert!(why.starts_with("the tree could not be opened: "), "{why}");
    assert_eq!(unavailable(rig, "store_failed"), "1");
    assert!(served.trees.at(&Rig::place_of(run, 0)).is_none());
}

/// Asserts that with the default `trees.prepare_prefetch`, a tree whose session cannot be opened
/// (a pack of it cannot be opened) is not mounted from a path with no session: the `Mount` is
/// answered `UNAVAILABLE` (`store_failed`), and once the pack can be opened, the next `Mount`
/// prepares the source again and is answered through the tree's session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_cannot_be_opened_is_unavailable_and_the_next_mount_prepares_it_again() {
    let (rig, served) = roomy("prov-served-unopened").await;
    let pack = unopenable(&rig, &served);
    rig.prepared("js.1", 0);
    mount_is_unopened(&rig, &served, "js.1").await;
    assert!(served.store.remove(&pack).expect("removed"));
    rig.provider
        .mount(source("js.1", 0))
        .await
        .expect("mounted");
    let session = served.trees.at(&Rig::place_of("js.1", 0)).expect("served");
    assert_eq!(
        holders(&served, &session.tree().unwrap().image().packs()[0].id),
        1
    );
    assert_eq!(unavailable(&rig, "store_failed"), "1");
}

/// Asserts that a tree whose mount needs more descriptors than the budget of the read path's store
/// holds with nothing else held (one entry's here, where the mount needs its one pack's entry's
/// and the mount client's two) is answered `UNAVAILABLE` (`store_failed`, a failure that may pass)
/// at once, with the words of the resource manager's refusal: the resource, its budget, what is
/// held and the whole mount's need; that it opens no entry of the tree; and that once the budget
/// holds the mount beside the entry in use, the next `Mount` opens the tree. Catches a mount that
/// opens its packs until the budget refuses one part way, and one that waits out its deadline for
/// room no release can give.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_beyond_the_descriptor_budget_is_unavailable_with_its_numbers_and_retried() {
    let rig = Rig::with("prov-served-full", TreesConfig::default(), |_| {}).await;
    let served = Served::entries_most("prov-served-full-served", 1 << 30, 1 << 40, 1);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    let other = EntrySpec {
        pack: PackId {
            key: tierstore_fetch_api::ids::PackKey("cas/other".to_owned()),
            root: tierstore_fetch_api::ids::PackRoot::Digest([1; 32]),
        },
        size: 1,
    };
    let _in_use = served.store.open(&other).expect("the entry in use");
    let (pack, _) = pack_of(&rig);
    rig.prepared("js.1", 0);
    let Err(ProviderError::Unavailable(why)) = rig.provider.mount(source("js.1", 0)).await else {
        panic!("a tree whose mount is beyond the budget is mounted");
    };
    let (budget, needed) = (FDS_PER_ENTRY, FDS_PER_ENTRY + 2);
    let head = format!(
        "the mount of the tree was not admitted: descriptors: budget {budget}, held {budget} ("
    );
    let tail = format!("in use), needed {needed}: every item that holds it is in use");
    assert!(why.starts_with(&head) && why.ends_with(&tail), "{why}");
    assert!(unavailable(&rig, "store_failed").parse::<u64>().unwrap() >= 1);
    assert_eq!(holders(&served, &pack), 0);
    let limits = served.store.limits();
    limits.set_budget(Resource::Descriptors, budget + needed);
    rig.provider
        .mount(source("js.1", 0))
        .await
        .expect("mounted");
    assert_eq!(holders(&served, &pack), 1);
}

/// Asserts that with `trees.prepare_prefetch = "none"`, a first `Mount` that cannot open the
/// tree's session is answered `UNAVAILABLE` (`store_failed`) and the source stays held by the read
/// path, so that the next `Mount`, once the pack can be opened, opens the session and is answered
/// through it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_none_a_first_mount_that_cannot_open_the_session_is_unavailable_and_tried_again() {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    let (rig, served) = served_rig("prov-served-none-unopened", config, 1 << 30, 1 << 40).await;
    let pack = unopenable(&rig, &served);
    rig.prepared("js.1", 0);
    let path = Rig::place_of("js.1", 0);
    rig.placed("js.1", 0).await;
    mount_is_unopened(&rig, &served, "js.1").await;
    assert!(served.trees.holds(&path), "the source stays held");
    assert!(served.store.remove(&pack).expect("removed"));
    rig.provider
        .mount(source("js.1", 0))
        .await
        .expect("mounted");
    let session = served.trees.at(&path).expect("the mount opened the tree");
    assert_eq!(
        holders(&served, &session.tree().unwrap().image().packs()[0].id),
        1
    );
    assert!(served.engine.ensures().is_empty());
}

/// Asserts that with `trees.prepare_prefetch = "none"` a tree the admission refuses is refused at
/// the first `Mount`, which opens its session, with the admission's reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_none_the_first_mount_answers_the_refusal_of_the_admission() {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    let (rig, served) = served_rig("prov-served-none-refused", config, 1, 1 << 40).await;
    rig.prepared("js.1", 0);
    let path = Rig::place_of("js.1", 0);
    rig.placed("js.1", 0).await;
    let why = ReserveError::Budget(Refusal {
        resource: Resource::CacheDisk,
        budget: 0,
        held: 0,
        needed: pack_size(&rig),
        in_use: 0,
        why: Why::Full,
    });
    assert_eq!(rig.provider.mount(source("js.1", 0)).await, refused(&why));
    assert!(served.trees.at(&path).is_none());
}

/// Asserts that a tree with no L2 sidecar, on a node that serves trees from its read path, is
/// placed and mounted as before, and is not served from the read path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_with_no_sidecar_is_not_served_from_the_read_path() {
    let (rig, served) = roomy("prov-served-no-sidecar").await;
    let key = rig
        .put_list(&super::testing::list_of(&rig.bench.pack))
        .await;
    rig.provider
        .prepare(source("js.1", 0), &key, super::testing::READ_ONLY)
        .expect("prepared");
    rig.provider
        .mount(source("js.1", 0))
        .await
        .expect("mounted");
    let path = Rig::place_of("js.1", 0);
    assert!(!served.trees.holds(&path));
    assert!(served.trees.at(&path).is_none());
    assert!(served.engine.ensures().is_empty());
}

/// Asserts the bookkeeping of the served trees at its edges: Prepare asks nothing a second time
/// of a session, nor of a tree no source holds; a source registered again with another tree
/// gives up the first, which goes once nobody holds it; a release of a source not known is
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_served_trees_ask_once_follow_a_source_to_its_new_tree_and_ignore_the_unknown() {
    let (rig, served) = roomy("prov-served-edges").await;
    rig.mounted("js.1", 0).await;
    let path = Rig::place_of("js.1", 0);
    let session = served.trees.at(&path).expect("served");
    let digest = crate::tree_list_digest(&rig.key).expect("a digest");
    let asked = served.engine.ensures().len();
    assert_eq!(served.trees.prepare(&digest, &session), 0);
    assert_eq!(served.engine.ensures().len(), asked);
    let other = crate::TreeDigest::from_bytes([7; 32]);
    assert_eq!(served.trees.prepare(&other, &session), 0);
    let mut list = super::testing::list_of(&rig.bench.pack);
    list.entries.truncate(1);
    let v2 = list.encode_v2().expect("a list");
    let l2 = tierstore_list::TreeListL2::open(super::testing::sidecar_of(&rig.bench.pack, &v2))
        .expect("a sidecar");
    let newer = crate::TreeDigest::of(&v2);
    served.trees.known(newer, &path, Arc::new(l2));
    assert!(matches!(
        served.trees.open(&digest).await,
        Err(crate::server::local_cache::served::ServeError::Unknown(_))
    ));
    assert!(
        served.trees.at(&path).is_none(),
        "the new tree has no session yet"
    );
    assert!(!served.trees.release("mount-provider/nobody/0"));
    assert!(served.trees.release(&path));
    assert!(!served.trees.holds(&path));
}

/// Asserts that a source registered again with the tree it already holds stays a holder of that
/// tree once (one release of the source ends the tree), and that the tree is known while it is
/// held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_registered_again_with_its_own_tree_holds_it_once() {
    let (rig, served) = roomy("prov-served-same-tree").await;
    let path = "mount-provider/again/0";
    let list = super::testing::list_of(&rig.bench.pack);
    let v2 = list.encode_v2().expect("a list");
    let l2 = tierstore_list::TreeListL2::open(super::testing::sidecar_of(&rig.bench.pack, &v2))
        .expect("a sidecar");
    let digest = crate::TreeDigest::of(&v2);
    let l2 = Arc::new(l2);
    served.trees.known(digest, path, l2.clone());
    served.trees.known(digest, path, l2);
    assert!(served.trees.holds(path));
    assert!(served.trees.release(path));
    assert!(!served.trees.holds(path));
    assert!(matches!(
        served.trees.open(&digest).await,
        Err(crate::server::local_cache::served::ServeError::Unknown(_))
    ));
}
