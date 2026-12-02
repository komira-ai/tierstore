//! The tree records as objects: the order and the count of the puts, what an existing key, a
//! failed put and a malformed tree come to, and what a read checks before it gives a record.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use bytes::Bytes;

use crate::tree_record_store::TreeStoreError;
use crate::{
    BuiltTree, ContentStore, Error, MemoryBackend, NewEntry, NewKind, RecordChild, RecordError,
    TreeDigest, TreeLimits, TreeRecord, build_tree, read_folder_record, tree_record_key,
    write_tree_records,
};

/// An in-memory store that logs every call, in order, and fails the calls it is told to.
#[derive(Default)]
struct LogStore {
    objects: Mutex<BTreeMap<String, Bytes>>,
    /// Each put asked for, with whether it stored the object.
    puts: Mutex<Vec<(String, bool)>>,
    gets: Mutex<Vec<String>>,
    /// A put of this key fails with [`Error::Full`].
    full_at: Mutex<Option<String>>,
    /// Every get fails with [`Error::Other`].
    gets_fail: bool,
}

impl LogStore {
    fn keys_put(&self) -> Vec<String> {
        self.puts
            .lock()
            .unwrap()
            .iter()
            .map(|(key, _)| key.clone())
            .collect()
    }

    fn stored(&self) -> BTreeSet<String> {
        self.objects.lock().unwrap().keys().cloned().collect()
    }

    fn insert(&self, key: &str, bytes: Vec<u8>) {
        self.objects
            .lock()
            .unwrap()
            .insert(key.to_owned(), Bytes::from(bytes));
    }
}

impl ContentStore for LogStore {
    async fn put_content(&self, key: &str, sha256: &TreeDigest, body: Bytes) -> Result<(), Error> {
        assert_eq!(TreeDigest::of(&body), *sha256, "the digest named for {key}");
        if self.full_at.lock().unwrap().as_deref() == Some(key) {
            self.puts.lock().unwrap().push((key.to_owned(), false));
            return Err(Error::Full(key.to_owned()));
        }
        let mut objects = self.objects.lock().unwrap();
        let fresh = !objects.contains_key(key);
        self.puts.lock().unwrap().push((key.to_owned(), fresh));
        if !fresh {
            return Err(Error::AlreadyExists(key.to_owned()));
        }
        objects.insert(key.to_owned(), body);
        Ok(())
    }

    async fn get_content(&self, key: &str) -> Result<Bytes, Error> {
        self.gets.lock().unwrap().push(key.to_owned());
        if self.gets_fail {
            return Err(Error::Other(format!("no answer for {key}")));
        }
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| Error::NotFound(key.to_owned()))
    }
}

fn file(path: &str, content: &str) -> NewEntry {
    NewEntry {
        path: path.into(),
        kind: NewKind::File {
            mode: None,
            sha256: TreeDigest::of(content.as_bytes()),
            size: content.len() as u64,
            from: None,
        },
    }
}

fn shared(path: &str, digest: TreeDigest) -> NewEntry {
    NewEntry {
        path: path.into(),
        kind: NewKind::Tree { digest },
    }
}

fn link(path: &str, target: &str) -> NewEntry {
    NewEntry {
        path: path.into(),
        kind: NewKind::Symlink {
            target: target.into(),
        },
    }
}

fn build(entries: Vec<NewEntry>) -> BuiltTree {
    build_tree(None, entries, &TreeLimits::default()).unwrap()
}

/// Four levels: the root, `a`, `a/b`, `a/b/c`, beside `d` and the files and a link.
fn deep() -> BuiltTree {
    build(vec![
        file("a/b/c/leaf", "leaf"),
        file("a/b/mid", "mid"),
        file("a/top", "top"),
        file("d/other", "other"),
        link("a/up", "../d"),
        file("root-file", "root"),
    ])
}

/// The digest of the directory `name` of the record `record`.
fn child_dir(record: &TreeRecord, name: &str) -> TreeDigest {
    record
        .children()
        .iter()
        .find_map(|child| match child {
            RecordChild::Dir { name: n, digest } if n == name => Some(*digest),
            _ => None,
        })
        .unwrap()
}

/// The record of `digest` among the records of `tree`.
fn record_of(tree: &BuiltTree, digest: TreeDigest) -> &TreeRecord {
    &tree.records.iter().find(|(d, _)| *d == digest).unwrap().1
}

/// The directory children of `record` whose records are among those of `tree`.
fn children_in(tree: &BuiltTree, record: &TreeRecord) -> Vec<String> {
    record
        .children()
        .iter()
        .filter_map(|child| match child {
            RecordChild::Dir { digest, .. } if tree.records.iter().any(|(d, _)| d == digest) => {
                Some(tree_record_key(digest))
            }
            _ => None,
        })
        .collect()
}

/// Asserts that the key of a record is `trees/` and the 64 lowercase hex digits of its digest.
#[test]
fn the_key_of_a_record_is_trees_and_its_digest_in_hex() {
    let digest = TreeDigest::of(b"a record");
    let key = tree_record_key(&digest);
    assert_eq!(key, format!("trees/{}", hex::encode(digest.as_bytes())));
    assert_eq!(key.len(), "trees/".len() + 64);
    assert_eq!(TreeDigest::from_hex(&key["trees/".len()..]), Some(digest));
}

/// Asserts that a write puts each directory's record once, each after the records of its
/// directories, and the root's last.
/// Catches: a parent put before its child, which after a crash leaves a record whose child is
/// missing.
#[tokio::test]
async fn writes_every_record_children_first() {
    let tree = deep();
    assert_eq!(tree.records.len(), 5, "the root, a, a/b, a/b/c and d");
    let store = LogStore::default();
    write_tree_records(&store, &tree).await.unwrap();
    let log = store.keys_put();
    let expected: BTreeSet<String> = tree
        .records
        .iter()
        .map(|(d, _)| tree_record_key(d))
        .collect();
    assert_eq!(log.len(), tree.records.len(), "{log:?}");
    assert_eq!(log.iter().cloned().collect::<BTreeSet<_>>(), expected);
    assert_eq!(log.last(), Some(&tree_record_key(&tree.root)));
    for (at, key) in log.iter().enumerate() {
        let (digest, record) = tree
            .records
            .iter()
            .find(|(d, _)| tree_record_key(d) == *key)
            .unwrap();
        for child in children_in(&tree, record) {
            let child_at = log.iter().position(|k| *k == child).unwrap();
            assert!(child_at < at, "{child} put after its parent {digest}");
        }
    }
    let root = record_of(&tree, tree.root);
    let a = record_of(&tree, child_dir(root, "a"));
    let b = record_of(&tree, child_dir(a, "b"));
    let order = |key: String| log.iter().position(|k| *k == key).unwrap();
    assert!(
        order(tree_record_key(&child_dir(b, "c"))) < order(tree_record_key(&child_dir(a, "b")))
    );
    assert!(
        order(tree_record_key(&child_dir(a, "b"))) < order(tree_record_key(&child_dir(root, "a")))
    );
}

/// Asserts that a second write of the same tree, every key of which exists (a 412 each), succeeds
/// and stores nothing new.
/// Catches: an existing key taken for a failure, which would fail every retry after a partial
/// write.
#[tokio::test]
async fn second_write_puts_nothing_new_and_succeeds() {
    let tree = deep();
    let store = LogStore::default();
    write_tree_records(&store, &tree).await.unwrap();
    let before = store.objects.lock().unwrap().clone();
    store.puts.lock().unwrap().clear();
    write_tree_records(&store, &tree).await.unwrap();
    let puts = store.puts.lock().unwrap().clone();
    assert_eq!(puts.len(), tree.records.len());
    assert!(puts.iter().all(|(_, stored)| !stored), "{puts:?}");
    assert_eq!(*store.objects.lock().unwrap(), before);

    // A backend's own refusal of an existing key is the same success.
    let backend = MemoryBackend::new();
    write_tree_records(&backend, &tree).await.unwrap();
    write_tree_records(&backend, &tree).await.unwrap();
}

/// Asserts that a subdirectory two directories of one tree hold, and that a second tree holds as a
/// `tree` child by its digest, has its records put once over both writes.
/// Catches: shared records put again, by each directory or by the tree that names them.
#[tokio::test]
async fn shared_subtree_written_once() {
    let first = build(vec![
        file("shared/x", "x"),
        file("shared/y/z", "z"),
        file("copy/x", "x"),
        file("copy/y/z", "z"),
        file("one", "1"),
    ]);
    let root = record_of(&first, first.root);
    let shared_digest = child_dir(root, "shared");
    assert_eq!(child_dir(root, "copy"), shared_digest);
    let y_digest = child_dir(record_of(&first, shared_digest), "y");
    let second = build(vec![shared("shared", shared_digest), file("two", "2")]);
    assert_eq!(second.records.len(), 1, "the root alone");
    let second_root = record_of(&second, second.root);
    assert!(
        children_in(&second, second_root).is_empty(),
        "the shared directory's record is not among the second tree's"
    );

    let store = LogStore::default();
    write_tree_records(&store, &first).await.unwrap();
    write_tree_records(&store, &second).await.unwrap();
    let log = store.keys_put();
    for digest in [shared_digest, y_digest] {
        let key = tree_record_key(&digest);
        assert_eq!(
            log.iter().filter(|k| **k == key).count(),
            1,
            "{key} in {log:?}"
        );
    }
    assert_eq!(log.len(), first.records.len() + 1, "{log:?}");
    assert!(store.puts.lock().unwrap().iter().all(|(_, stored)| *stored));
}

/// Asserts that an object under a record's key whose bytes are another record's is refused, with
/// both digests named, and that the read asked for that key alone.
/// Catches: the digest check dropped, so a poisoned store serves a wrong tree.
#[tokio::test]
async fn read_refuses_bytes_that_are_not_the_digest() {
    let tree = deep();
    let (asked, _) = &tree.records[0];
    let (other, record) = &tree.records[1];
    let store = LogStore::default();
    store.insert(&tree_record_key(asked), record.encode());
    let err = read_folder_record(&store, asked).await.unwrap_err();
    assert_eq!(
        err,
        TreeStoreError::WrongDigest {
            key: tree_record_key(asked),
            named: *asked,
            actual: *other,
        }
    );
    assert_eq!(
        err.to_string(),
        format!(
            "tree record trees/{asked} hashes to {other}, not to {asked}, the digest it is named by"
        )
    );
    assert_eq!(*store.gets.lock().unwrap(), vec![tree_record_key(asked)]);
}

/// Asserts that a key with no object is `Missing`, apart from an object that hashes to its digest
/// but is not a record (`Unreadable`), and from a get that failed (`Store`).
/// Catches: a missing record reported as a corrupt one, or the reverse.
#[tokio::test]
async fn read_missing_is_not_corrupt() {
    let tree = deep();
    let store = LogStore::default();
    let err = read_folder_record(&store, &tree.root).await.unwrap_err();
    let key = tree_record_key(&tree.root);
    assert_eq!(err, TreeStoreError::Missing { key: key.clone() });
    assert_eq!(
        err.to_string(),
        format!("tree record {key} is not in the store")
    );

    let junk = b"not a record".to_vec();
    let junk_digest = TreeDigest::of(&junk);
    store.insert(&tree_record_key(&junk_digest), junk);
    let err = read_folder_record(&store, &junk_digest).await.unwrap_err();
    let junk_key = tree_record_key(&junk_digest);
    assert_eq!(
        err,
        TreeStoreError::Unreadable {
            key: junk_key.clone(),
            source: RecordError::BadMagic,
        }
    );
    assert_eq!(
        err.to_string(),
        format!("tree record {junk_key} does not read: not a tree record: bad magic")
    );

    let failing = LogStore {
        gets_fail: true,
        ..LogStore::default()
    };
    let err = read_folder_record(&failing, &tree.root).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        format!("tree record {key}: backend error: no answer for {key}")
    );
    assert!(matches!(
        err,
        TreeStoreError::Store {
            source: Error::Other(_),
            ..
        }
    ));

    // A backend's own miss is the same `Missing`.
    let err = read_folder_record(&MemoryBackend::new(), &tree.root)
        .await
        .unwrap_err();
    assert_eq!(err, TreeStoreError::Missing { key });
}

/// Asserts that every record written to a backend reads back equal to the one built, the root's
/// and the empty tree's included.
#[tokio::test]
async fn round_trip_reads_back_every_record_built() {
    for tree in [deep(), build(Vec::new())] {
        let backend = MemoryBackend::new();
        write_tree_records(&backend, &tree).await.unwrap();
        for (digest, record) in &tree.records {
            assert_eq!(read_folder_record(&backend, digest).await.unwrap(), *record);
        }
        assert_eq!(
            read_folder_record(&backend, &tree.root).await.unwrap(),
            *record_of(&tree, tree.root)
        );
    }
}

/// Asserts that a put that fails stops the write with the store's error and the key, that only
/// records whose children are stored are left behind, and that a retry then stores the rest.
/// Catches: a write that goes on past a failed put and stores the parent of a missing record.
#[tokio::test]
async fn a_failed_put_leaves_only_records_whose_children_are_stored() {
    let tree = deep();
    let root = record_of(&tree, tree.root);
    let a_key = tree_record_key(&child_dir(root, "a"));
    let store = LogStore::default();
    *store.full_at.lock().unwrap() = Some(a_key.clone());
    let err = write_tree_records(&store, &tree).await.unwrap_err();
    assert_eq!(
        err,
        TreeStoreError::Store {
            key: a_key.clone(),
            source: Error::Full(a_key.clone()),
        }
    );
    assert_eq!(
        err.to_string(),
        format!("tree record {a_key}: backend is full: {a_key}")
    );
    let stored = store.stored();
    assert!(!stored.contains(&a_key));
    assert!(!stored.contains(&tree_record_key(&tree.root)));
    assert_eq!(
        store.keys_put().last(),
        Some(&a_key),
        "no put after the failed one"
    );
    for (digest, record) in &tree.records {
        if stored.contains(&tree_record_key(digest)) {
            for child in children_in(&tree, record) {
                assert!(stored.contains(&child), "{digest} stored without {child}");
            }
        }
    }

    *store.full_at.lock().unwrap() = None;
    write_tree_records(&store, &tree).await.unwrap();
    let all: BTreeSet<String> = tree
        .records
        .iter()
        .map(|(d, _)| tree_record_key(d))
        .collect();
    assert_eq!(store.stored(), all);
}

/// Asserts that a tree whose records are listed parents first, or whose record is listed under
/// another digest, is refused by name before anything is put.
/// Catches: a hand-made tree stored in an order that leaves a parent without its child, or a
/// record stored under a key its bytes do not hash to.
#[tokio::test]
async fn a_tree_out_of_order_or_misnamed_writes_nothing() {
    let tree = deep();
    let mut reversed = deep();
    reversed.records.reverse();
    let store = LogStore::default();
    let err = write_tree_records(&store, &reversed).await.unwrap_err();
    // The root, first in the reversed list, names `a` first among its directories.
    let first_child = child_dir(record_of(&tree, tree.root), "a");
    assert_eq!(
        err,
        TreeStoreError::ParentFirst {
            parent: tree.root,
            child: first_child,
        }
    );
    assert_eq!(
        err.to_string(),
        format!(
            "tree record {} comes before the record of its child {first_child}",
            tree.root
        )
    );

    let mut misnamed = deep();
    let last = misnamed.records.len() - 1;
    let wrong = TreeDigest::of(b"another");
    let right = misnamed.records[last].0;
    misnamed.records[last].0 = wrong;
    let err = write_tree_records(&store, &misnamed).await.unwrap_err();
    assert_eq!(
        err,
        TreeStoreError::WrongDigest {
            key: tree_record_key(&wrong),
            named: wrong,
            actual: right,
        }
    );
    assert!(store.puts.lock().unwrap().is_empty());
}

/// Asserts that a backend's put of a body that is not the digest named is refused `BadDigest` and
/// stores nothing.
#[tokio::test]
async fn a_backend_refuses_a_body_that_is_not_the_digest_named() {
    let backend = MemoryBackend::new();
    let named = TreeDigest::of(b"named");
    let err = backend
        .put_content("trees/x", &named, Bytes::from_static(b"other"))
        .await
        .unwrap_err();
    assert_eq!(err, Error::BadDigest("trees/x".to_owned()));
    assert_eq!(
        backend.get_content("trees/x").await,
        Err(Error::NotFound("trees/x".to_owned()))
    );
}

/// Asserts that a key a backend holds with other bytes counts as written (the 412 of a
/// create-only put), and that the read of it then refuses those bytes by their digest.
/// Catches: a reader that trusts an object because the writer did not refuse its key.
#[tokio::test]
async fn an_existing_key_with_other_bytes_is_written_and_refused_on_read() {
    let tree = deep();
    let (digest, _) = &tree.records[0];
    let (other, record) = &tree.records[1];
    let backend = MemoryBackend::new();
    crate::Backend::put(
        &backend,
        &tree_record_key(digest),
        Bytes::from(record.encode()),
    )
    .await
    .unwrap();
    write_tree_records(&backend, &tree).await.unwrap();
    assert_eq!(
        read_folder_record(&backend, digest).await,
        Err(TreeStoreError::WrongDigest {
            key: tree_record_key(digest),
            named: *digest,
            actual: *other,
        })
    );
    assert_eq!(
        read_folder_record(&backend, &tree.root).await.unwrap(),
        *record_of(&tree, tree.root)
    );
}
