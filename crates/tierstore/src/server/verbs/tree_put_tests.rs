//! The sending of `tree put` against a store the test scripts: the order of the writes, a put
//! that stops part way and its rerun, a file that changes between the two reads, two puts in a
//! race, the answers tried again and for how long, an object of the wrong length, and the roots
//! that make a tree whole.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::{
    BodyStream, KeyPrefix, ListPage, ListToken, ObjectInfo, ObjectKey, ObjectStoreError, gather,
};
use tierstore_testkit::dir::TestDir;
use tokio::sync::Barrier;

use super::{BUDGET, Done, Expiry, PutError, Sender, Source, TreeStore, again, root_expiry};
use crate::{
    ContentAddressed, ContentHash, FolderTree, Sleeper, TestClock, TreeDigest, tree_from_folder,
};

/// The smallest file sent as a whole object.
const WHOLE: usize = 4 << 20;

/// A call of the put to the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Call {
    Head,
    Create,
    Remove,
    List,
}

/// What the store holds and how it answers.
#[derive(Default)]
struct Script {
    objects: BTreeMap<String, Bytes>,
    /// Every call, its key (or prefix) and the status it was answered with.
    log: Vec<(Call, String, u16)>,
    /// The creates answered before every create is answered 503, when set.
    creates_left: Option<usize>,
    /// A status a call of a key is answered with once.
    once: BTreeMap<(Call, String), u16>,
    /// A status every call is answered with, when set.
    always: Option<u16>,
    /// Whether a delete is answered as done and leaves the object.
    deletes_kept: bool,
}

/// A store in memory that answers as its script says, `page` keys to a listing page; when
/// `paired`, a HEAD that finds no object waits for a second one of the same key, as two puts in a
/// race both miss before either writes.
struct Fake {
    script: Mutex<Script>,
    page: usize,
    paired: bool,
    barriers: Mutex<BTreeMap<String, Arc<Barrier>>>,
}

/// The refusal `status`.
fn refusal(status: u16) -> ObjectStoreError {
    ObjectStoreError::Service {
        status,
        code: String::new(),
        message: String::new(),
    }
}

impl Fake {
    fn new(script: Script) -> Self {
        Self {
            script: Mutex::new(script),
            page: 1000,
            paired: false,
            barriers: Mutex::default(),
        }
    }

    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap()
    }

    /// The refusal of `call` of `key` the script asks for, logged.
    fn refused(&self, call: Call, key: &str) -> Option<ObjectStoreError> {
        let mut script = self.script();
        let status = match script.always {
            Some(status) => status,
            None => script.once.remove(&(call, key.to_owned()))?,
        };
        script.log.push((call, key.to_owned(), status));
        Some(refusal(status))
    }

    /// The keys of the objects, in order.
    fn keys(&self) -> Vec<String> {
        self.script().objects.keys().cloned().collect()
    }

    /// The calls of kind `call`, their keys and answers, in order.
    fn calls(&self, call: Call) -> Vec<(String, u16)> {
        let script = self.script();
        let of = script.log.iter().filter(|(kind, _, _)| *kind == call);
        of.map(|(_, key, status)| (key.clone(), *status)).collect()
    }
}

#[async_trait]
impl TreeStore for Fake {
    async fn length(&self, key: &ObjectKey) -> Result<Option<u64>, ObjectStoreError> {
        if let Some(refusal) = self.refused(Call::Head, key.as_str()) {
            return Err(refusal);
        }
        let found = {
            let mut script = self.script();
            let found = script.objects.get(key.as_str()).map(|b| b.len() as u64);
            let status = if found.is_some() { 200 } else { 404 };
            script
                .log
                .push((Call::Head, key.as_str().to_owned(), status));
            found
        };
        if found.is_none() && self.paired {
            let barrier = {
                let mut barriers = self.barriers.lock().unwrap();
                let entry = barriers.entry(key.as_str().to_owned());
                Arc::clone(entry.or_insert_with(|| Arc::new(Barrier::new(2))))
            };
            barrier.wait().await;
        }
        Ok(found)
    }

    async fn create(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        sha256: [u8; 32],
    ) -> Result<(), ObjectStoreError> {
        if let Some(refusal) = self.refused(Call::Create, key.as_str()) {
            return Err(refusal);
        }
        if let Some(left) = self.script().creates_left.as_mut() {
            if *left == 0 {
                return Err(refusal(503));
            }
            *left -= 1;
        }
        let bytes = gather(body, len).await?;
        assert_eq!(TreeDigest::of(&bytes).as_bytes(), &sha256, "{key}");
        let mut script = self.script();
        let name = key.as_str().to_owned();
        if script.objects.contains_key(&name) {
            script.log.push((Call::Create, name, 412));
            return Err(ObjectStoreError::AlreadyExists(key.clone()));
        }
        script.objects.insert(name.clone(), bytes);
        script.log.push((Call::Create, name, 200));
        Ok(())
    }

    async fn remove(&self, key: &ObjectKey) -> Result<(), ObjectStoreError> {
        if let Some(refusal) = self.refused(Call::Remove, key.as_str()) {
            return Err(refusal);
        }
        let mut script = self.script();
        if !script.deletes_kept {
            script.objects.remove(key.as_str());
        }
        script
            .log
            .push((Call::Remove, key.as_str().to_owned(), 204));
        Ok(())
    }

    async fn page(
        &self,
        prefix: &KeyPrefix,
        after: Option<&ListToken>,
    ) -> Result<ListPage, ObjectStoreError> {
        if let Some(refusal) = self.refused(Call::List, prefix.as_str()) {
            return Err(refusal);
        }
        let after = after.map(ListToken::local_after).transpose()?;
        let mut script = self.script();
        let mut under = script.objects.iter().filter(|(name, _)| {
            name.starts_with(prefix.as_str()) && after.is_none_or(|a| name.as_str() > a.as_str())
        });
        let objects: Vec<ObjectInfo> = under
            .by_ref()
            .take(self.page)
            .map(|(name, bytes)| ObjectInfo {
                key: ObjectKey::new(name.clone()).unwrap(),
                size: bytes.len() as u64,
            })
            .collect();
        let next = match (under.next(), objects.last()) {
            (Some(_), Some(last)) => Some(ListToken::after(&last.key)),
            _ => None,
        };
        script
            .log
            .push((Call::List, prefix.as_str().to_owned(), 200));
        Ok(ListPage { objects, next })
    }

    async fn read(&self, key: &ObjectKey) -> Result<Option<Bytes>, ObjectStoreError> {
        Ok(self.script().objects.get(key.as_str()).cloned())
    }
}

/// A sleeper that moves the clock by each wait it is asked for, and keeps the waits.
struct Waits<'c> {
    clock: &'c TestClock,
    waits: Mutex<Vec<Duration>>,
}

#[async_trait]
impl Sleeper for Waits<'_> {
    async fn sleep(&self, duration: Duration) {
        self.waits.lock().unwrap().push(duration);
        self.clock
            .advance(u64::try_from(duration.as_millis()).unwrap());
    }
}

/// The private folder of the tests' store.
fn cas() -> ContentAddressed {
    ContentAddressed::new("cas/", ContentHash::Sha256).unwrap()
}

/// A folder of the files `files`, each a path, a length and the byte it is made of.
fn folder(name: &str, files: &[(&str, usize, u8)]) -> TestDir {
    let dir = TestDir::under(std::env::temp_dir(), name);
    for &(path, len, byte) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![byte; len]).unwrap();
    }
    dir
}

/// A folder of two small files (one pack) and one whole file.
fn mixed(name: &str) -> TestDir {
    folder(
        name,
        &[
            ("a.txt", 10, b'a'),
            ("sub/b.txt", 20, b'b'),
            ("big", WHOLE, b'w'),
        ],
    )
}

/// The tree of `dir`.
fn tree_of(dir: &TestDir) -> FolderTree {
    tree_from_folder(dir.path(), &cas()).unwrap()
}

/// A put of `tree`, made of `root`, to `store` on `clock`: its result and the waits it asked for.
async fn put(
    store: &Fake,
    clock: &TestClock,
    root: &Path,
    tree: &FolderTree,
    ttl: Option<Duration>,
) -> (Result<Done, PutError>, Vec<Duration>) {
    let waits = Waits {
        clock,
        waits: Mutex::default(),
    };
    let folder = cas();
    let sender = Sender {
        store,
        clock,
        sleeper: &waits,
        folder: &folder,
        lock: None,
    };
    let done = sender.put(root, tree, ttl).await;
    (done, waits.waits.into_inner().unwrap())
}

/// The keys of the list, the manifest and the root `never` of `tree`.
fn tree_keys(tree: &FolderTree) -> (String, String, String) {
    let id = tree.id;
    (
        format!("cas/l/{id}"),
        format!("cas/l2/{id}"),
        format!("cas/roots/{id}/never"),
    )
}

/// The bytes of the objects of `tree`, the list and the manifest.
fn every_byte(tree: &FolderTree) -> u64 {
    let objects: u64 = tree.objects.iter().map(|object| object.size).sum();
    objects + tree.list.len() as u64 + tree.manifest.len() as u64
}

/// Asserts that a first put writes each pack and whole file, then the list, then the manifest,
/// then the empty root `never`, each create-only and answered 200, and counts every byte but the
/// root's. It would catch the manifest written before an object it names, a root before the
/// manifest, or a count that leaves out the list.
#[tokio::test]
async fn a_put_writes_the_objects_then_the_list_then_the_manifest_then_the_root() {
    let dir = mixed("tree-put-order");
    let tree = tree_of(&dir);
    assert_eq!(tree.objects.len(), 2);
    let store = Fake::new(Script::default());
    let clock = TestClock::new();
    let (done, waits) = put(&store, &clock, dir.path(), &tree, None).await;
    let objects = tree.objects.len() as u64 + 2;
    let expected = Done {
        bytes: every_byte(&tree),
        objects,
        expiry: Expiry::Never,
    };
    assert_eq!(done.unwrap(), expected);
    assert!(waits.is_empty(), "{waits:?}");
    let (list, manifest, root) = tree_keys(&tree);
    let creates = store.calls(Call::Create);
    let keys: Vec<&str> = creates.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys[2..], [list.as_str(), manifest.as_str(), root.as_str()]);
    let mut first_two: Vec<&str> = keys[..2].to_vec();
    first_two.sort_unstable();
    let mut planned: Vec<&str> = tree.objects.iter().map(|o| o.key.as_str()).collect();
    planned.sort_unstable();
    assert_eq!(first_two, planned);
    assert!(
        creates.iter().all(|(_, status)| *status == 200),
        "{creates:?}"
    );
    let script = store.script();
    assert_eq!(script.objects[&root], Bytes::new());
    assert_eq!(script.objects[&list], tree.list);
    assert_eq!(script.objects[&manifest], tree.manifest);
}

/// Asserts that a put of a tree whose manifest is there and whose root has not passed looks at
/// the manifest and the roots and writes only its own root: nothing is counted. It would catch a
/// second put that sends the objects again.
#[tokio::test]
async fn a_put_of_a_whole_tree_writes_only_its_root() {
    let dir = mixed("tree-put-whole");
    let tree = tree_of(&dir);
    let store = Fake::new(Script::default());
    let clock = TestClock::new();
    put(&store, &clock, dir.path(), &tree, None)
        .await
        .0
        .unwrap();
    store.script().log.clear();
    let week = Duration::from_secs(7 * 86_400);
    let (done, _) = put(&store, &clock, dir.path(), &tree, Some(week)).await;
    let expected = Done {
        bytes: 0,
        objects: 0,
        expiry: Expiry::At(604_800_000),
    };
    assert_eq!(done.unwrap(), expected);
    let id = tree.id;
    let log = store.script().log.clone();
    let expected_log = vec![
        (Call::Head, format!("cas/l2/{id}"), 200),
        (Call::List, format!("cas/roots/{id}/"), 200),
        (
            Call::Create,
            format!("cas/roots/{id}/00000000000604800000"),
            200,
        ),
    ];
    assert_eq!(log, expected_log);
}

/// Asserts that a put whose store refuses every create after the third fails, naming a key, with
/// no list and no manifest written; and that a rerun sends only the objects that are missing, then
/// the list, the manifest and the root. It would catch a manifest written over missing objects, or
/// a rerun that sends again what is there.
#[tokio::test]
async fn a_put_cut_after_the_third_create_leaves_no_manifest_and_a_rerun_sends_what_is_missing() {
    let files: Vec<(String, u8)> = (0..5u8).map(|n| (format!("f{n}"), b'0' + n)).collect();
    let specs: Vec<(&str, usize, u8)> = files
        .iter()
        .map(|(name, byte)| (name.as_str(), WHOLE, *byte))
        .collect();
    let dir = folder("tree-put-cut", &specs);
    let tree = tree_of(&dir);
    assert_eq!(tree.objects.len(), 5);
    let store = Fake::new(Script {
        creates_left: Some(3),
        ..Script::default()
    });
    let clock = TestClock::new();
    let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
    let why = done.unwrap_err().to_string();
    assert!(why.starts_with("cas/l/"), "{why}");
    assert!(why.ends_with(", and so for 60 s of tries"), "{why}");
    let (list, manifest, _) = tree_keys(&tree);
    let kept = store.keys();
    assert_eq!(kept.len(), 3, "{kept:?}");
    assert!(
        !kept.contains(&list) && !kept.contains(&manifest),
        "{kept:?}"
    );
    {
        let mut script = store.script();
        script.creates_left = None;
        script.log.clear();
    }
    let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
    let done = done.unwrap();
    assert_eq!(
        (done.objects, done.bytes),
        (
            4,
            2 * WHOLE as u64 + tree.list.len() as u64 + tree.manifest.len() as u64
        )
    );
    let mut missing: Vec<String> = tree
        .objects
        .iter()
        .map(|object| object.key.clone())
        .filter(|key| !kept.contains(key))
        .collect();
    missing.sort();
    let creates: Vec<String> = store
        .calls(Call::Create)
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let mut sent = creates[..2].to_vec();
    sent.sort();
    assert_eq!(sent, missing);
    let (list, manifest, root) = tree_keys(&tree);
    assert_eq!(creates[2..], [list, manifest, root]);
}

/// Changes the file `name` of `dir` as `how` says, after the first read.
fn change(dir: &TestDir, name: &str, how: &str) {
    let path = dir.path().join(name);
    match how {
        "same length" => std::fs::write(&path, vec![b'z'; 10]).unwrap(),
        "shorter" => std::fs::write(&path, vec![b'a'; 9]).unwrap(),
        "longer" => std::fs::write(&path, vec![b'a'; 11]).unwrap(),
        "gone" => std::fs::remove_file(&path).unwrap(),
        _ => {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
    }
}

/// Asserts that a small packed file that changed between the two reads (other bytes of the same
/// length, fewer, more) fails the put naming the file, and that a file gone or become a folder
/// fails it as one that cannot be read; in each case nothing is stored at the pack's key and no
/// list or manifest is written. It would catch bytes stored under a name they do not have.
#[tokio::test]
async fn a_packed_file_changed_between_the_reads_fails_the_put_naming_it() {
    for how in ["same length", "shorter", "longer", "gone", "a folder"] {
        let dir = mixed("tree-put-changed");
        let tree = tree_of(&dir);
        change(&dir, "a.txt", how);
        let store = Fake::new(Script::default());
        let clock = TestClock::new();
        let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
        let why = done.unwrap_err().to_string();
        let path = dir.path().join("a.txt");
        let changed = format!(
            "{}: changed while it was being put; put the folder again",
            path.display()
        );
        let unread = format!("{}: cannot read: ", path.display());
        match how {
            "gone" | "a folder" => assert!(why.starts_with(&unread), "{how}: {why}"),
            _ => assert_eq!(why, changed, "{how}"),
        }
        let pack = tree
            .objects
            .iter()
            .find(|object| object.files.len() == 2)
            .unwrap();
        let kept = store.keys();
        let (list, manifest, _) = tree_keys(&tree);
        for key in [&pack.key, &list, &manifest] {
            assert!(!kept.contains(key), "{how}: {key} in {kept:?}");
        }
    }
}

/// Asserts that an object whose files each hash as planned but whose whole SHA-256 is not the
/// plan's ends its body with an error, and that a planned key the client refuses fails the put
/// naming it: neither is stored. It would catch an object sent under a hash its bytes do not have.
#[tokio::test]
async fn an_object_not_as_planned_is_refused_before_it_is_stored() {
    let dir = mixed("tree-put-plan");
    let mut tree = tree_of(&dir);
    let at = tree
        .objects
        .iter()
        .position(|o| o.files.len() == 2)
        .unwrap();
    tree.objects[at].sha256 = TreeDigest::of(b"another object");
    let store = Fake::new(Script::default());
    let clock = TestClock::new();
    let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
    let why = done.unwrap_err().to_string();
    assert!(
        why.ends_with(": changed while it was being put; put the folder again"),
        "{why}"
    );
    assert!(!store.keys().contains(&tree.objects[at].key));
    tree.objects[at].key = "cas/l/..".to_owned();
    let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
    let why = done.unwrap_err().to_string();
    assert!(why.starts_with("\"cas/l/..\" is not a key: "), "{why}");
}

/// Asserts that two puts of one folder that both find every key missing before either writes
/// each succeed with the same tree: each key is created once with 200 and refused once with 412,
/// and the one refused looks and finds the same length. It would catch a put that fails on 412, or
/// a key written twice.
#[tokio::test]
async fn two_puts_in_a_race_write_each_key_once_and_agree() {
    let dir = mixed("tree-put-race");
    let tree = tree_of(&dir);
    let mut store = Fake::new(Script::default());
    store.paired = true;
    let (one, two) = (TestClock::new(), TestClock::new());
    let (a, b) = tokio::join!(
        put(&store, &one, dir.path(), &tree, None),
        put(&store, &two, dir.path(), &tree, None),
    );
    let (a, b) = (a.0.unwrap(), b.0.unwrap());
    assert_eq!(a.objects + b.objects, tree.objects.len() as u64 + 2);
    assert_eq!(a.bytes + b.bytes, every_byte(&tree));
    let (list, manifest, root) = tree_keys(&tree);
    let mut keys: Vec<String> = tree.objects.iter().map(|o| o.key.clone()).collect();
    keys.extend([list, manifest, root]);
    let creates = store.calls(Call::Create);
    for key in keys {
        let mut answers: Vec<u16> = creates
            .iter()
            .filter(|(at, _)| *at == key)
            .map(|(_, status)| *status)
            .collect();
        answers.sort_unstable();
        assert_eq!(answers, [200, 412], "{key}");
    }
}

/// Asserts that 503 to a HEAD, 409 to a create and 500 to a create are tried again after waits
/// that double from 100 ms for each key, and that the put then succeeds; and that 403 is not tried
/// again and fails the put naming the key. It would catch a put that gives up on a conflict in
/// flight, or one that tries a refusal again.
#[tokio::test]
async fn conflicts_and_server_errors_are_tried_again_and_a_refusal_is_not() {
    let dir = folder("tree-put-again", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    let pack = tree.objects[0].key.clone();
    let (list, _, _) = tree_keys(&tree);
    let once = BTreeMap::from([
        ((Call::Head, pack.clone()), 503),
        ((Call::Create, pack.clone()), 409),
        ((Call::Create, list), 500),
    ]);
    let store = Fake::new(Script {
        once,
        ..Script::default()
    });
    let clock = TestClock::new();
    let (done, waits) = put(&store, &clock, dir.path(), &tree, None).await;
    assert_eq!(done.unwrap().objects, 3);
    let ms = Duration::from_millis;
    assert_eq!(waits, [ms(100), ms(200), ms(100)]);
    let store = Fake::new(Script {
        once: BTreeMap::from([((Call::Create, pack.clone()), 403)]),
        ..Script::default()
    });
    let (done, waits) = put(&store, &clock, dir.path(), &tree, None).await;
    let why = done.unwrap_err().to_string();
    assert!(
        why.starts_with(&format!("{pack}: store answered 403")),
        "{why}"
    );
    assert!(waits.is_empty(), "{waits:?}");
}

/// Asserts that a store that answers 503 to everything fails the put after exactly the budget of
/// 60 s on the put's clock, naming the first key, with waits that double from 100 ms to 5 s and a
/// last one cut to end at the budget. No time passes. It would catch a put that tries forever, or
/// one that gives up early.
#[tokio::test]
async fn a_store_that_always_answers_503_fails_the_put_after_the_budget() {
    let dir = folder("tree-put-503", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    let store = Fake::new(Script {
        always: Some(503),
        ..Script::default()
    });
    let clock = TestClock::new();
    let (done, waits) = put(&store, &clock, dir.path(), &tree, None).await;
    let why = done.unwrap_err().to_string();
    let (_, manifest, _) = tree_keys(&tree);
    assert!(
        why.starts_with(&format!("{manifest}: store answered 503")),
        "{why}"
    );
    assert!(why.ends_with(", and so for 60 s of tries"), "{why}");
    let ms = Duration::from_millis;
    let mut expected = vec![ms(100), ms(200), ms(400), ms(800), ms(1600), ms(3200)];
    expected.extend([ms(5000); 10]);
    expected.push(ms(3700));
    assert_eq!(waits, expected);
    assert_eq!(waits.iter().sum::<Duration>(), BUDGET);
    assert_eq!(clock.now(), 60_000);
}

/// Asserts that an object of another length at a key is deleted and written again (a delete
/// answered 503 is tried again), and that one still of another length after its delete fails the
/// put naming the key and both lengths. It would catch a cut object taken for a whole one, or a
/// delete repeated without end.
#[tokio::test]
async fn an_object_of_the_wrong_length_is_deleted_and_written_again() {
    let dir = folder("tree-put-length", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    let pack = tree.objects[0].key.clone();
    let short = BTreeMap::from([(pack.clone(), Bytes::from_static(b"cut"))]);
    let store = Fake::new(Script {
        objects: short.clone(),
        once: BTreeMap::from([((Call::Remove, pack.clone()), 503)]),
        ..Script::default()
    });
    let clock = TestClock::new();
    let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
    assert_eq!(done.unwrap().objects, 3);
    let removes = store.calls(Call::Remove);
    assert_eq!(removes, [(pack.clone(), 503), (pack.clone(), 204)]);
    assert_eq!(store.script().objects[&pack].len(), 10);
    let store = Fake::new(Script {
        objects: short,
        deletes_kept: true,
        ..Script::default()
    });
    let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
    let why = done.unwrap_err().to_string();
    let expected = format!("{pack}: the object there is 3 bytes after it was deleted, not 10");
    assert_eq!(why, expected);
}

/// Asserts which roots make a tree whole: with its only root passed (a name that is not a root
/// beside it), the put looks at every object again and writes nothing new but the root; with a
/// root `never`, or with no root at all (a manifest of a put before roots), it writes the root
/// alone. Listings are read page by page, a page answered 503 tried again. It would catch an
/// expired tree taken for a whole one.
#[tokio::test]
async fn a_tree_is_whole_unless_every_root_of_it_has_passed() {
    let dir = mixed("tree-put-roots");
    let tree = tree_of(&dir);
    let id = tree.id;
    let mut store = Fake::new(Script::default());
    store.page = 1;
    let clock = TestClock::new();
    let second = Some(Duration::from_secs(1));
    put(&store, &clock, dir.path(), &tree, second)
        .await
        .0
        .unwrap();
    clock.set(5000);
    let roots = format!("cas/roots/{id}/");
    {
        let mut script = store.script();
        let junk = format!("{roots}not-a-root");
        script.objects.insert(junk, Bytes::new());
        script.once.insert((Call::List, roots.clone()), 503);
        script.log.clear();
    }
    let (done, _) = put(&store, &clock, dir.path(), &tree, None).await;
    let done = done.unwrap();
    assert_eq!((done.bytes, done.objects), (0, 0));
    let heads = store.calls(Call::Head);
    assert_eq!(heads.len(), 1 + tree.objects.len() + 2, "{heads:?}");
    let creates = store.calls(Call::Create);
    let (list, manifest, root) = tree_keys(&tree);
    let expected = vec![(list, 412), (manifest, 412), (root.clone(), 200)];
    assert_eq!(creates, expected);
    assert_eq!(
        store.calls(Call::List).len(),
        1 + 2,
        "a 503, then two pages"
    );
    store.script().log.clear();
    put(&store, &clock, dir.path(), &tree, None)
        .await
        .0
        .unwrap();
    assert_eq!(store.calls(Call::Create), [(root.clone(), 412)]);
    store
        .script()
        .objects
        .retain(|key, _| !key.starts_with(&roots));
    store.script().log.clear();
    put(&store, &clock, dir.path(), &tree, None)
        .await
        .0
        .unwrap();
    assert_eq!(store.calls(Call::Create), [(root, 200)]);
}

/// Asserts which answers are tried again: 409, every 5xx and a failed transport, and not 403, 404,
/// 412 or a body that ended in an error. It would catch a conflict in flight taken for a refusal.
#[test]
fn which_answers_are_tried_again() {
    for status in [409, 500, 503, 599] {
        assert!(again(&refusal(status)), "{status}");
    }
    for status in [400, 403, 404, 412] {
        assert!(!again(&refusal(status)), "{status}");
    }
    let reset = std::io::Error::other("reset");
    assert!(again(&ObjectStoreError::Transport(Arc::new(reset))));
    assert!(!again(&ObjectStoreError::Body("changed".to_owned())));
}

/// Asserts the names of roots: `never` is the largest time, 20 digits are a time, and anything
/// else (19 digits, a letter, a number past the largest) is not a root. It would catch a name
/// that is not a root taken for one that keeps a tree.
#[test]
fn a_roots_name_is_never_or_twenty_digits() {
    assert_eq!(root_expiry("never"), Some(u64::MAX));
    assert_eq!(root_expiry("00000000000604800000"), Some(604_800_000));
    assert_eq!(Expiry::At(604_800_000).name(), "00000000000604800000");
    assert_eq!(Expiry::Never.name(), "never");
    for name in [
        "0000000000060480000",
        "0000000000060480000x",
        "99999999999999999999",
    ] {
        assert_eq!(root_expiry(name), None, "{name}");
    }
}

/// Asserts that a body read from a folder whose file changed gives its error once and then ends,
/// and keeps the fault for the put. It would catch a body that goes on after its error.
#[tokio::test]
async fn a_body_ends_after_its_error() {
    let dir = folder("tree-put-body", &[("a", 10, b'a')]);
    let tree = tree_of(&dir);
    std::fs::write(dir.path().join("a"), [b'z'; 10]).unwrap();
    let source = Source::Files {
        root: dir.path(),
        object: &tree.objects[0],
    };
    let (mut body, fault) = source.body();
    assert!(matches!(
        body.next().await,
        Some(Err(ObjectStoreError::Body(_)))
    ));
    assert!(body.next().await.is_none());
    let kept = fault.lock().unwrap().take().unwrap().to_string();
    assert!(
        kept.ends_with(": changed while it was being put; put the folder again"),
        "{kept}"
    );
}
