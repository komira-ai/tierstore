//! The input tree of a job made from a tree of records: what it holds, which records it reads,
//! what it refuses, and that the mount takes it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;

use crate::tree_list::TreeListError;
use crate::{
    BlobSource, BuiltTree, ContentStore, Error, ExtraBlob, InputTree, InputTreeError, Mode,
    NewEntry, NewKind, RecordChild, TreeDigest, TreeImage, TreeLimits, TreeListV2, TreeRecord,
    TreeStoreError, build_tree, input_tree, is_tree_list_v2, tree_list_digest, tree_record_key,
};

/// An in-memory store of records that logs every get.
#[derive(Default)]
struct CountingStore {
    objects: Mutex<BTreeMap<String, Bytes>>,
    gets: Mutex<Vec<String>>,
}

impl CountingStore {
    /// A store holding every record of `tree`.
    async fn of(tree: &BuiltTree) -> Self {
        let store = Self::default();
        for (digest, record) in &tree.records {
            let key = tree_record_key(digest);
            let body = Bytes::from(record.encode());
            store.put_content(&key, digest, body).await.unwrap();
        }
        store
    }

    /// The keys got, sorted, a key got twice listed twice.
    fn gets(&self) -> Vec<String> {
        let mut gets = self.gets.lock().unwrap().clone();
        gets.sort();
        gets
    }
}

impl ContentStore for CountingStore {
    async fn put_content(&self, key: &str, _: &TreeDigest, body: Bytes) -> Result<(), Error> {
        self.objects.lock().unwrap().insert(key.to_owned(), body);
        Ok(())
    }

    async fn get_content(&self, key: &str) -> Result<Bytes, Error> {
        self.gets.lock().unwrap().push(key.to_owned());
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| Error::NotFound(key.to_owned()))
    }
}

fn mode(bits: u16) -> Mode {
    Mode::new(bits).unwrap()
}

fn sha(content: &str) -> TreeDigest {
    TreeDigest::of(content.as_bytes())
}

fn file(path: &str, content: &str, bits: u16) -> NewEntry {
    NewEntry {
        path: path.into(),
        kind: NewKind::File {
            mode: Some(mode(bits)),
            sha256: sha(content),
            size: content.len() as u64,
            from: None,
        },
    }
}

fn dir(path: &str, bits: u16) -> NewEntry {
    NewEntry {
        path: path.into(),
        kind: NewKind::Dir {
            mode: Some(mode(bits)),
        },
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

/// Three levels below the root, with siblings at each: `src` (0750) beside `docs` and `README`,
/// `src/lib` (0700) beside `src/bin` and `src/main.rs`, and in `src/lib` files, a link, a file
/// of size 0 and `deep`, which holds a file and an empty directory (0711).
fn tree() -> BuiltTree {
    let entries = vec![
        file("README", "readme", 0o644),
        file("docs/guide.md", "guide", 0o644),
        dir("src", 0o750),
        file("src/main.rs", "main", 0o644),
        file("src/bin/tool.rs", "tool", 0o644),
        dir("src/lib", 0o700),
        file("src/lib/a.rs", "a", 0o755),
        file("src/lib/b.rs", "b", 0o644),
        link("src/lib/link", "a.rs"),
        file("src/lib/zero", "", 0o644),
        file("src/lib/deep/x.rs", "x", 0o644),
        dir("src/lib/deep/empty", 0o711),
    ];
    build_tree(None, entries, &TreeLimits::default()).unwrap()
}

/// The digest of the directory at `path` of `tree` (the root for "").
fn digest_at(tree: &BuiltTree, path: &str) -> TreeDigest {
    let records: BTreeMap<String, &TreeRecord> = tree
        .records
        .iter()
        .map(|(digest, record)| (digest.to_string(), record))
        .collect();
    let mut digest = tree.root;
    for name in path.split('/').filter(|name| !name.is_empty()) {
        let record = records[&digest.to_string()];
        digest = record
            .children()
            .iter()
            .find_map(|child| match child {
                RecordChild::Dir { name: n, digest } if n == name => Some(*digest),
                _ => None,
            })
            .unwrap();
    }
    digest
}

/// The keys of the records of the directories at `paths` of `tree`, sorted.
fn record_keys(tree: &BuiltTree, paths: &[&str]) -> Vec<String> {
    let mut keys: Vec<String> = paths
        .iter()
        .map(|path| tree_record_key(&digest_at(tree, path)))
        .collect();
    keys.sort();
    keys
}

/// What an entry of a made tree is, as the tests compare it.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Dir(u16),
    File {
        mode: u16,
        size: u64,
        sha256: TreeDigest,
        source: Option<(String, u64)>,
    },
    Link(String),
}

/// Every entry below the root of the version 2 list `bytes`, by path, as its reader reads it.
fn entries_of(bytes: &[u8]) -> BTreeMap<String, Seen> {
    let list = TreeListV2::open(bytes).unwrap();
    let built = list.build(&TreeLimits::default(), |_| {}).unwrap();
    let records: BTreeMap<String, &TreeRecord> = built
        .records
        .iter()
        .map(|(digest, record)| (digest.to_string(), record))
        .collect();
    let sources: BTreeMap<&str, Option<(String, u64)>> = built
        .files
        .iter()
        .map(|file| {
            let source = file.source.as_ref();
            let source = source.map(|source| (source.key.to_string(), source.offset));
            (file.path.as_str(), source)
        })
        .collect();
    let mut seen = BTreeMap::new();
    let mut stack = vec![(String::new(), built.root)];
    while let Some((path, digest)) = stack.pop() {
        for child in records[&digest.to_string()].children() {
            let at = if path.is_empty() {
                child.name().to_owned()
            } else {
                format!("{path}/{}", child.name())
            };
            let entry = match child {
                RecordChild::Dir { digest, .. } => {
                    stack.push((at.clone(), *digest));
                    Seen::Dir(records[&digest.to_string()].mode().bits())
                }
                RecordChild::File {
                    mode, size, sha256, ..
                } => Seen::File {
                    mode: mode.bits(),
                    size: *size,
                    sha256: *sha256,
                    source: sources[at.as_str()].clone(),
                },
                RecordChild::Symlink { target, .. } => Seen::Link(target.clone()),
            };
            seen.insert(at, entry);
        }
    }
    seen
}

/// A file of the tree as the made tree has it: read from the whole object `cas/l/<sha256>`, or
/// from nothing for size 0.
fn tree_file(content: &str, bits: u16) -> Seen {
    let sha256 = sha(content);
    let source = (!content.is_empty()).then(|| (format!("cas/l/{sha256}"), 0));
    Seen::File {
        mode: bits,
        size: content.len() as u64,
        sha256,
        source,
    }
}

fn extra(path: &str, content: &str, from: Option<(&str, u64)>) -> ExtraBlob {
    ExtraBlob {
        path: path.into(),
        sha256: sha(content),
        size: content.len() as u64,
        mode: mode(0o644),
        from: from.map(|(key, offset)| BlobSource {
            key: Arc::from(key),
            offset,
        }),
    }
}

fn strings(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

async fn make(
    store: &CountingStore,
    tree: &BuiltTree,
    paths: &[&str],
    extras: &[ExtraBlob],
) -> Result<InputTree, InputTreeError> {
    input_tree(store, tree.root, &strings(paths), extras).await
}

/// Asserts that the list holds the paths asked for, the directories above them with the modes of
/// their records, and the extra blobs, and nothing else: no sibling of a path (`src/lib/b.rs`,
/// `src/main.rs`, `docs`, `src/bin`) and not the rest of a directory a path is in. An extra blob
/// with a source is read from it, one without from `cas/l/<sha256>`, and a directory only an
/// extra blob implies is 0755.
#[tokio::test]
async fn input_tree_holds_exactly_the_paths_asked_for() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let extras = [
        extra("src/gen/out.h", "out", Some(("packs/p1", 10))),
        extra("out/dep.a", "dep!", None),
    ];
    let made = make(
        &store,
        &tree,
        &["src/lib/a.rs", "README", "src/lib/link"],
        &extras,
    )
    .await
    .unwrap();
    let expected = BTreeMap::from([
        ("README".to_owned(), tree_file("readme", 0o644)),
        ("out".to_owned(), Seen::Dir(0o755)),
        ("out/dep.a".to_owned(), tree_file("dep!", 0o644)),
        ("src".to_owned(), Seen::Dir(0o750)),
        ("src/gen".to_owned(), Seen::Dir(0o755)),
        (
            "src/gen/out.h".to_owned(),
            Seen::File {
                mode: 0o644,
                size: 3,
                sha256: sha("out"),
                source: Some(("packs/p1".to_owned(), 10)),
            },
        ),
        ("src/lib".to_owned(), Seen::Dir(0o700)),
        ("src/lib/a.rs".to_owned(), tree_file("a", 0o755)),
        ("src/lib/link".to_owned(), Seen::Link("a.rs".to_owned())),
    ]);
    assert_eq!(entries_of(&made.bytes), expected);
}

/// Asserts that the records read are exactly those of the root and of the directories on the
/// paths, each once though four paths share them: not `docs`, `src/bin` or `src/lib/deep`, which
/// are siblings on no path.
#[tokio::test]
async fn input_tree_reads_only_the_folders_on_its_paths() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let paths = ["src/lib/b.rs", "README", "src/lib/a.rs", "src/main.rs"];
    make(&store, &tree, &paths, &[]).await.unwrap();
    assert_eq!(store.gets(), record_keys(&tree, &["", "src", "src/lib"]));
}

/// Asserts that a path that is a directory brings in everything below it, an empty directory, a
/// file of size 0 and a link among them, each directory with the mode of its record, and that the
/// records below it are read, each once though a second path lies in it.
#[tokio::test]
async fn a_directory_path_includes_its_subtree_and_reads_its_folders() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let made = make(&store, &tree, &["src/lib", "src/lib/deep/x.rs"], &[])
        .await
        .unwrap();
    let expected = BTreeMap::from([
        ("src".to_owned(), Seen::Dir(0o750)),
        ("src/lib".to_owned(), Seen::Dir(0o700)),
        ("src/lib/a.rs".to_owned(), tree_file("a", 0o755)),
        ("src/lib/b.rs".to_owned(), tree_file("b", 0o644)),
        ("src/lib/deep".to_owned(), Seen::Dir(0o755)),
        ("src/lib/deep/empty".to_owned(), Seen::Dir(0o711)),
        ("src/lib/deep/x.rs".to_owned(), tree_file("x", 0o644)),
        ("src/lib/link".to_owned(), Seen::Link("a.rs".to_owned())),
        ("src/lib/zero".to_owned(), tree_file("", 0o644)),
    ]);
    assert_eq!(entries_of(&made.bytes), expected);
    let read = ["", "src", "src/lib", "src/lib/deep", "src/lib/deep/empty"];
    assert_eq!(store.gets(), record_keys(&tree, &read));
}

/// Asserts that an extra blob is refused, naming both paths, where it is a path of the tree
/// (asked for or not), lies below a file or a link of the tree, or is a directory of the tree;
/// and where two extra blobs have one path or one lies below the other.
#[tokio::test]
async fn extra_blob_collision_is_an_error() {
    let tree = tree();
    let collision = |extra: &str, tree: &str| InputTreeError::Collision {
        extra: extra.to_owned(),
        tree: tree.to_owned(),
    };
    let extras = |extra: &str, other: &str| InputTreeError::Extras {
        extra: extra.to_owned(),
        other: other.to_owned(),
    };
    let cases = [
        (
            vec!["src/lib/a.rs"],
            vec!["src/main.rs"],
            collision("src/main.rs", "src/main.rs"),
        ),
        (
            vec!["src/lib/a.rs"],
            vec!["src/lib/a.rs"],
            collision("src/lib/a.rs", "src/lib/a.rs"),
        ),
        (
            vec!["README"],
            vec!["README/x"],
            collision("README/x", "README"),
        ),
        (
            vec!["src/lib/a.rs"],
            vec!["src/lib/link/x"],
            collision("src/lib/link/x", "src/lib/link"),
        ),
        (
            vec!["src/lib/a.rs"],
            vec!["src/lib"],
            collision("src/lib", "src/lib"),
        ),
        (vec!["README"], vec!["o/a", "o/a"], extras("o/a", "o/a")),
        (vec!["README"], vec!["o/a/b", "o"], extras("o/a/b", "o")),
    ];
    for (paths, blobs, expected) in cases {
        let store = CountingStore::of(&tree).await;
        let blobs: Vec<ExtraBlob> = blobs.iter().map(|path| extra(path, "e", None)).collect();
        let got = make(&store, &tree, &paths, &blobs).await.unwrap_err();
        assert_eq!(got, expected, "{paths:?} {blobs:?}");
    }
    let store = CountingStore::of(&tree).await;
    let blobs = [extra("src/main.rs", "e", None)];
    let got = make(&store, &tree, &["src/lib/a.rs"], &blobs).await;
    assert_eq!(
        got.unwrap_err().to_string(),
        "extra blob \"src/main.rs\" collides with \"src/main.rs\" of the tree"
    );
}

/// Asserts that an extra blob in a directory of the tree on no path is placed without reading that
/// directory's record (its directory is 0755), and that extra blobs with no path read nothing.
#[tokio::test]
async fn an_extra_blob_below_a_folder_on_no_path_reads_nothing_more() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let blobs = [
        extra("docs/new.md", "new", None),
        extra("src/lib/c.rs", "c", None),
    ];
    let made = make(&store, &tree, &["README", "src/lib/a.rs"], &blobs)
        .await
        .unwrap();
    let seen = entries_of(&made.bytes);
    assert_eq!(seen["docs"], Seen::Dir(0o755));
    assert_eq!(seen["docs/new.md"], tree_file("new", 0o644));
    assert_eq!(seen["src/lib/c.rs"], tree_file("c", 0o644));
    assert!(!seen.contains_key("docs/guide.md"));
    assert_eq!(store.gets(), record_keys(&tree, &["", "src", "src/lib"]));

    let store = CountingStore::of(&tree).await;
    let made = make(&store, &tree, &[], &blobs).await.unwrap();
    assert_eq!(entries_of(&made.bytes).len(), 5);
    assert_eq!(store.gets(), Vec::<String>::new());
}

/// Asserts that a path not in the tree is refused by name (the empty path, an empty name, a name
/// a directory lacks), the first in sorted order whatever the order asked; and that a path below a
/// file or a link names the path and the file or link.
#[tokio::test]
async fn missing_path_names_the_path() {
    let tree = tree();
    let missing = |path: &str| InputTreeError::Missing(path.to_owned());
    let through = |path: &str, through: &str| InputTreeError::ThroughFile {
        path: path.to_owned(),
        through: through.to_owned(),
    };
    let cases = [
        (vec!["src/nope"], missing("src/nope")),
        (vec![""], missing("")),
        (vec!["src//lib"], missing("src//lib")),
        (vec!["zzz", "README", "aaa"], missing("aaa")),
        (vec!["README/x"], through("README/x", "README")),
        (
            vec!["src/lib/link/a.rs"],
            through("src/lib/link/a.rs", "src/lib/link"),
        ),
    ];
    for (paths, expected) in cases {
        let store = CountingStore::of(&tree).await;
        let got = make(&store, &tree, &paths, &[]).await.unwrap_err();
        assert_eq!(got, expected, "{paths:?}");
    }
    let store = CountingStore::of(&tree).await;
    let got = make(&store, &tree, &["src/nope"], &[]).await.unwrap_err();
    assert_eq!(got.to_string(), "path \"src/nope\" is not in the tree");
    let got = make(&store, &tree, &["README/x"], &[]).await.unwrap_err();
    assert_eq!(
        got.to_string(),
        "path \"README/x\" goes through \"README\", which is not a directory"
    );
}

/// Asserts that a record the store does not have, on a path or below a directory path, is
/// refused with its key, and nothing is made.
#[tokio::test]
async fn a_record_not_in_the_store_is_an_error_naming_its_key() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let key = tree_record_key(&digest_at(&tree, "src/lib"));
    store.objects.lock().unwrap().remove(&key);
    let got = make(&store, &tree, &["src/lib/a.rs"], &[])
        .await
        .unwrap_err();
    assert_eq!(
        got,
        InputTreeError::Store(TreeStoreError::Missing { key: key.clone() })
    );
    assert_eq!(
        got.to_string(),
        format!("input tree: tree record {key} is not in the store")
    );

    let store = CountingStore::of(&tree).await;
    let key = tree_record_key(&digest_at(&tree, "src/lib/deep"));
    store.objects.lock().unwrap().remove(&key);
    let got = make(&store, &tree, &["src/lib"], &[]).await.unwrap_err();
    assert_eq!(got, InputTreeError::Store(TreeStoreError::Missing { key }));
}

/// Asserts that the same paths and blobs in another order, with a path asked twice and one below
/// another, give the same bytes, key and digest.
#[tokio::test]
async fn same_inputs_give_the_same_bytes_and_key() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let blobs = [
        extra("out/b", "b-out", None),
        extra("out/a", "a-out", Some(("packs/p", 4))),
    ];
    let first = make(&store, &tree, &["src/lib", "README", "src/main.rs"], &blobs)
        .await
        .unwrap();
    let reversed = [blobs[1].clone(), blobs[0].clone()];
    let paths = ["src/main.rs", "src/lib/a.rs", "README", "src/lib", "README"];
    let second = make(&store, &tree, &paths, &reversed).await.unwrap();
    assert_eq!(first, second);
}

/// Asserts that the list is one the mount takes: it is a version 2 list, the key is
/// `cas/l/<SHA-256 of the bytes>` and names the digest, the mount provider's walk under the
/// default limits opens it with every file of size above 0 handed out as a span, and the mount's
/// check of a tree's image accepts it.
#[tokio::test]
async fn the_input_tree_opens_as_the_mount_takes_it() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let blobs = [extra("out/dep.a", "dep", None)];
    let made = make(&store, &tree, &["src/lib", "README"], &blobs)
        .await
        .unwrap();
    assert!(is_tree_list_v2(&made.bytes));
    assert_eq!(made.digest, TreeDigest::of(&made.bytes));
    assert_eq!(made.key, format!("cas/l/{}", made.digest));
    assert_eq!(tree_list_digest(&made.key), Some(made.digest));
    let mut spans = 0;
    let bytes = Bytes::from(made.bytes.clone());
    let image = TreeImage::open(bytes.clone(), &TreeLimits::default(), |_| spans += 1).unwrap();
    // README, out/dep.a, a.rs, b.rs, deep/x.rs, and zero, which has no span.
    assert_eq!(image.files(), 6);
    assert_eq!(spans, 5);
    TreeImage::checked(bytes).unwrap();
}

/// Asserts that no paths and no blobs give the list of an empty tree, which reads nothing and
/// which the mount takes.
#[tokio::test]
async fn no_paths_and_no_blobs_give_an_empty_tree() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let made = make(&store, &tree, &[], &[]).await.unwrap();
    assert!(TreeListV2::open(&made.bytes).unwrap().is_empty());
    assert!(
        TreeImage::checked(Bytes::from(made.bytes))
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.gets(), Vec::<String>::new());
}

/// Asserts that an extra blob is refused by path for a path the list cannot hold, and for a source
/// a file cannot have, and that a key of 1024 bytes, the longest, is taken.
#[tokio::test]
async fn an_extra_blob_with_a_bad_path_or_source_is_refused() {
    let tree = tree();
    let store = CountingStore::of(&tree).await;
    let long = "p".repeat(4097);
    for path in ["", "a//b", "../x", "a/./b", "a/\0", long.as_str()] {
        let got = make(&store, &tree, &[], &[extra(path, "e", None)]).await;
        assert_eq!(got, Err(InputTreeError::BadPath(path.to_owned())));
    }
    let key_1024 = "k".repeat(1024);
    let key_1025 = "k".repeat(1025);
    let bad = [
        extra("x", "", Some(("packs/p", 0))),
        extra("x", "e", Some(("", 0))),
        extra("x", "e", Some((key_1025.as_str(), 0))),
        extra("x", "e", Some(("packs/p", u64::MAX))),
    ];
    for blob in bad {
        let got = make(&store, &tree, &[], std::slice::from_ref(&blob)).await;
        assert_eq!(
            got,
            Err(InputTreeError::BadSource("x".to_owned())),
            "{blob:?}"
        );
    }
    let got = make(&store, &tree, &[], &[extra("x", "", None)]).await;
    assert_eq!(entries_of(&got.unwrap().bytes)["x"], tree_file("", 0o644));
    let blob = extra("x", "e", Some((key_1024.as_str(), u64::MAX - 1)));
    let made = make(&store, &tree, &[], &[blob]).await.unwrap();
    let expected = Seen::File {
        mode: 0o644,
        size: 1,
        sha256: sha("e"),
        source: Some((key_1024, u64::MAX - 1)),
    };
    assert_eq!(entries_of(&made.bytes)["x"], expected);
    let name = "n".repeat(256);
    let got = make(&store, &tree, &[], &[extra(&name, "e", None)]).await;
    assert_eq!(
        got,
        Err(InputTreeError::Encode(TreeListError::NameTooLong(name)))
    );
}
