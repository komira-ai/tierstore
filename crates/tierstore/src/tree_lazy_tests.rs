//! Tests of the lazy tree: what each call fetches, the sharing of a first fetch, the numbers and
//! their rule, the failures of a fetch and that none is kept, the cap of the cache and its order,
//! and that every answer is the one the TSTREE image of the same tree gives.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use tokio::sync::Semaphore;

use super::*;
use crate::tree_image::tests::{dir, empty_file, file, link};
use crate::{BuiltTree, ListEntry, MemoryBackend, TreeLimits, TreeList, build_tree};

/// The tree the tests read: every kind of entry, a setuid file, a sticky and an empty directory,
/// and `p` and `r`, two directories at two paths with one record (and so `p/q` and `r/q` too).
/// Its directories have nine distinct records: the root, `a`, `a/b`, `a/b/c`, `bin`, `d`, `p`
/// (and `r`), `p/q` (and `r/q`) and `t`. The root's children, sorted: `a`, `bin`, `d`, `empty`,
/// `p`, `r`, `s`, `t`.
fn entries() -> Vec<ListEntry> {
    vec![
        file("a/b/c/one", 0o644, 3, "k1", 0, 1),
        link("a/b/to-one", "c/one"),
        file("a/x", 0o755, 5, "k1", 10, 2),
        file("bin/tool", 0o4755, 7, "k2", 0, 3),
        dir("d", 0o700),
        empty_file("empty"),
        file("p/q/f", 0o644, 4, "k2", 20, 4),
        file("r/q/f", 0o644, 4, "k2", 20, 4),
        link("s", "a/x"),
        dir("t", 0o1777),
        file("t/z", 0o600, 1, "k1", 30, 5),
    ]
}

/// The records of [`entries`].
fn built() -> BuiltTree {
    let entries = TreeList { entries: entries() }.into_entries().unwrap();
    build_tree(None, entries, &TreeLimits::default()).unwrap()
}

/// The distinct records of [`entries`].
const RECORDS: usize = 9;

/// What the bytes [`Fault::Corrupt`] gives are.
const CORRUPT: &[u8] = b"TSTR\x01 not the record";

/// What a fetch of [`Records`] gives instead of the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// The source fails.
    Unavailable,
    /// The source answers [`CORRUPT`].
    Corrupt,
}

/// A source of folder records that logs every fetch, can be told to fail them, and can hold
/// them at a gate until a test lets them through.
struct Records {
    objects: HashMap<TreeDigest, Bytes>,
    fetched: Mutex<Vec<TreeDigest>>,
    fault: Mutex<Option<Fault>>,
    gate: Option<Semaphore>,
}

impl Records {
    /// The records of `tree`, given at once.
    fn of(tree: &BuiltTree) -> Arc<Self> {
        Arc::new(Self::gated(tree, None))
    }

    /// The records of `tree`, each fetch first taking a permit of `gate` if there is one.
    fn gated(tree: &BuiltTree, gate: Option<Semaphore>) -> Self {
        let objects = tree
            .records
            .iter()
            .map(|(digest, record)| (*digest, Bytes::from(record.encode())))
            .collect();
        Self::holding(objects, gate)
    }

    /// A source of `objects`.
    fn holding(objects: HashMap<TreeDigest, Bytes>, gate: Option<Semaphore>) -> Self {
        Self {
            objects,
            fetched: Mutex::default(),
            fault: Mutex::default(),
            gate,
        }
    }

    /// The digests fetched, in order.
    fn fetched(&self) -> Vec<TreeDigest> {
        self.fetched.lock().unwrap().clone()
    }

    fn set_fault(&self, fault: Option<Fault>) {
        *self.fault.lock().unwrap() = fault;
    }
}

impl FolderSource for Records {
    async fn folder(&self, digest: &TreeDigest) -> Result<Bytes, Error> {
        self.fetched.lock().unwrap().push(*digest);
        if let Some(gate) = &self.gate {
            gate.acquire().await.unwrap().forget();
        }
        let fault = *self.fault.lock().unwrap();
        match fault {
            Some(Fault::Unavailable) => Err(Error::Other(format!("no answer for {digest}"))),
            Some(Fault::Corrupt) => Ok(Bytes::from_static(CORRUPT)),
            None => self
                .objects
                .get(digest)
                .cloned()
                .ok_or_else(|| Error::NotFound(tree_record_key(digest))),
        }
    }
}

/// A tree over `source` from `root`, keeping at most `records` records.
fn lazy<S: FolderSource>(source: &Arc<S>, root: TreeDigest, records: usize) -> LazyTree<S> {
    let limits = LazyLimits {
        records: NonZeroUsize::new(records).unwrap(),
        ..LazyLimits::default()
    };
    LazyTree::new(Arc::clone(source), root, limits)
}

/// The node at `path` (names joined by `/`, empty for the root), by lookups from the root.
async fn walk<S: FolderSource>(tree: &LazyTree<S>, path: &str) -> LazyNode {
    let mut node = tree.root();
    for name in path.split('/').filter(|name| !name.is_empty()) {
        node = tree
            .lookup(&node, name)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no {name} on the path {path}"));
    }
    node
}

/// The digest of directory `node`'s record.
fn record_of(node: &LazyNode) -> TreeDigest {
    match node.kind {
        Kind::Dir(digest) => digest,
        _ => panic!("{node:?} is not a directory"),
    }
}

/// `name` below `path`.
fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
}

/// Every path of the tree with its node as a listing gives it, each directory before its
/// children, by listings from the root.
async fn listed<S: FolderSource>(tree: &LazyTree<S>) -> Vec<(String, LazyNode)> {
    let mut out = vec![(String::new(), tree.root())];
    let mut at = 0;
    while let Some((path, node)) = out.get(at).cloned() {
        if node.is_dir() {
            for (name, child) in tree.list(&node).await.unwrap() {
                out.push((join(&path, &name), child));
            }
        }
        at += 1;
    }
    out
}

/// Asserts that the root is had with no fetch, and that each lookup on a path fetches the record
/// of the directory it looks in and nothing else: not a sibling's, and not the record of the
/// directory it finds.
/// Catches: a lookup that reads the record of the child it finds, or of its siblings.
#[tokio::test]
async fn lookup_fetches_one_record_per_directory_on_the_path() {
    let built = built();
    let source = Records::of(&built);
    let tree = lazy(&source, built.root, 64);
    let root = tree.root();
    assert!(root.is_dir());
    assert_eq!(root.number(), NodeNumber::ROOT);
    assert!(source.fetched().is_empty());

    let a = tree.lookup(&root, "a").await.unwrap().unwrap();
    assert_eq!(source.fetched(), [built.root]);
    let b = tree.lookup(&a, "b").await.unwrap().unwrap();
    assert_eq!(source.fetched(), [built.root, record_of(&a)]);
    let c = tree.lookup(&b, "c").await.unwrap().unwrap();
    assert!(c.is_dir());
    assert_eq!(
        source.fetched(),
        [built.root, record_of(&a), record_of(&b)],
        "the lookup of a directory does not read the directory it finds"
    );
    let one = tree.lookup(&c, "one").await.unwrap().unwrap();
    assert_eq!(
        source.fetched(),
        [built.root, record_of(&a), record_of(&b), record_of(&c)]
    );
    assert_eq!(one.file().map(|span| span.size), Some(3));
    assert_eq!(tree.cached(), 4);
}

/// Asserts that once a directory's record is kept, lookups of present and absent names in it, its
/// listing and its stat fetch nothing.
/// Catches: a record fetched again for each call.
#[tokio::test]
async fn a_second_lookup_in_a_cached_directory_fetches_nothing() {
    let built = built();
    let source = Records::of(&built);
    let tree = lazy(&source, built.root, 64);
    let root = tree.root();
    let a = tree.lookup(&root, "a").await.unwrap().unwrap();
    assert_eq!(source.fetched(), [built.root]);

    assert_eq!(tree.lookup(&root, "a").await.unwrap(), Some(a));
    assert!(tree.lookup(&root, "bin").await.unwrap().is_some());
    assert_eq!(tree.lookup(&root, "absent").await.unwrap(), None);
    assert_eq!(tree.lookup(&root, "").await.unwrap(), None);
    assert_eq!(tree.list(&root).await.unwrap().len(), 8);
    assert_eq!(
        tree.stat(&root).await.unwrap(),
        LazyStat::Dir {
            mode: Mode::DIR,
            entries: 8
        }
    );
    assert_eq!(source.fetched(), [built.root]);
}

/// Asserts that two lookups that both need the root's record before it is had wait for one fetch
/// of it, and both get their answer from it.
/// Catches: each caller fetching the record for itself.
#[tokio::test]
async fn concurrent_first_lookups_share_one_fetch() {
    let built = built();
    let source = Arc::new(Records::gated(&built, Some(Semaphore::new(0))));
    let tree = lazy(&source, built.root, 64);
    let root = tree.root();
    // `join!` polls in order: the first lookup starts the fetch and waits at the gate, the
    // second waits on the first's fetch, and then the gate lets through as many fetches as were
    // asked for (one per lookup if each fetched its own).
    let (a, bin, ()) = futures::join!(tree.lookup(&root, "a"), tree.lookup(&root, "bin"), async {
        source.gate.as_ref().unwrap().add_permits(2);
    });
    assert!(a.unwrap().unwrap().is_dir());
    assert!(bin.unwrap().unwrap().is_dir());
    assert_eq!(source.fetched(), [built.root]);
}

/// Asserts the bytes of the numbering rule: the root is 0, and a child's number is the first 8
/// bytes, little-endian, of the SHA-256 of the domain, its directory's number and its index.
/// Catches: a change of the rule, which would renumber every entry across a hand-over.
#[test]
fn the_number_of_a_child_is_the_hash_of_its_directorys_number_and_its_place() {
    assert_eq!(NodeNumber::ROOT.get(), 0);
    let first = NodeNumber::ROOT.child(0);
    assert_eq!(first.get(), 0xff53_3f1e_7bc7_27c7);
    assert_eq!(first.child(1).get(), 0xffb2_da2c_a7f3_1716);
    assert_eq!(NodeNumber::ROOT.child(1).get(), 0x8313_eadc_3e53_3f19);
}

/// Asserts that a second reader, which looks every path up in the reverse order of the first's
/// listings and keeps one record at a time, gives every path the number the first gave it; that
/// a lookup and a listing agree; and that the numbers of the tree are all distinct, the entries
/// of `p` and `r`, which share their records, included.
/// Catches: a number that depends on the order of the lookups, or only on the record that holds
/// the entry.
#[tokio::test]
async fn numbers_are_the_same_in_a_second_reader_made_in_another_order() {
    let built = built();
    let first = lazy(&Records::of(&built), built.root, 64);
    let numbers: BTreeMap<String, NodeNumber> = listed(&first)
        .await
        .into_iter()
        .map(|(path, node)| (path, node.number()))
        .collect();
    assert_eq!(numbers.len(), 20, "{numbers:?}");

    let second = lazy(&Records::of(&built), built.root, 1);
    let mut again = BTreeMap::new();
    for path in numbers.keys().rev() {
        again.insert(path.clone(), walk(&second, path).await.number());
    }
    assert_eq!(again, numbers);
    let distinct: BTreeSet<NodeNumber> = numbers.values().copied().collect();
    assert_eq!(distinct.len(), numbers.len());
    assert_eq!(numbers[""], NodeNumber::ROOT);
    assert_eq!(numbers["a"], NodeNumber::ROOT.child(0));
    assert_eq!(
        numbers["p/q/f"],
        NodeNumber::ROOT.child(4).child(0).child(0)
    );
    assert_eq!(
        numbers["r/q/f"],
        NodeNumber::ROOT.child(5).child(0).child(0)
    );
    let p = walk(&second, "p/q").await;
    let r = walk(&second, "r/q").await;
    assert_eq!(record_of(&p), record_of(&r), "one record at two paths");
}

/// Asserts that bytes that do not hash to the record's digest fail the call that fetched them,
/// and the next call, which fetches again, also while they are still served; and that once the
/// source gives the record the next call succeeds and the record is then kept.
/// Catches: a failed fetch kept in the cache, failing every later call.
#[tokio::test]
async fn a_corrupt_record_fails_the_call_and_the_next_call_after_the_source_is_fixed_succeeds() {
    let built = built();
    let source = Records::of(&built);
    let tree = lazy(&source, built.root, 64);
    let root = tree.root();
    let wrong = || {
        LazyError::Record(TreeStoreError::WrongDigest {
            key: tree_record_key(&built.root),
            named: built.root,
            actual: TreeDigest::of(CORRUPT),
        })
    };
    source.set_fault(Some(Fault::Corrupt));
    assert_eq!(tree.lookup(&root, "a").await, Err(wrong()));
    assert_eq!(tree.list(&root).await, Err(wrong()));
    assert_eq!(source.fetched(), [built.root, built.root]);

    source.set_fault(None);
    assert!(tree.lookup(&root, "a").await.unwrap().is_some());
    assert!(tree.lookup(&root, "s").await.unwrap().is_some());
    assert_eq!(source.fetched(), [built.root; 3]);
}

/// Asserts that a fetch the source fails fails the call with the source's error and the record's
/// key, by exact text, and that the next call fetches again and succeeds.
/// Catches: a failure of the source kept for the record.
#[tokio::test]
async fn a_failed_fetch_fails_the_call_and_the_next_call_fetches_again() {
    let built = built();
    let source = Records::of(&built);
    let tree = lazy(&source, built.root, 64);
    let root = tree.root();
    source.set_fault(Some(Fault::Unavailable));
    let key = tree_record_key(&built.root);
    let failed = tree.stat(&root).await.unwrap_err();
    assert_eq!(
        failed,
        LazyError::Record(TreeStoreError::Store {
            key: key.clone(),
            source: Error::Other(format!("no answer for {}", built.root)),
        })
    );
    assert_eq!(
        failed.to_string(),
        format!(
            "tree record {key}: backend error: no answer for {}",
            built.root
        )
    );
    source.set_fault(None);
    assert_eq!(
        tree.stat(&root).await,
        Ok(LazyStat::Dir {
            mode: Mode::DIR,
            entries: 8
        })
    );
    assert_eq!(source.fetched(), [built.root; 2]);
}

/// Asserts that a record the source does not have is missing, and that bytes that hash to the
/// digest but are not a record are refused as unreadable.
/// Catches: a record taken from bytes that are not one.
#[tokio::test]
async fn a_missing_or_unreadable_record_says_which() {
    let built = built();
    let empty = Arc::new(Records::holding(HashMap::new(), None));
    let missing = lazy(&empty, built.root, 64);
    assert_eq!(
        missing.list(&missing.root()).await,
        Err(LazyError::Record(TreeStoreError::Missing {
            key: tree_record_key(&built.root)
        }))
    );

    let bytes = Bytes::from_static(b"not a record");
    let digest = TreeDigest::of(&bytes);
    let source = Arc::new(Records::holding(HashMap::from([(digest, bytes)]), None));
    let tree = lazy(&source, digest, 64);
    assert_eq!(
        tree.lookup(&tree.root(), "a").await,
        Err(LazyError::Record(TreeStoreError::Unreadable {
            key: tree_record_key(&digest),
            source: RecordError::BadMagic,
        }))
    );
}

/// Asserts that a record with more children than `max_dir_entries` is refused with the text of
/// the build's refusal, and that one with exactly that many is read.
/// Catches: a directory over the limit served, or one at the limit refused.
#[tokio::test]
async fn a_record_over_max_dir_entries_is_refused_and_one_at_it_is_read() {
    let built = built();
    let source = Records::of(&built);
    let at = LazyTree::new(
        Arc::clone(&source),
        built.root,
        LazyLimits {
            max_dir_entries: 8,
            ..LazyLimits::default()
        },
    );
    assert_eq!(at.list(&at.root()).await.unwrap().len(), 8);

    let over = LazyTree::new(
        Arc::clone(&source),
        built.root,
        LazyLimits {
            max_dir_entries: 7,
            ..LazyLimits::default()
        },
    );
    let refused = over.lookup(&over.root(), "a").await.unwrap_err();
    let key = tree_record_key(&built.root);
    assert_eq!(
        refused.to_string(),
        format!("tree record {key} does not read: directory too large at \"{key}\"")
    );
    let a = walk(&over, "").await;
    assert_eq!(over.stat(&a).await, Err(refused));
}

/// Asserts that a lookup or a listing of a file or a link is refused as not a directory, by exact
/// text, and that a file's or a link's stat is answered from the node with no fetch.
/// Catches: a file read as a directory, or a fetch for the stat of a file.
#[tokio::test]
async fn a_file_or_link_is_not_a_directory_and_its_stat_fetches_nothing() {
    let built = built();
    let source = Records::of(&built);
    let tree = lazy(&source, built.root, 64);
    let x = walk(&tree, "a/x").await;
    let s = walk(&tree, "s").await;
    let fetched = source.fetched();
    let not = LazyError::NotADirectory(x.number().get());
    assert_eq!(
        not.to_string(),
        format!("node {:#018x} is not a directory", x.number().get())
    );
    assert_eq!(tree.lookup(&x, "y").await, Err(not));
    assert_eq!(
        tree.list(&s).await,
        Err(LazyError::NotADirectory(s.number().get()))
    );
    let span = FileSpan {
        sha256: crate::tree_image::tests::digest(2),
        size: 5,
        mode: Mode::new(0o755).unwrap(),
    };
    assert_eq!(x.file(), Some(&span));
    assert_eq!(tree.stat(&x).await, Ok(LazyStat::File(span)));
    assert_eq!(s.target(), Some("a/x"));
    assert_eq!(tree.stat(&s).await, Ok(LazyStat::Symlink { len: 3 }));
    assert_eq!(source.fetched(), fetched);
}

/// Asserts that a reader that keeps two records, walking every path of the tree (more
/// directories than two), never keeps more than two, ends with two, refetches what it dropped,
/// and gives every path the number and the attributes a reader that keeps them all gives.
/// Catches: a cache that grows past its cap, or an answer that changes when a record is
/// dropped and fetched again.
#[tokio::test]
async fn walking_more_directories_than_the_cap_keeps_the_cached_count_at_the_cap() {
    let built = built();
    let whole = lazy(&Records::of(&built), built.root, 64);
    let mut expected = Vec::new();
    for (path, node) in listed(&whole).await {
        let stat = whole.stat(&node).await.unwrap();
        expected.push((path, node, stat));
    }
    assert_eq!(whole.cached(), RECORDS);

    let source = Records::of(&built);
    let capped = lazy(&source, built.root, 2);
    for (path, node, stat) in &expected {
        let found = walk(&capped, path).await;
        assert_eq!(found, *node, "{path}");
        assert_eq!(capped.stat(&found).await.unwrap(), *stat, "{path}");
        assert!(capped.cached() <= 2, "{path}: {}", capped.cached());
    }
    assert_eq!(capped.cached(), 2);
    assert!(
        source.fetched().len() > RECORDS,
        "{}",
        source.fetched().len()
    );
}

/// Asserts that at the cap the record used longest ago is dropped, not the one fetched first: the
/// root, fetched first and used again since, stays, and `a`, used less recently, goes and is
/// fetched again.
/// Catches: a cache that drops in the order of fetching.
#[tokio::test]
async fn the_record_used_longest_ago_is_dropped_first() {
    let built = built();
    let source = Records::of(&built);
    let tree = lazy(&source, built.root, 2);
    let root = tree.root();
    let a = tree.lookup(&root, "a").await.unwrap().unwrap();
    tree.lookup(&a, "b").await.unwrap().unwrap();
    let bin = tree.lookup(&root, "bin").await.unwrap().unwrap();
    assert_eq!(source.fetched(), [built.root, record_of(&a)]);
    tree.lookup(&bin, "tool").await.unwrap().unwrap();
    assert_eq!(
        source.fetched(),
        [built.root, record_of(&a), record_of(&bin)]
    );
    tree.lookup(&root, "s").await.unwrap().unwrap();
    assert_eq!(source.fetched().len(), 3, "the root is kept");
    tree.lookup(&a, "x").await.unwrap().unwrap();
    assert_eq!(
        source.fetched(),
        [built.root, record_of(&a), record_of(&bin), record_of(&a)]
    );
    assert_eq!(tree.cached(), 2);
}

/// Asserts the default bounds: 1024 records and the format's 1,000,000 children; and that the
/// tree's debug form names the root, the bounds and the records kept.
#[test]
fn the_default_limits_are_1024_records_and_the_formats_children() {
    let limits = LazyLimits::default();
    assert_eq!(limits.records.get(), 1024);
    assert_eq!(limits.max_dir_entries, 1_000_000);
    let root = TreeDigest::of(b"root");
    let tree = LazyTree::new(Arc::new(MemoryBackend::new()), root, limits);
    assert_eq!(
        format!("{tree:?}"),
        format!("LazyTree {{ root: {root:?}, limits: {limits:?}, cached: 0, .. }}")
    );
}

/// Asserts that for every path of the tree, read lazily from its records stored as
/// `trees/<digest>` objects of a backend, the kind, the mode, the size, the digest, a link's
/// target and a directory's children are those of the TSTREE image of the same tree.
/// Catches: the lazy reader and the whole-list reader disagreeing on what an entry is.
#[cfg(feature = "server")]
#[tokio::test]
async fn the_answers_equal_those_of_the_tstree_image_of_the_same_tree_for_every_path() {
    use crate::tree_image_list::{ImageKind, ListImage};
    use crate::{TreeImage, write_tree_records};

    let list = TreeList { entries: entries() };
    let image =
        ListImage::heap(&TreeImage::checked(Bytes::from(list.encode_v2().unwrap())).unwrap());
    let built = build_tree(None, list.into_entries().unwrap(), &TreeLimits::default()).unwrap();
    let store = Arc::new(MemoryBackend::new());
    write_tree_records(&*store, &built).await.unwrap();
    let tree = lazy(&store, built.root, 64);

    let mut stack = vec![(String::new(), 0u32)];
    let mut seen = 0;
    while let Some((path, index)) = stack.pop() {
        let node = walk(&tree, &path).await;
        let stat = tree.stat(&node).await.unwrap();
        match image.entry(index).unwrap().kind {
            ImageKind::Dir { mode, children } => {
                let names: Vec<String> = children
                    .clone()
                    .map(|child| image.entry(child).unwrap().name)
                    .collect();
                let listed: Vec<String> = tree
                    .list(&node)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect();
                assert_eq!(listed, names, "{path}");
                let entries = names.len() as u64;
                assert_eq!(stat, LazyStat::Dir { mode, entries }, "{path}");
                assert!(node.is_dir() && node.file().is_none() && node.target().is_none());
                for (child, name) in children.zip(names) {
                    stack.push((join(&path, &name), child));
                }
            }
            ImageKind::File {
                mode, size, sha256, ..
            } => {
                let span = FileSpan { sha256, size, mode };
                assert_eq!(node.file(), Some(&span), "{path}");
                assert_eq!(stat, LazyStat::File(span), "{path}");
                assert!(!node.is_dir() && node.target().is_none());
            }
            ImageKind::Symlink { target } => {
                assert_eq!(node.target(), Some(target.as_str()), "{path}");
                let len = target.len() as u64;
                assert_eq!(stat, LazyStat::Symlink { len }, "{path}");
                assert_eq!(image.mode(index), Some(Mode::SYMLINK));
                assert!(!node.is_dir() && node.file().is_none());
            }
        }
        seen += 1;
    }
    assert_eq!(seen, image.len());
    assert_eq!(seen, 20);
}
