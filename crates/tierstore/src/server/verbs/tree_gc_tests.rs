//! The collector against a store in memory with clocks that run with tokio's paused time, each
//! test judged by the store's objects after the run: what a collection deletes and keeps, which
//! roots keep a tree, a collection stopped part way, the faults that end it before its first
//! delete, listings of many pages, the locks it waits for and deletes, and a put or a collection
//! whose lock lapsed.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tierstore_list::TreeListL2;
use tierstore_testkit::dir::TestDir;

use super::super::tree_lock::{AHEAD, Kind, lock_name};
use super::super::tree_testing::{
    Actor, Call, Logged, MINUTE, Rule, Store, Virtual, WHOLE, cas, folder, tree_keys, tree_of,
};
use super::{Found, HOUR, Plan, expired, plan};
use crate::{Clock as _, FolderTree};

/// The time the tests' clocks start at.
const T0: u64 = 100 * HOUR;

/// A day, in milliseconds.
const DAY: u64 = 24 * HOUR;

/// Two folders whose trees share a pack (the same two small files) and a whole file, and each have
/// a whole file of their own.
struct Pair {
    a_dir: TestDir,
    b_dir: TestDir,
    a: FolderTree,
    b: FolderTree,
}

fn pair(name: &str) -> Pair {
    let small = [
        ("a.txt", 10, b'a'),
        ("sub/b.txt", 20, b'b'),
        ("shared", WHOLE, b's'),
    ];
    let mut a_files = small.to_vec();
    a_files.push(("only-a", WHOLE, b'x'));
    let mut b_files = small.to_vec();
    b_files.push(("only-b", WHOLE, b'y'));
    let a_dir = folder(&format!("{name}-a"), &a_files);
    let b_dir = folder(&format!("{name}-b"), &b_files);
    let (a, b) = (tree_of(&a_dir), tree_of(&b_dir));
    Pair { a_dir, b_dir, a, b }
}

impl Pair {
    /// The key of the whole file only A has.
    fn only_a(&self) -> String {
        let b = &self.b.objects;
        let only = self
            .a
            .objects
            .iter()
            .find(|o| !b.iter().any(|p| p.key == o.key));
        only.unwrap().key.clone()
    }

    /// Puts A with a time to live of an hour and B with none, at the clock's time.
    async fn put(&self, actor: &Actor<'_>) {
        let hour = Some(Duration::from_millis(HOUR));
        actor.put_unlocked(self.a_dir.path(), &self.a, hour).await;
        actor.put_unlocked(self.b_dir.path(), &self.b, None).await;
    }
}

/// The key of root `name` of `tree`.
fn root(tree: &FolderTree, name: &str) -> String {
    format!("cas/roots/{}/{name}", tree.id)
}

/// The key of the root of the time `at` of `tree`.
fn root_at(tree: &FolderTree, at: u64) -> String {
    root(tree, &format!("{at:020}"))
}

/// The keys of a store that holds B whole with its root `never` and nothing of A but what B shares.
fn b_alone(pair: &Pair) -> Vec<String> {
    let mut keys = tree_keys(&pair.b);
    keys.push(root(&pair.b, "never"));
    keys.sort();
    keys
}

/// Asserts that a collection without `--apply` says what it would delete (A's own whole file, its
/// list, its manifest and its root) and writes and deletes nothing, not even a lock; and that one
/// with `--apply` then deletes exactly those keys. It would catch a held collection that deletes,
/// or a dry run that says another thing than the run does.
#[tokio::test(start_paused = true)]
async fn without_apply_a_collection_says_what_it_would_delete_and_changes_nothing() {
    let pair = pair("tree-gc-dry");
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    pair.put(&actor).await;
    clock.jump(2 * HOUR + 1);
    let before = store.objects();
    let calls = store.log().len();
    let would = actor.gc(false).await.unwrap();
    let id = pair.a.id;
    let expected = vec![
        pair.only_a(),
        format!("cas/l/{id}"),
        format!("cas/l2/{id}"),
        root_at(&pair.a, T0 + HOUR),
    ];
    assert_eq!(
        would,
        Plan {
            trees: 2,
            in_use: 1,
            expired: 1,
            keys: expected.clone(),
        }
    );
    assert_eq!(store.objects(), before);
    let log = store.log();
    let changes: Vec<&Logged> = log[calls..]
        .iter()
        .filter(|logged| matches!(logged.call, Call::Create | Call::Remove))
        .collect();
    assert!(changes.is_empty(), "{changes:?}");
    let done = actor.gc(true).await.unwrap();
    assert_eq!(done.keys, expected);
    assert_eq!(store.keys(), b_alone(&pair));
}

/// Asserts that a collection deletes an expired tree's own whole file, list, manifest and root,
/// and keeps the pack and the whole file it shares with a tree in use, and every key of that tree.
/// It would catch a shared object deleted with the expired tree, or an expired tree's manifest
/// left behind.
#[tokio::test(start_paused = true)]
async fn an_expired_tree_is_deleted_and_what_it_shares_with_a_tree_in_use_is_kept() {
    let pair = pair("tree-gc-shared");
    let shared: Vec<&String> = pair
        .a
        .objects
        .iter()
        .map(|o| &o.key)
        .filter(|key| pair.b.objects.iter().any(|o| &o.key == *key))
        .collect();
    assert_eq!(shared.len(), 2, "a pack and a whole file");
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    pair.put(&actor).await;
    clock.jump(2 * HOUR + 1);
    let plan = actor.gc(true).await.unwrap();
    assert_eq!((plan.trees, plan.in_use, plan.expired), (2, 1, 1));
    assert_eq!(store.keys(), b_alone(&pair));
    assert!(actor.said().is_empty());
}

/// Asserts that a name under `l2/` that is not a tree's digest (a file someone left there) is no
/// manifest: the collection counts the two trees alone, deletes what it deletes of the expired one,
/// keeps that name and says nothing. It would catch a collection that ends at such a name, or one
/// that deletes it as an object no tree names.
#[tokio::test(start_paused = true)]
async fn a_name_under_l2_that_is_not_a_digest_is_passed_over_and_kept() {
    let pair = pair("tree-gc-stray");
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    pair.put(&actor).await;
    store.insert("cas/l2/notes.txt", b"not a manifest");
    clock.jump(2 * HOUR + 1);
    let plan = actor.gc(true).await.unwrap();
    assert_eq!((plan.trees, plan.in_use, plan.expired), (2, 1, 1));
    let mut kept = b_alone(&pair);
    kept.push("cas/l2/notes.txt".to_owned());
    kept.sort();
    assert_eq!(store.keys(), kept);
    assert!(actor.said().is_empty());
}

/// Asserts which trees a collection keeps whole: one whose root is a minute ahead, one with the
/// root `never`, one with no root (a manifest of a writer that writes none), one whose root passed
/// 59 minutes ago and one whose root passed exactly an hour ago; and that one whose root passed an
/// hour and a millisecond ago is deleted. It would catch a tree collected while a clock 30 minutes
/// off may still write its root, or a tree with no root taken as expired.
#[tokio::test(start_paused = true)]
async fn a_tree_in_use_keeps_every_object() {
    let dir = folder(
        "tree-gc-in-use",
        &[("a.txt", 10, b'a'), ("big", WHOLE, b'w')],
    );
    let tree = tree_of(&dir);
    let cases: [(&str, Option<String>, bool); 6] = [
        ("ahead", Some(format!("{:020}", T0 + MINUTE)), false),
        ("never", Some("never".to_owned()), false),
        ("no root", None, false),
        (
            "59 minutes",
            Some(format!("{:020}", T0 - 59 * MINUTE)),
            false,
        ),
        ("an hour", Some(format!("{:020}", T0 - HOUR)), false),
        (
            "past the hour",
            Some(format!("{:020}", T0 - HOUR - 1)),
            true,
        ),
    ];
    for (case, name, deleted) in cases {
        let clock = Virtual::at(T0);
        let store = Store::new(&clock);
        let actor = Actor::new(&store, &clock, 1);
        actor.put_unlocked(dir.path(), &tree, None).await;
        store.take(&root(&tree, "never"));
        if let Some(name) = &name {
            store.insert(&root(&tree, name), b"");
        }
        let before = store.keys();
        let plan = actor.gc(true).await.unwrap();
        if deleted {
            assert!(store.keys().is_empty(), "{case}: {:?}", store.keys());
            assert_eq!((plan.in_use, plan.expired), (0, 1), "{case}");
        } else {
            assert_eq!(store.keys(), before, "{case}");
            assert_eq!((plan.in_use, plan.expired), (1, 0), "{case}");
        }
    }
}

/// Asserts that a tree whose roots are `now + 1h` and `now + 2d`, written in either order, is in
/// use three hours later, when a collection deletes the smaller root alone; and that a collection
/// past the larger root by more than an hour deletes the tree. It would catch the last root written
/// taken for the expiry, or a useless root kept.
#[tokio::test(start_paused = true)]
async fn of_two_roots_in_either_order_the_larger_keeps_the_tree_and_the_smaller_is_deleted() {
    let dir = folder("tree-gc-two-roots", &[("a.txt", 10, b'a')]);
    let tree = tree_of(&dir);
    let (hour, days) = (Duration::from_millis(HOUR), Duration::from_millis(2 * DAY));
    for order in [[hour, days], [days, hour]] {
        let clock = Virtual::at(T0);
        let store = Store::new(&clock);
        let actor = Actor::new(&store, &clock, 1);
        for ttl in order {
            actor.put(dir.path(), &tree, Some(ttl)).await.unwrap();
        }
        let mut whole = tree_keys(&tree);
        whole.push(root_at(&tree, T0 + 2 * DAY));
        whole.sort();
        clock.jump(3 * HOUR);
        let plan = actor.gc(true).await.unwrap();
        assert_eq!(plan.keys, [root_at(&tree, T0 + HOUR)], "{order:?}");
        assert_eq!(store.keys(), whole, "{order:?}");
        clock.jump(2 * DAY);
        actor.gc(true).await.unwrap();
        assert!(store.keys().is_empty(), "{order:?}: {:?}", store.keys());
    }
}

/// Fills `store` with the pair, A expired, B with a useless root of the time 1, and a lock that
/// counts for nothing.
async fn filled(store: &Store, clock: &Arc<Virtual>, pair: &Pair) {
    let actor = Actor::new(store, clock, 1);
    pair.put(&actor).await;
    store.insert(&root_at(&pair.b, 1), b"");
    store.insert(&format!("cas/locks/{}", lock_name(Kind::Put, 1, 1)), b"");
}

/// Asserts that a collection stopped after each of its deletes (its process gone: its last delete
/// never answered) and then run again ends with the same objects, its own lock aside, as one run
/// that was not stopped. It would catch an order of deletes that leaves an expired tree its
/// objects without its manifest, so that no later run finds them.
#[tokio::test(start_paused = true)]
async fn a_collection_stopped_after_each_delete_and_run_again_ends_as_one_that_was_not() {
    let pair = pair("tree-gc-stopped");
    let clock = Virtual::at(T0);
    let reference = Store::new(&clock);
    filled(&reference, &clock, &pair).await;
    clock.jump(2 * HOUR + 1);
    let deletes = Actor::new(&reference, &clock, 1)
        .gc(true)
        .await
        .unwrap()
        .keys;
    assert_eq!(deletes.len(), 6, "{deletes:?}");
    let expected = reference.keys();
    assert_eq!(expected, b_alone(&pair));
    for stop in 0..deletes.len() {
        let clock = Virtual::at(T0);
        let store = Store::new(&clock);
        filled(&store, &clock, &pair).await;
        clock.jump(2 * HOUR + 1);
        store.removes_left(Some(stop));
        let first = Actor::new(&store, &clock, 100);
        tokio::select! {
            biased;
            () = store.stuck.notified() => {}
            done = first.gc(true) => panic!("{stop}: the run was not stopped: {done:?}"),
        }
        assert_eq!(store.calls(Call::Remove).len(), stop);
        let left = store.under("cas/locks/gc-");
        assert_eq!(left.len(), 1, "{stop}: the stopped run's lock");
        store.removes_left(None);
        Actor::new(&store, &clock, 200).gc(true).await.unwrap();
        assert_eq!(store.keys_but_locks(), expected, "{stop}");
        assert_eq!(store.under("cas/locks/"), left, "{stop}");
    }
}

/// A fault that ends a collection before its first delete, and the start of what it says.
struct Fault {
    case: &'static str,
    said: String,
}

/// Asserts that a collection fails closed, deleting nothing (but its own lock) and naming the tree
/// or the prefix: a manifest that answers 500 until the tries are spent, one cut short, one that is
/// another tree's, and a listing of `roots/`, `l2/` or `locks/` that fails on its second page. It
/// would catch an unreadable manifest of a tree in use skipped, so that its objects are deleted.
#[tokio::test(start_paused = true)]
async fn a_manifest_or_a_listing_that_cannot_be_read_ends_the_collection_before_its_deletes() {
    let pair = pair("tree-gc-closed");
    let b = pair.b.id;
    let manifest = format!("cas/l2/{b}");
    let faults = [
        Fault {
            case: "500",
            said: format!("the manifest of tree {b}: {manifest}: store answered 500"),
        },
        Fault {
            case: "cut",
            said: format!("the manifest of tree {b}: {manifest}: "),
        },
        Fault {
            case: "another tree's",
            said: format!("the manifest of tree {b}: {manifest}: "),
        },
        Fault {
            case: "cas/roots/",
            said: "cas/roots/: store answered 500".to_owned(),
        },
        Fault {
            case: "cas/l2/",
            said: "cas/l2/: store answered 500".to_owned(),
        },
        Fault {
            case: "cas/locks/",
            said: "cas/locks/: store answered 500".to_owned(),
        },
    ];
    for fault in faults {
        let clock = Virtual::at(T0);
        let store = Store::paged(&clock, 1);
        let actor = Actor::new(&store, &clock, 1);
        pair.put(&actor).await;
        store.insert(&root_at(&pair.a, T0 + 2 * HOUR), b"");
        store.insert(&format!("cas/locks/{}", lock_name(Kind::Gc, 1, 1)), b"");
        clock.jump(4 * HOUR);
        match fault.case {
            "500" => store.rule(Rule::always(Call::Read, &manifest, 500)),
            "cut" => {
                let whole = store.objects()[&manifest].clone();
                store.insert(&manifest, &whole[..whole.len() / 2]);
            }
            "another tree's" => store.insert(&manifest, &pair.a.manifest),
            prefix => store.rule(Rule {
                skip: 1,
                ..Rule::always(Call::List, prefix, 500)
            }),
        }
        let before = store.keys_but_locks();
        let why = actor.gc(true).await.unwrap_err().to_string();
        assert!(why.starts_with(&fault.said), "{}: {why}", fault.case);
        assert_eq!(store.keys_but_locks(), before, "{}", fault.case);
        let removed: Vec<String> = store
            .calls(Call::Remove)
            .into_iter()
            .map(|logged| logged.key)
            .filter(|key| !key.starts_with("cas/locks/gc-"))
            .collect();
        assert!(removed.is_empty(), "{}: {removed:?}", fault.case);
    }
}

/// Asserts that a store of more roots and manifests than one listing page holds (pages of two
/// keys) is read whole: an expired tree with two roots is deleted, the two useless roots of a tree
/// in use are deleted and its largest kept, and a tree with the root `never` is kept. It would
/// catch a collection that reads one page and takes it for the store.
#[tokio::test(start_paused = true)]
async fn more_roots_and_manifests_than_one_page_are_read_whole() {
    let dirs = [
        folder("tree-gc-pages-a", &[("a", 10, b'a')]),
        folder("tree-gc-pages-b", &[("b", 10, b'b')]),
        folder("tree-gc-pages-c", &[("c", 10, b'c')]),
    ];
    let trees: Vec<FolderTree> = dirs.iter().map(tree_of).collect();
    let clock = Virtual::at(T0);
    let store = Store::paged(&clock, 2);
    let actor = Actor::new(&store, &clock, 1);
    for (dir, tree) in dirs.iter().zip(&trees) {
        actor.put_unlocked(dir.path(), tree, None).await;
        store.take(&root(tree, "never"));
    }
    for at in [T0 - 3 * HOUR, T0 - 2 * HOUR] {
        store.insert(&root_at(&trees[0], at), b"");
    }
    for at in [T0 - 3 * HOUR, T0 - 2 * HOUR, T0 + HOUR] {
        store.insert(&root_at(&trees[1], at), b"");
    }
    store.insert(&root(&trees[2], "never"), b"");
    let plan = actor.gc(true).await.unwrap();
    assert_eq!((plan.trees, plan.in_use, plan.expired), (3, 2, 1));
    let mut expected = tree_keys(&trees[1]);
    expected.push(root_at(&trees[1], T0 + HOUR));
    expected.extend(tree_keys(&trees[2]));
    expected.push(root(&trees[2], "never"));
    expected.sort();
    assert_eq!(store.keys(), expected);
    let pages = store.calls(Call::List);
    let roots_pages = pages.iter().filter(|l| l.key == "cas/roots/").count();
    assert_eq!(roots_pages, 3, "six roots in pages of two");
}

/// Asserts that the objects of a put that stopped part way, which no manifest names (a whole file,
/// and in another run the list as well), are kept by a collection that deletes an expired tree
/// beside them. It would catch a collection that deletes what it finds under `l/` unnamed.
#[tokio::test(start_paused = true)]
async fn what_an_unfinished_put_left_is_kept() {
    let pair = pair("tree-gc-unfinished");
    let lone = folder("tree-gc-unfinished-lone", &[("lone", WHOLE, b'l')]);
    let lone_tree = tree_of(&lone);
    for writes in [1, 2] {
        let clock = Virtual::at(T0);
        let store = Store::new(&clock);
        let actor = Actor::new(&store, &clock, 1);
        pair.put(&actor).await;
        store.changes_left(Some(writes));
        let cut = actor.sender().put(lone.path(), &lone_tree, None).await;
        assert!(cut.is_err(), "{writes}");
        store.changes_left(None);
        let left: Vec<String> = store.under("cas/l/");
        let unnamed: Vec<&String> = left
            .iter()
            .filter(|key| {
                **key == lone_tree.objects[0].key || **key == format!("cas/l/{}", lone_tree.id)
            })
            .collect();
        assert_eq!(unnamed.len(), writes, "{writes}");
        let unnamed: Vec<String> = unnamed.into_iter().cloned().collect();
        clock.jump(2 * HOUR + 1);
        actor.gc(true).await.unwrap();
        let mut expected = b_alone(&pair);
        expected.extend(unnamed);
        expected.sort();
        assert_eq!(store.keys(), expected, "{writes}");
    }
}

/// Asserts that a put of an expired tree whose manifest is still there, one of whose objects a
/// collection has deleted, looks at every object again, sends the one that is missing, and leaves
/// the tree whole with its new root. It would catch a put that trusts the manifest of an expired
/// tree.
#[tokio::test(start_paused = true)]
async fn a_put_of_an_expired_tree_whose_manifest_is_there_checks_every_object_again() {
    let pair = pair("tree-gc-expired-put");
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    pair.put(&actor).await;
    clock.jump(3 * HOUR);
    let gone = pair.only_a();
    store.take(&gone);
    let calls = store.log().len();
    actor.put(pair.a_dir.path(), &pair.a, None).await.unwrap();
    let after = &store.log()[calls..];
    let heads = after
        .iter()
        .filter(|l| l.call == Call::Head && pair.a.objects.iter().any(|o| o.key == l.key));
    assert_eq!(heads.count(), pair.a.objects.len());
    let sent: Vec<&str> = after
        .iter()
        .filter(|l| l.call == Call::Create && l.status == 200 && l.key.starts_with("cas/l/"))
        .map(|l| l.key.as_str())
        .collect();
    assert_eq!(sent, [gone.as_str()]);
    let keys = store.keys();
    for key in tree_keys(&pair.a) {
        assert!(keys.contains(&key), "{key}");
    }
    actor.gc(true).await.unwrap();
    assert!(store.keys().contains(&root(&pair.a, "never")));
    for key in tree_keys(&pair.a) {
        assert!(store.keys().contains(&key), "{key}");
    }
}

/// Asserts that a put holding a live lock (stopped while it sends an object) makes a collection
/// say it waits and delete nothing, and that the collection deletes the expired tree once the put
/// has ended and let its lock go; and the same with the collection's clock 30 minutes ahead of the
/// put's and 30 minutes behind it. It would catch a collection that deletes beside a running put,
/// or a lock that a clock 30 minutes off does not count.
#[tokio::test(start_paused = true)]
async fn a_live_put_lock_makes_a_collection_wait_and_delete_nothing() {
    let pair = pair("tree-gc-waits");
    let lone = folder("tree-gc-waits-lone", &[("lone", WHOLE, b'l')]);
    let lone_tree = tree_of(&lone);
    for skew in [0i64, 30, -30] {
        let put_clock = Virtual::at(T0);
        let store = Store::new(&put_clock);
        let putter = Actor::new(&store, &put_clock, 1);
        pair.put(&putter).await;
        put_clock.jump(3 * HOUR);
        let at = put_clock.now().checked_add_signed(skew * 60_000).unwrap();
        let gc_clock = Virtual::at(at);
        let collector = Actor::new(&store, &gc_clock, 100);
        let gate = store.gate(Call::Create, &lone_tree.objects[0].key);
        let before = store.keys_but_locks();
        let put = putter.put(lone.path(), &lone_tree, None);
        let collect = async {
            gate.reached.notified().await;
            let gc = collector.gc(true);
            let check = async {
                collector.waiting.notified().await;
                assert_eq!(store.keys_but_locks(), before, "{skew}");
                gate.go.notify_one();
            };
            let (plan, ()) = tokio::join!(gc, check);
            plan
        };
        let (put, plan) = tokio::join!(put, collect);
        put.unwrap();
        let plan = plan.unwrap();
        assert_eq!(plan.expired, 1, "{skew}");
        assert!(!collector.said().is_empty(), "{skew}");
        let last_put = store
            .calls(Call::Create)
            .into_iter()
            .filter(|l| l.key.starts_with(&format!("cas/roots/{}/", lone_tree.id)))
            .map(|l| l.at)
            .max()
            .unwrap();
        let first_delete = store
            .calls(Call::Remove)
            .into_iter()
            .find(|l| !l.key.starts_with("cas/locks/"))
            .unwrap();
        assert!(first_delete.at >= last_put, "{skew}");
        assert!(!store.keys().contains(&pair.only_a()), "{skew}");
    }
}

/// Asserts that a collection holding a live lock (stopped at its first delete) makes a put say it
/// waits and write nothing but its own locks, and that the put finishes once the collection is
/// done; and the same with the put's clock 30 minutes ahead of the collection's and 30 minutes
/// behind it. It would catch a put that sends beside a collection's deletes.
#[tokio::test(start_paused = true)]
async fn a_live_collection_lock_makes_a_put_wait() {
    let pair = pair("tree-gc-put-waits");
    let lone = folder("tree-gc-put-waits-lone", &[("lone", WHOLE, b'l')]);
    let lone_tree = tree_of(&lone);
    for skew in [0i64, 30, -30] {
        let gc_clock = Virtual::at(T0);
        let store = Store::new(&gc_clock);
        let collector = Actor::new(&store, &gc_clock, 1);
        pair.put(&collector).await;
        gc_clock.jump(2 * HOUR + 1);
        let at = gc_clock.now().checked_add_signed(skew * 60_000).unwrap();
        let put_clock = Virtual::at(at);
        let putter = Actor::new(&store, &put_clock, 100);
        let gate = store.gate(Call::Remove, &pair.only_a());
        let gc = collector.gc(true);
        let put = async {
            gate.reached.notified().await;
            let calls = store.log().len();
            let put = putter.put(lone.path(), &lone_tree, None);
            let check = async {
                putter.waiting.notified().await;
                let written: Vec<String> = store.log()[calls..]
                    .iter()
                    .filter(|l| l.call == Call::Create && !l.key.starts_with("cas/locks/"))
                    .map(|l| l.key.clone())
                    .collect();
                assert!(written.is_empty(), "{skew}: {written:?}");
                gate.go.notify_one();
            };
            let (done, ()) = tokio::join!(put, check);
            done
        };
        let (plan, done) = tokio::join!(gc, put);
        plan.unwrap();
        done.unwrap();
        assert_eq!(putter.said()[0], "waiting for a collection", "{skew}");
        for key in tree_keys(&lone_tree) {
            assert!(store.keys().contains(&key), "{skew}: {key}");
        }
    }
}

/// Asserts that a `put` lock and a `gc` lock whose expiries are a year ahead make neither a put
/// nor a collection wait, and that the collection deletes both; and that a lock past its expiry by
/// more than 30 minutes is not waited for either and is deleted. It would catch one key's lock
/// stopping every collection for a year.
#[tokio::test(start_paused = true)]
async fn locks_that_count_for_nothing_make_nobody_wait_and_are_deleted() {
    let dir = folder("tree-gc-bogus", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    let year = 365 * DAY;
    let stale = [
        lock_name(Kind::Put, T0 + year, 1),
        lock_name(Kind::Gc, T0 + year, 2),
        lock_name(Kind::Put, T0 - 31 * MINUTE, 3),
        lock_name(Kind::Gc, T0 - 31 * MINUTE, 4),
    ];
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let mut stale: Vec<String> = stale.iter().map(|n| format!("cas/locks/{n}")).collect();
    for key in &stale {
        store.insert(key, b"");
    }
    store.insert("cas/locks/not-a-lock", b"");
    let actor = Actor::new(&store, &clock, 10);
    actor.put(dir.path(), &tree, None).await.unwrap();
    let plan = actor.gc(true).await.unwrap();
    assert!(actor.said().is_empty(), "{:?}", actor.said());
    stale.sort();
    let deleted: Vec<String> = plan
        .keys
        .into_iter()
        .filter(|key| key.starts_with("cas/locks/"))
        .collect();
    assert_eq!(deleted, stale);
    assert_eq!(store.under("cas/locks/"), ["cas/locks/not-a-lock"]);
}

/// Asserts that the locks of a put whose key may not delete are left, and count for a collection
/// until 30 minutes past their expiry and then not: a collection 29 minutes past it says it waits,
/// and after its wait runs, deletes the expired tree and the left lock. It would catch a left lock
/// that stops collections for ever, or one dropped while it may still count.
#[tokio::test(start_paused = true)]
async fn a_lock_left_by_a_key_that_may_not_delete_counts_until_thirty_minutes_after_its_expiry() {
    let pair = pair("tree-gc-left");
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    pair.put(&actor).await;
    store.rule(Rule {
        times: Some(1),
        ..Rule::always(Call::Remove, "cas/locks/put-", 403)
    });
    let lone = folder("tree-gc-left-lone", &[("lone", 10, b'l')]);
    actor.put(lone.path(), &tree_of(&lone), None).await.unwrap();
    let left = store.under("cas/locks/put-");
    assert_eq!(left.len(), 1);
    let expiry = T0 + AHEAD;
    assert_eq!(
        left[0],
        format!("cas/locks/{}", lock_name(Kind::Put, expiry, 1))
    );
    clock.jump(AHEAD + 29 * MINUTE);
    let collector = Actor::new(&store, &clock, 50);
    let plan = collector.gc(true).await.unwrap();
    assert_eq!(collector.said(), ["waiting for a put"]);
    assert!(plan.keys.contains(&left[0]));
    let first_delete = store
        .calls(Call::Remove)
        .into_iter()
        .find(|l| l.status == 204 && !l.key.starts_with("cas/locks/gc-"))
        .unwrap();
    assert!(first_delete.at > expiry + 30 * MINUTE);
    assert!(store.under("cas/locks/").is_empty());
}

/// Asserts that a put whose lock lapsed (its machine suspended for 61 minutes while it sent an
/// object, during which a collection ran and deleted an expired tree whose whole file the put had
/// found and skipped) takes its lock again, looks at every object again, sends the deleted one,
/// and leaves a tree that reads back whole. It would catch a manifest written over an object a
/// collection deleted.
#[tokio::test(start_paused = true)]
async fn a_put_whose_lock_lapsed_checks_every_object_again_and_sends_one_a_collection_deleted() {
    let shared = ("shared", WHOLE, b's');
    let old = folder("tree-gc-lapse-old", &[shared, ("old", 10, b'o')]);
    let new = folder("tree-gc-lapse-new", &[shared, ("new", WHOLE, b'n')]);
    let (old_tree, new_tree) = (tree_of(&old), tree_of(&new));
    let shared_key = old_tree
        .objects
        .iter()
        .find(|o| new_tree.objects.iter().any(|p| p.key == o.key))
        .unwrap()
        .key
        .clone();
    let own_key = new_tree
        .objects
        .iter()
        .find(|o| o.key != shared_key)
        .unwrap()
        .key
        .clone();
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let putter = Actor::new(&store, &clock, 1);
    let hour = Some(Duration::from_millis(HOUR));
    putter.put_unlocked(old.path(), &old_tree, hour).await;
    clock.jump(2 * HOUR + 1);
    let gate = store.gate(Call::Create, &own_key);
    let collector = Actor::new(&store, &clock, 100);
    let calls = store.log().len();
    let put = putter.put(new.path(), &new_tree, None);
    let meanwhile = async {
        gate.reached.notified().await;
        assert!(store.keys().contains(&shared_key), "found and skipped");
        clock.jump(61 * MINUTE);
        let plan = collector.gc(true).await.unwrap();
        assert!(plan.keys.contains(&shared_key));
        assert!(collector.said().is_empty());
        gate.go.notify_one();
    };
    let (done, ()) = tokio::join!(put, meanwhile);
    done.unwrap();
    let sent = &store.log()[calls..];
    let shared_sent = sent
        .iter()
        .filter(|l| l.call == Call::Create && l.key == shared_key && l.status == 200);
    assert_eq!(
        shared_sent.count(),
        1,
        "sent again once the lock was taken again"
    );
    let objects = store.objects();
    for object in &new_tree.objects {
        assert_eq!(
            objects[&object.key].len() as u64,
            object.size,
            "{}",
            object.key
        );
    }
    let manifest = objects[&format!("cas/l2/{}", new_tree.id)].clone();
    let list = TreeListL2::open_sidecar(Some(manifest), new_tree.id.as_bytes()).unwrap();
    let named: Vec<&str> = (0..).map_while(|pack| list.pack_key(pack)).collect();
    for key in named {
        assert!(objects.contains_key(key), "{key}");
    }
    assert!(putter.said().is_empty());
}

/// Asserts that a collection whose lock lapsed between two deletes (its machine suspended for 16
/// minutes while it deleted A's own whole file, during which a mount wrote the root `never` of an
/// expired tree C) takes its lock again, makes its plan again, and keeps C whole: its list, its
/// manifest and its root `never`, deleting only C's root a larger one makes useless; and that it
/// deletes the rest of A, A's whole file named once though both passes delete it. It would catch a collection that carries on with the plan it made
/// before the lapse, deleting the list and manifest of a tree in use.
#[tokio::test(start_paused = true)]
async fn a_collection_whose_lock_lapsed_takes_it_again_and_keeps_a_tree_in_use_since() {
    let pair = pair("tree-gc-lapsed");
    let c_dir = folder(
        "tree-gc-lapsed-c",
        &[
            ("a.txt", 10, b'a'),
            ("sub/b.txt", 20, b'b'),
            ("shared", WHOLE, b's'),
        ],
    );
    let c = tree_of(&c_dir);
    for object in &c.objects {
        assert!(pair.b.objects.iter().any(|o| o.key == object.key));
    }
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    pair.put(&actor).await;
    let hour = Some(Duration::from_millis(HOUR));
    actor.put_unlocked(c_dir.path(), &c, hour).await;
    clock.jump(2 * HOUR + 1);
    let a_id = pair.a.id;
    let first = actor.gc(false).await.unwrap();
    assert_eq!((first.trees, first.in_use, first.expired), (3, 1, 2));
    assert_eq!(first.keys[0], pair.only_a());
    assert!(first.keys.contains(&format!("cas/l2/{}", c.id)));
    let gate = store.gate(Call::Remove, &pair.only_a());
    let collector = Actor::new(&store, &clock, 100);
    let mut calls = 0;
    let meanwhile = async {
        gate.reached.notified().await;
        calls = store.log().len();
        clock.jump(16 * MINUTE);
        store.insert(&root(&c, "never"), b"");
        gate.go.notify_one();
    };
    let (done, ()) = tokio::join!(collector.gc(true), meanwhile);
    let done = done.unwrap();
    assert_eq!((done.trees, done.in_use, done.expired), (3, 2, 1));
    assert_eq!(
        done.keys,
        vec![
            pair.only_a(),
            format!("cas/l/{a_id}"),
            format!("cas/l2/{a_id}"),
            root_at(&pair.a, T0 + HOUR),
            root_at(&c, T0 + HOUR),
        ]
    );
    let log = store.log();
    let only_a_removed = log[calls..]
        .iter()
        .filter(|l| l.call == Call::Remove && l.key == pair.only_a())
        .count();
    assert_eq!(only_a_removed, 2, "the gated delete and the second pass's");
    let taken_again = log[calls..]
        .iter()
        .filter(|l| l.call == Call::Create && l.key.starts_with("cas/locks/gc-"))
        .count();
    assert_eq!(taken_again, 1, "the lock taken again once");
    let mut expected = b_alone(&pair);
    expected.extend(tree_keys(&c));
    expected.push(root(&c, "never"));
    expected.sort();
    expected.dedup();
    assert_eq!(store.keys(), expected);
    assert!(collector.said().is_empty());
}

/// The keys of `names` under `prefix`.
fn keys(prefix: &str, names: &[&str]) -> Vec<String> {
    names.iter().map(|name| format!("{prefix}{name}")).collect()
}

/// Asserts the plan's rules on what a store may hold beside whole trees: a root of the time 0 of a
/// tree in use is never deleted as useless; the roots of an expired tree with no manifest are
/// deleted and those of one not expired kept; a key an expired manifest names outside the folder
/// is kept, as is the list of an expired tree that a tree in use names; names under `roots/` and
/// `locks/` that are not roots or locks are passed over; and of the locks, only those that count
/// for nothing are deleted. It would catch a collection beside a `tree delete` that leaves a tree
/// with no root, or one that deletes outside the folder.
#[test]
fn the_plan_keeps_what_it_must_and_deletes_only_what_counts_for_nothing() {
    let folder = cas();
    let now = 10 * DAY;
    let (used, gone, orphan, young) = (
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64),
        "d".repeat(64),
    );
    let roots = [
        keys(
            &format!("cas/roots/{used}/"),
            &[
                "00000000000000000000",
                "never",
                &format!("{:020}", now - DAY),
                "junk",
            ],
        ),
        keys(
            &format!("cas/roots/{gone}/"),
            &[&format!("{:020}", now - DAY)],
        ),
        keys(&format!("cas/roots/{orphan}/"), &["00000000000000000000"]),
        keys(&format!("cas/roots/{young}/"), &[&format!("{now:020}")]),
        keys("cas/roots/", &["not-an-id/never", "no-slash"]),
    ]
    .concat();
    let manifests = BTreeMap::from([
        (used.clone(), keys("cas/l/", &["shared", &gone])),
        (
            gone.clone(),
            keys("cas/l/", &["shared", "own"])
                .into_iter()
                .chain(["elsewhere/x".to_owned()])
                .collect(),
        ),
    ]);
    let locks = [
        format!("cas/locks/{}", lock_name(Kind::Put, now, 1)),
        format!("cas/locks/{}", lock_name(Kind::Gc, now - 31 * MINUTE, 2)),
        format!("cas/locks/{}", lock_name(Kind::Put, now + 2 * HOUR, 3)),
        "cas/locks/junk".to_owned(),
    ];
    let found = Found {
        folder: &folder,
        roots: &roots,
        manifests: &manifests,
        locks: &locks,
    };
    let plan = plan(&found, now);
    let expected = vec![
        "cas/l/own".to_owned(),
        format!("cas/l2/{gone}"),
        format!("cas/roots/{gone}/{:020}", now - DAY),
        format!("cas/roots/{used}/{:020}", now - DAY),
        format!("cas/roots/{orphan}/00000000000000000000"),
        locks[1].clone(),
        locks[2].clone(),
    ];
    assert_eq!(plan.keys, expected);
    assert_eq!((plan.trees, plan.in_use, plan.expired), (2, 1, 1));
    assert!(expired(&[0], 1 + HOUR));
    assert!(!expired(&[], u64::MAX));
    assert!(!expired(&[u64::MAX], u64::MAX));
}

/// Asserts that a put whose lock lapsed after its list and its manifest were written (its machine
/// suspended for 16 minutes while the manifest was written, so that only the root was left to
/// write) takes its lock again before it writes the root, goes over every object again (the pack
/// is sent once, the list and the manifest are found there), and writes the root `never` once,
/// after that second pass, leaving no lock. It would catch a root written under a lock that had
/// lapsed, over a manifest that a collection may have left naming a deleted object.
#[tokio::test(start_paused = true)]
async fn a_put_whose_lock_lapsed_before_its_root_takes_it_again_and_checks_every_object_first() {
    let dir = folder("tree-put-lapse-root", &[("a.txt", 10, b'a')]);
    let tree = tree_of(&dir);
    let pack = tree.objects[0].key.clone();
    let list = format!("cas/l/{}", tree.id);
    let manifest = format!("cas/l2/{}", tree.id);
    let never = root(&tree, "never");
    let clock = Virtual::at(T0);
    let store = Store::new(&clock);
    let putter = Actor::new(&store, &clock, 1);
    let gate = store.gate(Call::Create, &manifest);
    let put = putter.put(dir.path(), &tree, None);
    let meanwhile = async {
        gate.reached.notified().await;
        assert!(store.keys().contains(&pack));
        assert!(store.keys().contains(&list));
        assert!(!store.keys().contains(&manifest));
        assert!(store.under("cas/roots/").is_empty());
        clock.jump(16 * MINUTE);
        gate.go.notify_one();
    };
    let (done, ()) = tokio::join!(put, meanwhile);
    let done = done.unwrap();
    assert_eq!(
        done.objects, 3,
        "the pack, the list and the manifest, once each"
    );
    let log = store.log();
    let created = |key: &str| -> Vec<u16> {
        log.iter()
            .filter(|l| l.call == Call::Create && l.key == key)
            .map(|l| l.status)
            .collect()
    };
    assert_eq!(created(&pack), [200], "sent once");
    assert_eq!(created(&list), [200, 412], "written again, found there");
    assert_eq!(created(&manifest), [200, 412], "written again, found there");
    assert_eq!(created(&never), [200], "the root written once");
    let locks = log
        .iter()
        .filter(|l| l.call == Call::Create && l.key.starts_with("cas/locks/put-"));
    assert_eq!(locks.count(), 2, "the lock written, then taken again");
    let heads = log
        .iter()
        .filter(|l| l.call == Call::Head && l.key == pack && l.status == 200);
    assert_eq!(heads.count(), 1, "the second pass looked at the pack");
    let again = log
        .iter()
        .rposition(|l| l.call == Call::Create && l.key == manifest && l.status == 412)
        .unwrap();
    let last_root = log
        .iter()
        .position(|l| l.call == Call::Create && l.key == never)
        .unwrap();
    assert!(again < last_root, "the root came after the second pass");
    let mut expected = tree_keys(&tree);
    expected.push(never);
    expected.sort();
    assert_eq!(store.keys(), expected);
    assert!(putter.said().is_empty());
}
