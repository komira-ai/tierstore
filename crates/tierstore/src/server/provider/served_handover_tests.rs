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

use tierstore_fetch_api::entry::{Entry as _, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_journal::FileKind;

use super::ProviderError;
use super::testing::{READ_ONLY, Rig, source};
use crate::server::handoff::testing::within;
use crate::server::local_cache::served::ServeError;
use crate::server::local_cache::served::testing::Served;

/// A provider over a cache whose trees are served from `served`.
async fn rig_of(name: &str, served: &Served) -> Rig {
    let rig = Rig::new(name).await;
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    rig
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
/// HeldByOtherProcess: ..."; and the first holds no entry of the pack any more. Catches a
/// successor that cannot open a pack until the instance it took over from has exited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_hand_over_the_second_instance_mounts_a_tree_whose_pack_the_first_had_open() {
    let first_served = Served::new("prov-handed-first-served", 1 << 30, 1 << 40);
    let first = rig_of("prov-handed-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    assert!(first_served.store.entry(&pack).is_some());

    let cache = &first.bench.rig.cache;
    cache.hand_writes();
    within("the first instance's writes end", cache.writes_ended()).await;

    let second_served = first_served.beside(1 << 30, 1 << 40);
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
    let served = Served::new("prov-handed-again-served", 1 << 30, 1 << 40);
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
/// answered `UNAVAILABLE` with the `open-pack` refusal `HeldByOtherProcess` (the data file is
/// locked by the first: neither an I/O failure nor a pack that does not exist), and once the use
/// has ended and a let-go has run (the evictor's pass runs one), the next `Mount` of the second
/// instance mounts the tree.
/// Catches a let-go that unlocks an entry still in use, or a successor that never retries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_in_use_at_the_hand_over_is_let_go_once_its_use_has_ended() {
    let first_served = Served::new("prov-handed-busy-first-served", 1 << 30, 1 << 40);
    let first = rig_of("prov-handed-busy-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    let in_use = first_served.store.entry(&pack).expect("the pack's entry");
    hand_over(&first).await;
    assert_eq!(first_served.store.packs(), vec![pack.clone()]);

    let second_served = first_served.beside(1 << 30, 1 << 40);
    let second = rig_of("prov-handed-busy-second", &second_served).await;
    let Err(ProviderError::Unavailable(why)) = mount_of(&second, "js.2").await else {
        panic!("a pack still in use by the first is not opened by the second");
    };
    assert_eq!(
        why,
        format!(
            "the tree could not be opened: tree pack 0: the server refused open-pack of {pack:?}: \
             HeldByOtherProcess: another process holds the pack's entry in the server's store; ask \
             again once it lets go"
        )
    );
    drop(in_use);
    assert_eq!(first_served.trees.let_go(), 1);
    assert_eq!(first_served.trees.let_go(), 0, "nothing is left to let go");
    let mounted = second.provider.mount(source("js.2", 0)).await;
    assert_eq!(mounted, Ok(Rig::path_of("js.2", 0)));
}

/// Asserts that an entry still in use at the hand-over, whose journal could not be folded (a
/// directory where its new snapshot would be written), is let go by the later let-go all the same,
/// and counted: that let-go folds nothing, it drops the entry as a crash leaves it; the second
/// instance then mounts the tree. Catches a let-go that keeps an entry locked because a fold of
/// its journal failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_whose_close_fails_is_let_go_all_the_same() {
    let first_served = Served::new("prov-handed-fold-first-served", 1 << 30, 1 << 40);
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
    // A fold of the entry's journal would fail on the blocker: the let-go tries none.
    let in_use = first_served.store.entry(&pack).expect("the pack's entry");
    hand_over(&first).await;
    assert_eq!(first_served.store.packs(), vec![pack.clone()]);
    drop(in_use);
    assert_eq!(
        first_served.trees.let_go(),
        1,
        "dropped, with no fold tried"
    );
    assert!(first_served.store.packs().is_empty());
    std::fs::remove_dir_all(&blocker).expect("removed");

    let second_served = first_served.beside(1 << 30, 1 << 40);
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
    let first_served = Served::new("prov-handed-dirty-first-served", 1 << 30, 1 << 40);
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

    let second_served = first_served.beside(1 << 30, 1 << 40);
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
    let first_served = Served::new("prov-handed-unfolded-first-served", 1 << 30, 1 << 40);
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

    let second_served = first_served.beside(1 << 30, 1 << 40);
    let second = rig_of("prov-handed-unfolded-second", &second_served).await;
    assert_eq!(mount_of(&second, "js.2").await, Ok(Rig::path_of("js.2", 0)));
    assert_eq!(pack_at(&second_served, "js.2", 0), pack);
}

/// Asserts that the instance that takes over counts as room the entries the first one let go of at
/// the hand-over, once it took the write role, while the first still runs and is still the
/// evictor: on a device with no byte free, whose space the first's entries take, the second's
/// `Mount` of the tree is refused by its admission before its take ("the cache cannot hold the
/// tree", what its store counted being none of those entries), and after the take its store counts
/// what their files take and the `Mount` is admitted. Catches a successor whose admission counts
/// only what it opened or closed itself until the first instance exits, and refuses jobs
/// for want of space the cache could free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_its_take_the_second_instance_counts_what_the_first_let_go_of_as_room() {
    let first_served = Served::new("prov-handed-room-first-served", 1 << 30, 1 << 40);
    let first = rig_of("prov-handed-room-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let session = first_served
        .trees
        .at(&Rig::place_of("js.1", 0))
        .expect("the tree is served");
    let tree = std::sync::Arc::clone(session.tree().expect("mounted"));
    drop(session);
    first_served.publish_first(&tree, first.bench.pack.bytes());
    let needed: u64 = tree.image().packs().iter().map(|pack| pack.size).sum();
    drop(tree);
    hand_over(&first).await;
    assert!(first_served.store.packs().is_empty(), "the entry is let go");
    let left = first_served.store.closed_bytes();
    assert!(
        left >= needed,
        "{left} bytes on the volume, {needed} needed"
    );

    let second_served = first_served.beside(1 << 30, 0);
    let second = rig_of("prov-handed-room-second", &second_served).await;
    assert_eq!(
        mount_of(&second, "js.2").await,
        Err(ProviderError::Unavailable(format!(
            "the cache cannot hold the tree: 0 bytes held and {needed} bytes needed exceed the 0 \
             bytes the cache device can give"
        )))
    );
    second_served.trees.took_over();
    within("the take's count", second_served.trees.counted(1)).await;
    assert_eq!(second_served.store.closed_bytes(), left);
    assert_eq!(
        second.provider.mount(source("js.2", 0)).await,
        Ok(Rig::path_of("js.2", 0))
    );
}

/// Asserts that an entry still in use at the hand-over, which the second instance's open of its
/// pack is refused for (`HeldByOtherProcess`: the first holds its data file's lock), is let go
/// by the next let-go once its use has ended without a fold of its journal, as the hand-over's own
/// let-go drops the entries: its snapshot is the one it had, and the second instance then mounts
/// the tree. Catches a let-go after the hand-over that folds each entry it lets go, one after the
/// other (a snapshot written and synced each), so that each entry not reached yet stays locked,
/// and the successor's opens of the packs of a tree of thousands of entries are refused one pack
/// further on each try, until the last fold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_in_use_at_the_hand_over_is_let_go_after_it_without_a_fold() {
    let first_served = Served::new("prov-handed-nofold-first-served", 1 << 30, 1 << 40);
    let first = rig_of("prov-handed-nofold-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    let in_use = first_served.store.entry(&pack).expect("the pack's entry");
    let snapshot = in_use.path(FileKind::Snapshot);
    hand_over(&first).await;
    assert_eq!(first_served.store.packs(), vec![pack.clone()], "in use");
    let before = std::fs::read(&snapshot).ok();

    let second_served = first_served.beside(1 << 30, 1 << 40);
    let second = rig_of("prov-handed-nofold-second", &second_served).await;
    assert_eq!(
        mount_of(&second, "js.2").await,
        Err(ProviderError::Unavailable(format!(
            "the tree could not be opened: tree pack 0: the server refused open-pack of {pack:?}: \
             HeldByOtherProcess: another process holds the pack's entry in the server's store; ask \
             again once it lets go"
        )))
    );
    drop(in_use);
    assert_eq!(first_served.trees.let_go(), 1);
    assert!(first_served.store.packs().is_empty(), "let go");
    assert_eq!(
        std::fs::read(&snapshot).ok(),
        before,
        "the entry's journal is not folded"
    );
    assert_eq!(
        second.provider.mount(source("js.2", 0)).await,
        Ok(Rig::path_of("js.2", 0))
    );
}
