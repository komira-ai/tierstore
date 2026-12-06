//! The read path of a node across an update (`docs/design/one-service.md` section 3.2): the
//! instance that takes over opens the packs of the trees the instance it took over from served.
//!
//! Each instance has its own entry store over the one `packs-v2/` directory of the node, and an
//! entry is locked (`flock`) by the store that opened it. The instance taken over from lives on
//! while it drains, so a pack it still had open could not be opened by the successor until it
//! exited. The two instances here are two providers, each with its trees served from a read path
//! of its own over one directory; the hand-over is its `ready` step as the conversation runs it
//! (`handoff/offer.rs`): the cache of the instance taken over from hands its writes over
//! (`LocalCache::hand_writes`), and the successor serves once those have ended
//! (`LocalCache::writes_ended`, which `written` waits for).

use std::sync::Arc;

use tierstore_fetch_api::entry::{Entry as _, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_journal::FileKind;
use tierstore_list::TreeListL2;

use super::ProviderError;
use super::testing::{READ_ONLY, Rig, source};
use crate::TreeDigest;
use crate::server::handoff::testing::within;
use crate::server::local_cache::served::ServeError;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::trees::TreesConfig;
use crate::server::local_cache::trees::testing::Bench;

/// A provider over a cache whose trees are served from `served`.
async fn rig_of(name: &str, served: &Arc<Served>) -> Rig {
    Rig::served_by(name, TreesConfig::default(), |cache| {
        assert!(cache.serve_trees(served.trees.clone()));
        Arc::clone(served)
    })
    .await
}

/// The pack of the tree served at the place of the source `index` of `run`.
fn pack_at(served: &Served, run: &str, index: u32) -> PackId {
    let session = served
        .trees
        .at(&Rig::place_of(run, index))
        .unwrap_or_else(|| panic!("no tree is served for {run}"));
    let tree = session
        .tree()
        .unwrap_or_else(|| panic!("{run} is not mounted"));
    tree.image().packs()[0].id.clone()
}

/// Asserts that a tree mounted by the first instance, whose pack the first had open, is mounted by
/// the second once the first has handed its writes over: the second's `Mount` is answered with the
/// tree's directory, through a session that holds the pack in the second's store, not
/// `UNAVAILABLE` "the tree could not be opened: tree pack 0: the server refused open-pack of ...:
/// UnknownPack"; and the first holds no entry of the pack any more. Catches a successor that cannot
/// open a pack until the instance it took over from has exited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_hand_over_the_second_instance_mounts_a_tree_whose_pack_the_first_had_open() {
    let first_served = Arc::new(Served::new("prov-handed-first-served", 1 << 30, 1 << 40));
    let first = rig_of("prov-handed-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    assert!(first_served.store.entry(&pack).is_some());

    let cache = &first.bench.rig.cache;
    cache.hand_writes();
    within("the first instance's writes end", cache.writes_ended()).await;

    let second_served = Arc::new(first_served.beside(1 << 30, 1 << 40));
    let second = rig_of("prov-handed-second", &second_served).await;
    assert_eq!(second.key, first.key, "both instances mount one tree");
    second
        .provider
        .prepare(source("js.2", 0), &second.key, READ_ONLY)
        .expect("prepared");
    match second.provider.mount(source("js.2", 0)).await {
        Ok(path) => assert_eq!(path, Rig::path_of("js.2", 0)),
        Err(why) => panic!("the second instance did not mount the tree: {why:?}"),
    }
    assert_eq!(pack_at(&second_served, "js.2", 0), pack);
    let held = second_served
        .store
        .entry(&pack)
        .map(|entry| entry.holders());
    assert_eq!(held, Some(1), "the second's session holds the pack");
    assert!(
        first_served.store.entry(&pack).is_none(),
        "the first let the pack go"
    );
}

/// Asserts that the second instance takes a tree the first placed over into its read path, with
/// no `Prepare` of its own, as the first open of one of its files does: the tree's L2 sidecar is
/// read, the source is held with a session that holds the tree's pack in the second's store, and
/// a second take-over finds that session rather than opening another. Catches a successor that
/// cannot read the files of a tree placed before the update (each open `EIO`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_hand_over_the_second_instance_takes_over_a_tree_the_first_placed() {
    let first_served = Arc::new(Served::new("prov-adopt-first-served", 1 << 30, 1 << 40));
    let first = rig_of("prov-adopt-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    hand_over(&first).await;

    let second_served = Arc::new(first_served.beside(1 << 30, 1 << 40));
    let second = rig_of("prov-adopt-second", &second_served).await;
    let path = Rig::place_of("js.1", 0);
    assert!(
        !second_served.trees.holds(&path),
        "the second prepared nothing"
    );
    let digest = crate::tree_list_digest(&second.key).expect("a digest");
    let cache = &second.bench.rig.cache;
    let session = cache.adopt_served(&path, digest).await.expect("taken over");
    assert!(second_served.trees.holds(&path));
    assert_eq!(pack_at(&second_served, "js.1", 0), pack);
    let held = second_served
        .store
        .entry(&pack)
        .map(|entry| entry.holders());
    assert_eq!(held, Some(1), "the second's session holds the pack");
    let again = cache.adopt_served(&path, digest).await.expect("taken over");
    assert!(Arc::ptr_eq(&session, &again), "the open session is found");
}

/// Asserts that a tree that cannot be taken over is refused with words that say why, and leaves
/// the source unknown to the read path: a tree whose L2 sidecar the store does not have; a tree
/// on the instance that handed its trees over (which opens none); and any tree of a cache with no
/// read path. Catches a take-over that serves a tree it has no list of, or that opens a pack the
/// successor now holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_that_cannot_be_taken_over_is_refused_with_why() {
    let served = Arc::new(Served::new("prov-adopt-refused-served", 1 << 30, 1 << 40));
    let rig = rig_of("prov-adopt-refused", &served).await;
    let cache = &rig.bench.rig.cache;
    let path = Rig::place_of("js.1", 0);
    let stray = TreeDigest::from_bytes([7; 32]);
    let key = cache.config().content_addressed.cell_index_key(&stray);
    let Err(missing) = TreeListL2::<Vec<u8>>::open_sidecar(None, stray.as_bytes()) else {
        panic!("no sidecar is opened");
    };
    let Err(refused) = cache.adopt_served(&path, stray).await else {
        panic!("a tree with no sidecar is taken over");
    };
    assert_eq!(
        refused.to_string(),
        format!("the L2 sidecar {key} is refused: {missing}")
    );
    assert!(!served.trees.holds(&path), "nothing is known of it");

    rig.mounted("js.1", 0).await;
    hand_over(&rig).await;
    let digest = crate::tree_list_digest(&rig.key).expect("a digest");
    let Err(handed) = cache.adopt_served(&path, digest).await else {
        panic!("a tree is taken over after the hand-over");
    };
    assert_eq!(
        handed.to_string(),
        "the trees are handed over to the instance that took over this one"
    );
    assert!(served.store.packs().is_empty(), "nothing was opened again");

    let bare = Bench::with("prov-adopt-bare", TreesConfig::default()).await;
    let Err(none) = bare.rig.cache.adopt_served(&path, digest).await else {
        panic!("a cache with no read path takes a tree over");
    };
    assert_eq!(
        none.to_string(),
        "the cache serves no tree from the read path"
    );
}

/// Hands the trees of `rig`'s cache over, as the `ready` step of the hand-over does, and waits
/// until its writes have ended, as `written` does.
async fn hand_over(rig: &Rig) {
    let cache = &rig.bench.rig.cache;
    cache.hand_writes();
    within("the first instance's writes end", cache.writes_ended()).await;
}

/// The answer to a `Mount` of the source `index` of `run` of `rig`'s tree, prepared first.
async fn mount_of(rig: &Rig, run: &str) -> Result<std::path::PathBuf, ProviderError> {
    if let Err(why) = rig.provider.prepare(source(run, 0), &rig.key, READ_ONLY) {
        panic!("{run} is not prepared: {why:?}");
    }
    rig.provider.mount(source(run, 0)).await
}

/// Asserts that once the first instance has handed its trees over, it opens no session of a
/// tree any more: the session it had is gone, its store holds no entry, an open of the tree it
/// still knows is refused `Handed` (whose words a `Mount` would be answered `UNAVAILABLE` with)
/// and opens no entry; a second hand-over changes nothing. Catches an instance taken over from
/// that opens, and so locks, a pack again after it let it go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_hand_over_the_first_instance_opens_no_tree_again() {
    let served = Arc::new(Served::new("prov-handed-again-served", 1 << 30, 1 << 40));
    let rig = rig_of("prov-handed-again", &served).await;
    rig.mounted("js.1", 0).await;
    hand_over(&rig).await;
    let path = Rig::place_of("js.1", 0);
    assert!(served.trees.holds(&path), "the source is still known");
    assert!(served.trees.at(&path).is_none(), "no session is kept");
    assert!(served.store.packs().is_empty());
    let digest = crate::tree_list_digest(&rig.key).expect("a digest");
    let Err(refused) = served.trees.open(&digest).await else {
        panic!("a tree is opened after the hand-over");
    };
    assert!(matches!(refused, ServeError::Handed), "{refused:?}");
    assert_eq!(
        refused.to_string(),
        "the trees are handed over to the instance that took over this one"
    );
    assert!(served.store.packs().is_empty(), "nothing was opened again");
    served.trees.hand_over();
    assert!(
        !served.trees.letting_go(),
        "a second hand-over lets nothing go"
    );
}

/// Asserts that an entry still in use when the first instance hands over (here a reference the
/// test keeps, as a fill under way keeps one) stays locked: the second instance's `Mount` is
/// answered `UNAVAILABLE` with the `open-pack` refusal, and once the use has ended and a let-go
/// has run (the evictor's pass runs one), the next `Mount` of the second instance mounts the tree.
/// Catches a let-go that unlocks an entry still in use, or a successor that never retries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_in_use_at_the_hand_over_is_let_go_once_its_use_has_ended() {
    let first_served = Arc::new(Served::new(
        "prov-handed-busy-first-served",
        1 << 30,
        1 << 40,
    ));
    let first = rig_of("prov-handed-busy-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    let in_use = first_served.store.entry(&pack).expect("the pack's entry");
    hand_over(&first).await;
    assert_eq!(first_served.store.packs(), vec![pack.clone()]);

    let second_served = Arc::new(first_served.beside(1 << 30, 1 << 40));
    let second = rig_of("prov-handed-busy-second", &second_served).await;
    let Err(ProviderError::Unavailable(why)) = mount_of(&second, "js.2").await else {
        panic!("a pack still in use by the first is not opened by the second");
    };
    assert_eq!(
        why,
        format!(
            "the tree could not be opened: tree pack 0: the server refused open-pack of {pack:?}: UnknownPack"
        )
    );
    drop(in_use);
    assert_eq!(first_served.trees.let_go(), 1);
    assert_eq!(first_served.trees.let_go(), 0, "nothing is left to let go");
    let mounted = second.provider.mount(source("js.2", 0)).await;
    assert_eq!(mounted, Ok(Rig::path_of("js.2", 0)));
}

/// Asserts that an entry still in use at the hand-over, whose journal cannot be folded at the
/// later let-go that lets it go (a directory where its new snapshot would be written), is let go
/// all the same, as a crash leaves it, and the second instance mounts the tree. Catches a let-go
/// that keeps an entry locked because its close failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_whose_close_fails_is_let_go_all_the_same() {
    let first_served = Arc::new(Served::new(
        "prov-handed-fold-first-served",
        1 << 30,
        1 << 40,
    ));
    let first = rig_of("prov-handed-fold-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    let blocker = first_served
        .store
        .entry(&pack)
        .expect("the pack's entry")
        .path(FileKind::SnapshotTemp);
    std::fs::create_dir(&blocker).expect("a directory");
    std::fs::write(blocker.join("x"), b"x").expect("a file in it");
    let in_use = first_served.store.entry(&pack).expect("the pack's entry");
    hand_over(&first).await;
    assert_eq!(first_served.store.packs(), vec![pack.clone()]);
    drop(in_use);
    assert_eq!(
        first_served.trees.let_go(),
        0,
        "the failed close is reported as none"
    );
    assert!(first_served.store.packs().is_empty());
    std::fs::remove_dir_all(&blocker).expect("removed");

    let second_served = Arc::new(first_served.beside(1 << 30, 1 << 40));
    let second = rig_of("prov-handed-fold-second", &second_served).await;
    assert_eq!(mount_of(&second, "js.2").await, Ok(Rig::path_of("js.2", 0)));
}

/// Asserts that an entry with cells published and not yet committed when the first instance hands
/// over is committed and let go by the hand-over, even when the committer's last round was taken at
/// the end of its clock (`commit_due(u64::MAX)`, after which the clock makes no round due again):
/// the second instance mounts the tree. Catches a let-go whose commit waits for a round to be due,
/// which leaves the committer holding the entry, and its lock with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_with_cells_not_committed_is_committed_and_let_go_at_the_hand_over() {
    let first_served = Arc::new(Served::new(
        "prov-handed-dirty-first-served",
        1 << 30,
        1 << 40,
    ));
    let first = rig_of("prov-handed-dirty-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    {
        let entry: std::sync::Arc<dyn tierstore_fetch_api::entry::Entry> =
            first_served.store.entry(&pack).expect("the pack's entry");
        let committer = &first_served.committer;
        committer.published(&entry, 0);
        assert!(
            committer.commit_due(u64::MAX).is_some(),
            "a round at the clock's end"
        );
        committer.published(&entry, 1);
        assert_eq!(committer.dirty(), 1);
    }
    hand_over(&first).await;
    assert_eq!(
        first_served.committer.dirty(),
        0,
        "committed at the hand-over"
    );
    assert!(first_served.store.packs().is_empty(), "and let go");

    let second_served = Arc::new(first_served.beside(1 << 30, 1 << 40));
    let second = rig_of("prov-handed-dirty-second", &second_served).await;
    assert_eq!(mount_of(&second, "js.2").await, Ok(Rig::path_of("js.2", 0)));
}

/// Asserts that the hand-over lets the first instance's entries go without folding their
/// journals: the snapshot of the entry of the pack the first had open is the one it had before the
/// hand-over (a fold writes the next one, by write, `fdatasync`, rename and a directory `fsync`, and
/// then resets the journal with another `fdatasync`), so the let-go costs the close of the entry's
/// files and no write or sync; and the second instance, whose open of the pack replays what the
/// journal holds, mounts the tree. Catches a let-go that folds every entry it lets go, one after
/// the other while `written` waits for it, which kept a successor read-only for minutes on a node
/// with sixteen thousand entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hand_over_lets_the_entries_go_without_folding_their_journals() {
    let first_served = Arc::new(Served::new(
        "prov-handed-unfolded-first-served",
        1 << 30,
        1 << 40,
    ));
    let first = rig_of("prov-handed-unfolded-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    let snapshot = first_served
        .store
        .entry(&pack)
        .expect("the pack's entry")
        .path(FileKind::Snapshot);
    let before = std::fs::read(&snapshot).ok();
    hand_over(&first).await;
    assert!(first_served.store.packs().is_empty(), "the entry is let go");
    assert_eq!(
        std::fs::read(&snapshot).ok(),
        before,
        "the entry's journal is not folded"
    );

    let second_served = Arc::new(first_served.beside(1 << 30, 1 << 40));
    let second = rig_of("prov-handed-unfolded-second", &second_served).await;
    assert_eq!(mount_of(&second, "js.2").await, Ok(Rig::path_of("js.2", 0)));
    assert_eq!(pack_at(&second_served, "js.2", 0), pack);
}
