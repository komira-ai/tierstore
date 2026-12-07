//! `tree delete` against a store in memory: the tree it makes expired and the collection that
//! follows, a delete stopped after each of its writes, a put's root before and after it, a tree
//! that is not there, and what a failure after its first write says.

use std::time::Duration;

use super::super::tree_testing::{Actor, Call, MINUTE, Rule, Store, Virtual, folder, tree_of};
use super::{DeleteError, delete};
use crate::FolderTree;

/// The time the tests' clocks start at.
const T0: u64 = 1_000 * MINUTE;

/// The keys of the roots of `tree` in `store`.
fn roots(store: &Store, tree: &FolderTree) -> Vec<String> {
    store.under(&format!("cas/roots/{}/", tree.id))
}

/// The key of root `name` of `tree`.
fn root(tree: &FolderTree, name: &str) -> String {
    format!("cas/roots/{}/{name}", tree.id)
}

/// Asserts that `tree delete` of a tree with the root `never` leaves it the root of the time 0
/// alone, and that the next collection deletes every object of it. It would catch a delete that
/// leaves a root that keeps the tree, or one that deletes the tree's objects itself.
#[tokio::test(start_paused = true)]
async fn a_delete_makes_a_tree_expired_and_the_next_collection_deletes_it() {
    let dir = folder("tree-delete-never", &[("a", 10, b'a'), ("b", 20, b'b')]);
    let tree = tree_of(&dir);
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    actor.put(dir.path(), &tree, None).await.unwrap();
    let objects = store.keys();
    let deleted = delete(&actor.sender(), &tree.id).await.unwrap();
    assert_eq!(deleted, [root(&tree, "never")]);
    assert_eq!(roots(&store, &tree), [root(&tree, "00000000000000000000")]);
    let mut kept = store.keys();
    kept.retain(|key| !key.starts_with("cas/roots/"));
    let mut before = objects;
    before.retain(|key| !key.starts_with("cas/roots/"));
    assert_eq!(kept, before, "a delete deletes roots alone");
    let plan = actor.gc(true).await.unwrap();
    assert_eq!(plan.expired, 1);
    assert!(store.keys().is_empty(), "{:?}", store.keys());
}

/// Asserts that a delete stopped after each of its writes (the store refuses every change after
/// it) never leaves the tree with no root, says the tree is still kept by its other roots when it
/// stopped after its first write, and run again ends with the root of the time 0 alone. It would
/// catch a delete that deletes the other roots before it writes its own.
#[tokio::test(start_paused = true)]
async fn a_delete_stopped_after_each_write_never_leaves_the_tree_without_a_root() {
    let dir = folder("tree-delete-stopped", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    let names = ["00000000000000600000", "00000000000000700000", "never"];
    for changes in 0..=names.len() {
        let clock = Virtual::at(T0);
        let store = Store::new(&clock);
        let actor = Actor::new(&store, &clock, 1);
        actor.put_unlocked(dir.path(), &tree, None).await;
        for name in &names[..2] {
            store.insert(&root(&tree, name), b"");
        }
        store.changes_left(Some(changes));
        let why = delete(&actor.sender(), &tree.id).await.unwrap_err();
        assert!(!roots(&store, &tree).is_empty(), "{changes}");
        let said = why.to_string();
        if changes == 0 {
            assert!(matches!(why, DeleteError::Before(_)), "{said}");
            assert_eq!(roots(&store, &tree).len(), 3);
        } else {
            let tail = "; the tree is still kept by its other roots: run tree delete again";
            assert!(said.ends_with(tail), "{said}");
            assert!(said.contains(": store answered 403"), "{said}");
        }
        store.changes_left(None);
        delete(&actor.sender(), &tree.id).await.unwrap();
        assert_eq!(
            roots(&store, &tree),
            [root(&tree, "00000000000000000000")],
            "{changes}"
        );
    }
}

/// Asserts that of a put's root and a delete, the later wins: a root written before the delete is
/// deleted with the others and the next collection deletes the tree; one written after the delete
/// keeps the tree through the next collection, which deletes no object of it. It would catch a
/// delete that blocks a later put, or a put's root that does not count after a delete.
#[tokio::test(start_paused = true)]
async fn a_puts_root_before_or_after_a_delete_ends_with_the_later_wish() {
    let dir = folder("tree-delete-wish", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    let week = Some(Duration::from_secs(7 * 86_400));
    for put_last in [false, true] {
        let clock = Virtual::at(T0);
        let store = Store::new(&clock);
        let actor = Actor::new(&store, &clock, 1);
        actor.put(dir.path(), &tree, None).await.unwrap();
        if !put_last {
            actor.put(dir.path(), &tree, week).await.unwrap();
        }
        delete(&actor.sender(), &tree.id).await.unwrap();
        if put_last {
            actor.put(dir.path(), &tree, week).await.unwrap();
        }
        let plan = actor.gc(true).await.unwrap();
        if put_last {
            assert_eq!((plan.in_use, plan.expired), (1, 0));
            let expiry = format!("{:020}", T0 + 7 * 86_400_000);
            let expected = vec![root(&tree, "00000000000000000000"), root(&tree, &expiry)];
            assert_eq!(roots(&store, &tree), expected);
            assert_eq!(store.under("cas/l2/").len(), 1);
        } else {
            assert_eq!((plan.in_use, plan.expired), (0, 1));
            assert!(store.keys().is_empty(), "{:?}", store.keys());
        }
    }
}

/// Asserts that a delete of a tree whose manifest is not in the store is refused, naming the tree,
/// and writes nothing; and that a HEAD refused with 403 is a failure before anything was written.
/// It would catch a delete that leaves a root with no tree behind it.
#[tokio::test(start_paused = true)]
async fn a_delete_of_a_tree_not_in_the_store_writes_nothing() {
    let dir = folder("tree-delete-none", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    let why = delete(&actor.sender(), &tree.id).await.unwrap_err();
    assert_eq!(
        why.to_string(),
        format!("no tree {} in this store", tree.id)
    );
    assert!(store.keys().is_empty());
    store.rule(Rule::always(Call::Head, "cas/l2/", 403));
    let why = delete(&actor.sender(), &tree.id).await.unwrap_err();
    assert!(matches!(why, DeleteError::Before(_)), "{why}");
    assert!(store.calls(Call::Create).is_empty());
}
