//! The verb `tierstore tree` against the S3 front of a node over a store in memory: what a put
//! prints and writes, its roots and its lock, the keys it signs with, a cut object, a file that
//! changes while it goes up in parts, the limits it warns of, the node files it reads, and its
//! command line; what `tree delete` and `tree gc` print, write and delete, the locks they wait for,
//! and a collection that cannot read a manifest.

use std::fs::Permissions;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store, S3Tuning};
use objstore_s3::{Capabilities, KeyPrefix, ObjectKey, ObjectStore as _, PageSize};
use tierstore_testkit::dir::TestDir;
use tokio::sync::oneshot;

use super::super::testing::{args, status};
use super::super::tree_lock::{AHEAD, COUNTS_PAST, Kind, RENEW, lock_name};
use super::super::tree_put::{Sender, TreeStore};
use super::super::tree_testing::Counter;
use super::{Knobs, Limits, Node, config_path, loopback, parse_ttl, passed, run, run_with, shape};
use crate::server::cli::Addresses;
use crate::server::cli_serve::cold::serve_cold;
use crate::server::combined_cli_tests::{Node as Scratch, QUICK};
use crate::server::config::settings_from_text;
use crate::server::config_testing::{GOLDEN, MINIMAL};
use crate::{
    Backend, ContentAddressed, ContentHash, FaultyBackend, MemoryBackend, Op, RecordingSleeper,
    Sleeper, TestClock, tree_from_folder,
};

const BUCKET: &str = "tier-bucket";
const READ_ID: &str = "AKIDREAD";
const READ_SECRET: &str = "read-secret-0123456789";
const NO_WRITE_ID: &str = "no-write-key";
const NO_DELETE_ID: &str = "no-delete-key";
const SCOPED_SECRET: &str = "scoped-secret-0123456789";

/// The private folder of the node files of these tests.
const FOLDER: &str = ".tierstore/";

/// Writes `text` to the file `name` of `dir`, which only its owner can read, and gives its path.
fn secret(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    path
}

/// A scoped key `id` that may read the folder, write `write` and delete nothing.
fn scoped(id: &str, write: &str) -> String {
    format!(
        r#"{{"access_key_id": "{id}", "secret_access_key": "{SCOPED_SECRET}", "read_prefixes": ["{FOLDER}"], "write_prefixes": ["{write}"], "delete_prefixes": []}}"#
    )
}

/// A node over the cold tier alone, in memory, whose front a put is sent to: its scratch
/// directory and full key, the memory under the front, and the key files of a read-only key, a
/// scoped key that may not write the folder and one that may not delete in it.
struct Rig {
    scratch: Scratch,
    cold: Arc<FaultyBackend>,
    read: PathBuf,
    no_write: PathBuf,
    no_delete: PathBuf,
}

impl Rig {
    fn new(name: &str) -> Self {
        let scratch = Scratch::new(name);
        let dir = scratch.dir.path().to_path_buf();
        let read = secret(&dir, "read", &format!("{READ_ID}\n{READ_SECRET}\n"));
        let no_write = secret(&dir, "no-write", &scoped(NO_WRITE_ID, "elsewhere/"));
        let no_delete = secret(&dir, "no-delete", &scoped(NO_DELETE_ID, FOLDER));
        let memory: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
        Self {
            scratch,
            cold: Arc::new(FaultyBackend::new(memory)),
            read,
            no_write,
            no_delete,
        }
    }

    /// The node file with the front at `at`.
    fn text(&self, at: &str) -> String {
        format!(
            r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["{at}"] }}

[server]
proxy_id            = "n1"
bucket              = "{BUCKET}"
access_key_file     = "{key}"
read_only_key_files = ["{read}"]
scoped_key_files    = ["{no_write}", "{no_delete}"]

[cold_store]
kind = "memory"

[content_addressed]
prefix = "{FOLDER}"
"#,
            key = self.scratch.key.display(),
            read = self.read.display(),
            no_write = self.no_write.display(),
            no_delete = self.no_delete.display(),
        )
    }

    /// A path in the scratch directory.
    fn path(&self, name: &str) -> PathBuf {
        self.scratch.dir.path().join(name)
    }

    /// Serves the front, calls `work` with the node file that names its address, then stops it.
    async fn serving<F, Fut>(&self, work: F)
    where
        F: FnOnce(PathBuf, SocketAddr) -> Fut,
        Fut: Future<Output = ()>,
    {
        let settings = settings_from_text(&self.text("127.0.0.1:0"), QUICK);
        let settings = settings.unwrap().into_cold().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let (told, bound) = oneshot::channel::<Addresses>();
        let cold: Arc<dyn Backend> = self.cold.clone();
        let running = serve_cold(
            &settings,
            cold,
            async move {
                let _ = stopped.await;
            },
            move |at| drop(told.send(at)),
        );
        let driving = async move {
            let at = bound.await.unwrap().s3;
            let file = self.path("node.toml");
            std::fs::write(&file, self.text(&at.to_string())).unwrap();
            work(file, at).await;
            let _ = stop.send(());
        };
        let (ran, ()) = tokio::join!(running, driving);
        assert!(ran.is_ok());
    }

    /// The keys the store under the front holds under `prefix`.
    async fn keys(&self, prefix: &str) -> Vec<String> {
        let listed = self.cold.list(prefix).await.unwrap();
        let mut keys: Vec<String> = listed.into_iter().map(|entry| entry.key).collect();
        keys.sort();
        keys
    }
}

/// What a run of the verb gave: its status and what it wrote to stdout and stderr.
#[derive(Debug)]
struct Ran {
    code: String,
    out: String,
    err: String,
}

/// How a run of the verb is made, besides its words.
#[derive(Clone, Copy)]
struct Setup {
    /// The time on its clock.
    now: u64,
    limits: Limits,
    /// Whether its stdout refuses every write.
    full_out: bool,
    /// Whether its stderr refuses every write.
    full_err: bool,
}

const PLAIN: Setup = Setup {
    now: 0,
    limits: Limits {
        max_entries: (1 << 24) - 1,
        max_depth: 4096,
        max_dir_entries: 1_000_000,
        max_bytes: 32 << 30,
    },
    full_out: false,
    full_err: false,
};

/// A sleeper that moves the clock by each wait at once, but never ends the wait between two
/// renewals of a lock: a run of a verb here is over before its lock would be renewed.
struct Clocked<'c>(&'c TestClock);

#[async_trait]
impl Sleeper for Clocked<'_> {
    async fn sleep(&self, duration: Duration) {
        if duration == RENEW {
            std::future::pending::<()>().await;
        }
        self.0.advance(u64::try_from(duration.as_millis()).unwrap());
    }
}

/// Runs `tierstore tree <words>` as `setup` says, off the runtime the front is served on.
async fn verb(words: &[&str], setup: Setup) -> Ran {
    let words: Vec<String> = words.iter().map(|&word| word.to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let clock = TestClock::new();
        clock.set(setup.now);
        let sleeper = Clocked(&clock);
        let dice = Counter::from(1);
        let knobs = Knobs {
            clock: &clock,
            sleeper: &sleeper,
            dice: &dice,
            limits: setup.limits,
            tuning: S3Tuning::default(),
        };
        let mut all = vec!["tree"];
        all.extend(words.iter().map(String::as_str));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let (mut full, mut full_err): (&mut [u8], &mut [u8]) = (&mut [], &mut []);
        let stdout: &mut dyn std::io::Write = if setup.full_out { &mut full } else { &mut out };
        let stderr: &mut dyn std::io::Write = if setup.full_err {
            &mut full_err
        } else {
            &mut err
        };
        let code = run_with(&args(&all), stdout, stderr, &knobs);
        Ran {
            code: format!("{code:?}"),
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    })
    .await
    .unwrap()
}

/// The words of a put of `dir` with the node file `file`, and `more` before the folder.
fn put_words<'w>(file: &'w Path, more: &[&'w str], dir: &'w Path) -> Vec<&'w str> {
    let mut words = vec!["put", "--config", file.to_str().unwrap()];
    words.extend_from_slice(more);
    words.push(dir.to_str().unwrap());
    words
}

/// A folder of two small files, one in a folder of its own.
fn small(name: &str) -> TestDir {
    let dir = TestDir::under(std::env::temp_dir(), name);
    std::fs::write(dir.path().join("a.txt"), [b'a'; 10]).unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/b.txt"), [b'b'; 20]).unwrap();
    dir
}

/// The private folder of the node files.
fn folder() -> ContentAddressed {
    ContentAddressed::new(FOLDER, ContentHash::Sha256).unwrap()
}

/// A client of the front at `addr` signing as `id`.
fn client(addr: SocketAddr, id: &str, secret: &str) -> S3Store {
    let config = S3Config {
        endpoint: format!("http://{addr}"),
        region: "us-east-1".to_owned(),
        bucket: BUCKET.to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new(id, secret),
        capabilities: Capabilities {
            conditional_put: true,
            object_lock: false,
        },
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        min_body_rate: None,
    };
    S3Store::new(config).unwrap()
}

/// The keys under `prefix` as `store` lists them.
async fn listed(store: &S3Store, prefix: &str) -> Vec<String> {
    let under = KeyPrefix::new(prefix).unwrap();
    let page = store.list(&under, None, PageSize::MAX).await.unwrap();
    page.objects
        .into_iter()
        .map(|info| info.key.as_str().to_owned())
        .collect()
}

/// The keys the calls of `log` from `from` on wrote or deleted.
fn written(log: &[(Op, String)], from: usize) -> Vec<String> {
    log[from..]
        .iter()
        .filter(|(op, _)| {
            !matches!(
                op,
                Op::Get | Op::Head | Op::List | Op::ListUploads | Op::ListParts
            )
        })
        .map(|(_, key)| key.clone())
        .collect()
}

/// Asserts that a first put prints the tree's id alone on stdout and says on stderr what the tree
/// holds and that every byte went up (the pack, the list and the manifest); that a second prints
/// the same id and uploaded 0 bytes in 0 objects; that a key that may read the folder then lists
/// the objects under `l/` and `l2/`; and that a put whose stdout refuses its write fails, saying
/// so. It would catch an id printed with more than itself, a count that leaves out the list, or a
/// second put that sends the folder again.
#[tokio::test]
async fn a_first_put_sends_every_byte_and_a_second_sends_nothing() {
    let rig = &Rig::new("tree-verb-twice");
    let dir = small("tree-verb-twice-folder");
    let tree = tree_from_folder(dir.path(), &folder()).unwrap();
    let pack = tree.objects[0].clone();
    rig.serving(|file, addr| async move {
        let first = verb(&put_words(&file, &[], dir.path()), PLAIN).await;
        assert_eq!(first.code, status(0), "{first:?}");
        assert_eq!(first.out, format!("{}\n", tree.id));
        let every = pack.size + tree.list.len() as u64 + tree.manifest.len() as u64;
        let said = format!(
            "files 2, folders 1, bytes 30, packs 1, whole objects 0, uploaded {every} bytes in 3 objects, kept until deleted\n"
        );
        assert_eq!(first.err, said);
        let second = verb(&put_words(&file, &[], dir.path()), PLAIN).await;
        assert_eq!(second.code, status(0), "{second:?}");
        assert_eq!(second.out, first.out);
        let nothing = "files 2, folders 1, bytes 30, packs 1, whole objects 0, uploaded 0 bytes in 0 objects, kept until deleted\n";
        assert_eq!(second.err, nothing);
        let reader = client(addr, READ_ID, READ_SECRET);
        let id = tree.id;
        let mut objects = vec![pack.key.clone(), format!("{FOLDER}l/{id}")];
        objects.sort();
        assert_eq!(listed(&reader, &format!("{FOLDER}l/")).await, objects);
        let manifests = listed(&reader, &format!("{FOLDER}l2/")).await;
        assert_eq!(manifests, [format!("{FOLDER}l2/{id}")]);
        let full = Setup {
            full_out: true,
            ..PLAIN
        };
        let refused = verb(&put_words(&file, &[], dir.path()), full).await;
        assert_eq!(refused.code, status(1), "{refused:?}");
        assert!(
            refused
                .err
                .starts_with("tierstore tree put: writing the output: "),
            "{refused:?}"
        );
    })
    .await;
}

/// Asserts that the store the verb reads trees through answers a key it does not hold with no
/// bytes, not an error: a collection that reads a manifest deleted since its listing reads
/// nothing. It would catch a read that fetches a range of an object it found no length of.
#[tokio::test]
async fn a_read_of_a_key_the_store_does_not_hold_gives_none() {
    let rig = &Rig::new("tree-verb-read-none");
    rig.serving(|_file, addr| async move {
        let reader = client(addr, READ_ID, READ_SECRET);
        let key = ObjectKey::new(format!("{FOLDER}l2/none")).unwrap();
        assert_eq!(TreeStore::read(&reader, &key).await.unwrap(), None);
    })
    .await;
}

/// Asserts that a put without `--ttl` writes the root `never` and says `kept until deleted`;
/// that one with `--ttl 7d` writes the root of the clock's time plus seven days in milliseconds
/// and says that time; and that the second put writes its lock, that root, and deletes its lock,
/// and writes no other object. It would catch a time to live taken in other units, a second put
/// that writes its objects again, or a put that leaves its lock.
#[tokio::test]
async fn a_put_writes_a_root_never_or_of_its_time_to_live() {
    let rig = &Rig::new("tree-verb-ttl");
    let dir = small("tree-verb-ttl-folder");
    let id = tree_from_folder(dir.path(), &folder()).unwrap().id;
    rig.serving(|file, _| async move {
        let first = verb(&put_words(&file, &[], dir.path()), PLAIN).await;
        assert!(first.err.ends_with(", kept until deleted\n"), "{first:?}");
        let roots = format!("{FOLDER}roots/{id}/");
        assert_eq!(rig.keys(&roots).await, [format!("{roots}never")]);
        let before = rig.cold.call_log().len();
        let at = Setup {
            now: 1_797_057_015_000,
            ..PLAIN
        };
        let week = verb(&put_words(&file, &["--ttl", "7d"], dir.path()), at).await;
        assert_eq!(week.code, status(0), "{week:?}");
        let said = ", uploaded 0 bytes in 0 objects, kept until 2026-12-19T06:30:15Z\n";
        assert!(week.err.ends_with(said), "{week:?}");
        let expiry = format!("{roots}00000001797661815000");
        let mut both = vec![expiry.clone(), format!("{roots}never")];
        both.sort();
        assert_eq!(rig.keys(&roots).await, both);
        let lock = lock_name(Kind::Put, at.now + AHEAD, 1);
        let lock = format!("{FOLDER}locks/{lock}");
        let changed = written(&rig.cold.call_log(), before);
        assert_eq!(changed, [lock.clone(), expiry, lock]);
    })
    .await;
}

/// Asserts that a put signed by a scoped key that may read the folder but not write it fails
/// with the front's 403, naming the key it could not write (its lock, the first key a put writes),
/// and writes nothing. It would catch a refusal tried again, or one reported without its key.
#[tokio::test]
async fn a_key_that_may_not_write_the_folder_fails_with_403_naming_the_key() {
    let rig = &Rig::new("tree-verb-scoped");
    let dir = small("tree-verb-scoped-folder");
    let no_write = rig.no_write.clone();
    rig.serving(|file, _| async move {
        let flag = no_write.to_str().unwrap();
        let ran = verb(&put_words(&file, &["--key-file", flag], dir.path()), PLAIN).await;
        assert_eq!(ran.code, status(1), "{ran:?}");
        let key = format!("{FOLDER}locks/{}", lock_name(Kind::Put, AHEAD, 1));
        let lead = format!("tierstore tree put: {key}: store answered 403");
        assert!(ran.err.starts_with(&lead), "{ran:?}");
        assert!(ran.out.is_empty(), "{ran:?}");
        assert!(rig.keys(FOLDER).await.is_empty());
    })
    .await;
}

/// Asserts that an object of another length at a pack's key is deleted and written again by a
/// put with the node's key, and that with a key that may not delete there the put fails naming the
/// key. It would catch a cut object taken for the pack, or a failed delete taken for a done one.
#[tokio::test]
async fn an_object_of_the_wrong_length_is_written_again_unless_the_key_may_not_delete() {
    let rig = &Rig::new("tree-verb-length");
    let one = small("tree-verb-length-one");
    let two = TestDir::under(std::env::temp_dir(), "tree-verb-length-two");
    std::fs::write(two.path().join("c.txt"), [b'c'; 40]).unwrap();
    let pack_one = tree_from_folder(one.path(), &folder()).unwrap().objects[0].clone();
    let pack_two = tree_from_folder(two.path(), &folder()).unwrap().objects[0].clone();
    for pack in [&pack_one, &pack_two] {
        rig.cold
            .put(&pack.key, Bytes::from_static(b"cut"))
            .await
            .unwrap();
    }
    let no_delete = rig.no_delete.clone();
    rig.serving(|file, _| async move {
        let ran = verb(&put_words(&file, &[], one.path()), PLAIN).await;
        assert_eq!(ran.code, status(0), "{ran:?}");
        let log = rig.cold.call_log();
        assert!(log.contains(&(Op::Delete, pack_one.key.clone())), "{log:?}");
        let held = rig.cold.head(&pack_one.key).await.unwrap();
        assert_eq!(held.size, pack_one.size);
        let flag = no_delete.to_str().unwrap();
        let ran = verb(&put_words(&file, &["--key-file", flag], two.path()), PLAIN).await;
        assert_eq!(ran.code, status(1), "{ran:?}");
        let lead = format!("tierstore tree put: {}: store answered 403", pack_two.key);
        assert!(ran.err.starts_with(&lead), "{ran:?}");
    })
    .await;
}

/// Asserts that a whole file that changes after the first read, sent in parts of 5 MiB, fails the
/// put naming the file, and that neither the file's object nor the list nor the manifest is
/// stored. It would catch a multipart upload completed over bytes that are not the file's.
#[tokio::test]
async fn a_file_changed_while_it_goes_up_in_parts_fails_the_put() {
    let rig = &Rig::new("tree-verb-parts");
    let dir = TestDir::under(std::env::temp_dir(), "tree-verb-parts-folder");
    let big = dir.path().join("big");
    std::fs::write(&big, vec![b'x'; 11 << 20]).unwrap();
    rig.serving(|file, _| async move {
        let node = Node::read(&file).unwrap();
        let tuning = S3Tuning {
            single_put_max: 5 << 20,
            part_bytes: 5 << 20,
            ..S3Tuning::default()
        };
        let store = node.store(None, tuning).unwrap();
        let tree = tree_from_folder(dir.path(), &node.folder).unwrap();
        let mut bytes = vec![b'x'; 11 << 20];
        bytes[(11 << 20) - 1] = b'y';
        std::fs::write(&big, bytes).unwrap();
        let clock = TestClock::new();
        let sender = Sender {
            store: &store,
            clock: &clock,
            sleeper: &RecordingSleeper::new(),
            folder: &node.folder,
            lock: None,
        };
        let why = sender.put(dir.path(), &tree, None).await.unwrap_err();
        let said = format!(
            "{}: changed while it was being put; put the folder again",
            big.display()
        );
        assert_eq!(why.to_string(), said);
        let log = rig.cold.call_log();
        assert!(log.iter().any(|(op, _)| *op == Op::UploadPart), "{log:?}");
        assert!(rig.keys(FOLDER).await.is_empty());
    })
    .await;
}

/// Asserts that a tree over a limit of `[trees]` is put all the same, with a warning on stderr
/// naming the limit, and that a tree within every default limit gets none. It would catch a put
/// that refuses such a tree, or one that says nothing of it.
#[tokio::test]
async fn a_tree_over_a_limit_is_put_with_a_warning_naming_it() {
    let rig = &Rig::new("tree-verb-limits");
    let dir = small("tree-verb-limits-folder");
    rig.serving(|file, _| async move {
        let tight = Setup {
            limits: Limits {
                max_entries: 1,
                ..PLAIN.limits
            },
            ..PLAIN
        };
        let ran = verb(&put_words(&file, &[], dir.path()), tight).await;
        assert_eq!(ran.code, status(0), "{ran:?}");
        let lead = "tierstore tree put: warning: the tree passes the [trees] limit trees.max_entries = 1: ";
        assert!(ran.err.starts_with(lead), "{ran:?}");
        assert_eq!(ran.err.lines().count(), 2, "{ran:?}");
        assert!(!ran.out.is_empty());
    })
    .await;
    assert_eq!(PLAIN.limits, Limits::default());
}

/// Asserts each limit the warning names: a tree past every one of them is named four times, by
/// key, and a tree within the defaults not at all. It would catch a limit that is never checked.
#[test]
fn every_limit_of_trees_is_named_when_a_tree_passes_it() {
    let dir = small("tree-verb-passed");
    let tree = tree_from_folder(dir.path(), &folder()).unwrap();
    assert!(shape(b"").is_err());
    let held = shape(&tree.list).unwrap();
    assert_eq!((held.files, held.folders, held.bytes), (2, 1, 30));
    let ones = Limits {
        max_entries: 1,
        max_depth: 1,
        max_dir_entries: 1,
        max_bytes: 1,
    };
    let said = passed(&tree.list, &held, &ones);
    let keys = ["max_entries", "max_depth", "max_dir_entries", "max_bytes"];
    assert_eq!(said.len(), keys.len(), "{said:?}");
    for (line, key) in said.iter().zip(keys) {
        let lead = format!("the tree passes the [trees] limit trees.{key} = 1: ");
        assert!(line.starts_with(&lead), "{line}");
    }
    assert!(passed(&tree.list, &held, &Limits::default()).is_empty());
}

/// Writes `text` as a node file in `dir` and reads it.
fn read_node(dir: &TestDir, text: &str) -> Result<Node, String> {
    let path = dir.path().join("node.toml");
    std::fs::write(&path, text).unwrap();
    Node::read(&path)
}

/// Asserts the front a put reads from a node file of each shape (a storage node, a cache node, a
/// storage node with a cache, a node over the cold tier), a wildcard address reached on loopback,
/// and the default folder `cas/` of a file without the table. It would catch a shape whose front
/// is not found, or a put sent to a wildcard address.
#[test]
fn a_node_file_of_every_shape_gives_its_front() {
    let dir = TestDir::under(std::env::temp_dir(), "tree-verb-shapes");
    let storage = read_node(&dir, MINIMAL).unwrap();
    assert_eq!(storage.at, "127.0.0.1:0".parse::<SocketAddr>().unwrap());
    assert_eq!(storage.bucket, "tier-bucket");
    assert_eq!(storage.folder.prefix(), "cas/");
    assert_eq!(storage.key_file, PathBuf::from("key"));
    let cache = dir.path().join("cache");
    std::fs::create_dir(&cache).unwrap();
    let build = format!(
        "[[interface]]\ntype = \"s3\"\nparams = {{ port = 9300 }}\n\n\
         [server]\nproxy_id = \"c1\"\nbucket = \"tier-bucket\"\naccess_key_file = \"key\"\n\n\
         [local_cache]\npath = {cache:?}\nbudget = \"1GiB\"\n\n\
         [cold_store]\nkind = \"memory\"\n\n\
         [[policy]]\nprefix = \"cas/\"\ncache = true\n"
    );
    let build = read_node(&dir, &build).unwrap();
    assert!(
        build.at.ip().is_loopback() && build.at.port() == 9300,
        "{build:?}"
    );
    let (hot, cold) = (dir.path().join("hot"), dir.path().join("cold"));
    std::fs::create_dir(&hot).unwrap();
    std::fs::create_dir(&cold).unwrap();
    let combined = format!(
        "[[interface]]\ntype = \"s3\"\nparams = {{ addresses = [\"127.0.0.1:9302\"] }}\n\n\
         [server]\nproxy_id = \"n1\"\nbucket = \"tier-bucket\"\naccess_key_file = \"key\"\n\n\
         [hot_store]\nkind = \"dir\"\npath = {hot:?}\nbudget = \"1MiB\"\n\n\
         [cold_store]\nkind = \"dir\"\npath = {cold:?}\n\n\
         [local_cache]\npath = {cache:?}\nbudget = \"1MiB\"\n\n\
         [[policy]]\nprefix = \"cas/\"\ncache = true\n"
    );
    let combined = read_node(&dir, &combined).unwrap();
    assert_eq!(combined.at, "127.0.0.1:9302".parse::<SocketAddr>().unwrap());
    let rig = &Rig::new("tree-verb-shapes-cold");
    let cold = read_node(&dir, &rig.text("127.0.0.1:9301")).unwrap();
    assert_eq!(cold.at, "127.0.0.1:9301".parse::<SocketAddr>().unwrap());
    assert_eq!(cold.folder.prefix(), FOLDER);
}

/// Asserts each node file a put refuses, naming the file: one that cannot be read, one whose
/// `[content_addressed]` folder is refused, one that does not load, and one whose front serves
/// HTTPS. It would catch a put sent to a node it cannot reach.
#[test]
fn a_node_file_a_put_cannot_use_is_refused_naming_it() {
    let dir = TestDir::under(std::env::temp_dir(), "tree-verb-refused");
    let path = dir.path().join("node.toml");
    let shown = path.display().to_string();
    let gone = Node::read(&dir.path().join("gone.toml")).unwrap_err();
    assert!(gone.contains("gone.toml: cannot read: "), "{gone}");
    let folder = format!("{MINIMAL}\n[content_addressed]\nprefix = \"/\"\n");
    let why = read_node(&dir, &folder).unwrap_err();
    assert!(why.starts_with(&format!("{shown}: ")), "{why}");
    let why = read_node(&dir, "[server]\nbucket = 3\n").unwrap_err();
    assert!(!why.is_empty());
    let why = read_node(&dir, GOLDEN).unwrap_err();
    let tls = format!(
        "{shown}: the s3 interface serves HTTPS (server.tls_cert_file), and tree put sends plain HTTP to the local node"
    );
    assert_eq!(why, tls);
}

/// Asserts the command line: help is status 0; a time to live that is not one, or no folder, is
/// status 2; a key file that is not there, or a folder that is not there, is status 1 naming it.
/// It would catch a usage error reported as a failure of the put, or the reverse.
#[tokio::test]
async fn the_command_line_and_what_it_names_are_checked() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let help = run(&args(&["tree", "put", "--help"]), &mut out, &mut err);
    assert_eq!(format!("{help:?}"), status(0));
    let help = String::from_utf8(out).unwrap();
    assert!(help.contains("Usage: tierstore tree put"), "{help}");
    let rig = &Rig::new("tree-verb-line");
    let dir = small("tree-verb-line-folder");
    rig.serving(|file, _| async move {
        let config = file.to_str().unwrap();
        let folder = dir.path().to_str().unwrap();
        for ttl in ["0d", "7w"] {
            let ran = verb(&["put", "--config", config, "--ttl", ttl, folder], PLAIN).await;
            assert_eq!(ran.code, status(2), "{ttl}: {ran:?}");
        }
        let ran = verb(&["put", "--config", config], PLAIN).await;
        assert_eq!(ran.code, status(2), "{ran:?}");
        let missing = rig.path("missing-key");
        let flag = missing.to_str().unwrap();
        let ran = verb(
            &["put", "--config", config, "--key-file", flag, folder],
            PLAIN,
        )
        .await;
        assert_eq!(ran.code, status(1), "{ran:?}");
        let lead = format!("tierstore tree put: --key-file {flag}: ");
        assert!(ran.err.starts_with(&lead), "{ran:?}");
        let nowhere = rig.path("nowhere");
        let ran = verb(
            &["put", "--config", config, nowhere.to_str().unwrap()],
            PLAIN,
        )
        .await;
        assert_eq!(ran.code, status(1), "{ran:?}");
        assert!(ran.err.starts_with("tierstore tree put: "), "{ran:?}");
        assert!(rig.keys(FOLDER).await.is_empty());
    })
    .await;
}

/// Two hours, in milliseconds: past an hour after the root of the time 0.
const TWO_HOURS: u64 = 7_200_000;

/// Asserts the delete and the collection of a put tree through the front: `tree delete` says the
/// tree has expired and leaves its root of the time 0 alone; `tree gc` without `--apply` prints the
/// pack, the list, the manifest and the root, says it would delete them and changes nothing; with
/// `--apply` it prints and deletes them, and the folder is empty. It would catch a held collection
/// that deletes, or a delete that leaves the tree in use.
#[tokio::test]
async fn tree_delete_then_tree_gc_delete_a_tree_and_without_apply_change_nothing() {
    let rig = &Rig::new("tree-verb-gc");
    let dir = small("tree-verb-gc-folder");
    let tree = tree_from_folder(dir.path(), &folder()).unwrap();
    let id = tree.id.to_string();
    rig.serving(|file, _| async move {
        let config = file.to_str().unwrap();
        let put = verb(&put_words(&file, &[], dir.path()), PLAIN).await;
        assert_eq!(put.code, status(0), "{put:?}");
        let later = Setup {
            now: TWO_HOURS,
            ..PLAIN
        };
        let deleted = verb(&["delete", "--config", config, &id], later).await;
        assert_eq!(deleted.code, status(0), "{deleted:?}");
        let said = format!("tree {id} has expired; the next tree gc --apply deletes it\n");
        assert_eq!(deleted.err, said);
        assert!(deleted.out.is_empty());
        let roots = format!("{FOLDER}roots/{id}/");
        let zero = format!("{roots}00000000000000000000");
        assert_eq!(rig.keys(&roots).await, std::slice::from_ref(&zero));
        let keys = [
            tree.objects[0].key.clone(),
            format!("{FOLDER}l/{id}"),
            format!("{FOLDER}l2/{id}"),
            zero,
        ];
        let printed = format!("{}\n", keys.join("\n"));
        let before = rig.keys(FOLDER).await;
        let dry = verb(&["gc", "--config", config], later).await;
        assert_eq!(dry.code, status(0), "{dry:?}");
        assert_eq!(dry.out, printed);
        let would = "trees 1, in use 0, expired 1; would delete 4 keys; nothing was deleted, --apply deletes them\n";
        assert_eq!(dry.err, would);
        assert_eq!(rig.keys(FOLDER).await, before);
        let applied = verb(&["gc", "--config", config, "--apply"], later).await;
        assert_eq!(applied.code, status(0), "{applied:?}");
        assert_eq!(applied.out, printed);
        assert_eq!(applied.err, "trees 1, in use 0, expired 1; deleted 4 keys\n");
        assert!(rig.keys(FOLDER).await.is_empty());
    })
    .await;
}

/// Asserts that a delete and a collection whose output cannot be written fail with status 1 after
/// doing their work: a delete whose stderr refuses the line saying the tree expired (the tree is
/// expired all the same), and a collection whose stdout refuses the first key, which says
/// `writing the output:` with the reason on stderr. It would catch a lost line reported as a
/// success.
#[tokio::test]
async fn a_delete_and_a_collection_that_cannot_write_their_output_exit_1() {
    let rig = &Rig::new("tree-verb-closed");
    let dir = small("tree-verb-closed-folder");
    let tree = tree_from_folder(dir.path(), &folder()).unwrap();
    let id = tree.id.to_string();
    rig.serving(|file, _| async move {
        let config = file.to_str().unwrap();
        let put = verb(&put_words(&file, &[], dir.path()), PLAIN).await;
        assert_eq!(put.code, status(0), "{put:?}");
        let silent = Setup {
            now: TWO_HOURS,
            full_err: true,
            ..PLAIN
        };
        let deleted = verb(&["delete", "--config", config, &id], silent).await;
        assert_eq!(deleted.code, status(1), "{deleted:?}");
        let roots = format!("{FOLDER}roots/{id}/");
        let zero = format!("{roots}00000000000000000000");
        assert_eq!(rig.keys(&roots).await, [zero]);
        let full = Setup {
            now: TWO_HOURS,
            full_out: true,
            ..PLAIN
        };
        let collected = verb(&["gc", "--config", config], full).await;
        assert_eq!(collected.code, status(1), "{collected:?}");
        assert!(
            collected
                .err
                .starts_with("tierstore tree gc: writing the output: "),
            "{collected:?}"
        );
    })
    .await;
}

/// Asserts that a put that finds a collection's lock says `waiting for a collection` once and
/// then puts the tree, and that a collection that finds a put's lock says `waiting for a put` once
/// and then deletes it, the lock having stopped counting during the wait. It would catch a wait
/// that says nothing, or a lock still waited for once it no longer counts.
#[tokio::test]
async fn a_put_and_a_collection_say_when_the_others_lock_makes_them_wait() {
    let rig = &Rig::new("tree-verb-waits");
    let dir = small("tree-verb-waits-folder");
    // A lock that counts now and no longer after the shortest wait of either.
    let expiry = TWO_HOURS - COUNTS_PAST + 10_000;
    let gc_lock = format!("{FOLDER}locks/{}", lock_name(Kind::Gc, expiry, 9));
    let put_lock = format!("{FOLDER}locks/{}", lock_name(Kind::Put, expiry, 9));
    rig.serving(|file, _| async move {
        let config = file.to_str().unwrap();
        let later = Setup {
            now: TWO_HOURS,
            ..PLAIN
        };
        rig.cold.put(&gc_lock, Bytes::new()).await.unwrap();
        let put = verb(&put_words(&file, &[], dir.path()), later).await;
        assert_eq!(put.code, status(0), "{put:?}");
        assert!(
            put.err
                .starts_with("tierstore tree put: waiting for a collection\nfiles 2,"),
            "{put:?}"
        );
        rig.cold.delete(&gc_lock).await.unwrap();
        rig.cold.put(&put_lock, Bytes::new()).await.unwrap();
        let gc = verb(&["gc", "--config", config, "--apply"], later).await;
        assert_eq!(gc.code, status(0), "{gc:?}");
        assert_eq!(gc.out, format!("{put_lock}\n"));
        let said =
            "tierstore tree gc: waiting for a put\ntrees 1, in use 1, expired 0; deleted 1 keys\n";
        assert_eq!(gc.err, said);
        assert!(rig.keys(&format!("{FOLDER}locks/")).await.is_empty());
    })
    .await;
}

/// Asserts that a collection that finds a manifest it cannot open exits 1, naming the tree, and
/// deletes none of its objects; and that `tree delete` of a tree not in the store exits 1 naming
/// it, and of an id that is not one exits 2. It would catch a collection that skips a manifest it
/// cannot read, or a usage error reported as a failure.
#[tokio::test]
async fn a_collection_that_cannot_open_a_manifest_and_a_delete_of_no_tree_exit_1() {
    let rig = &Rig::new("tree-verb-gc-fails");
    let dir = small("tree-verb-gc-fails-folder");
    let tree = tree_from_folder(dir.path(), &folder()).unwrap();
    let id = tree.id.to_string();
    rig.serving(|file, _| async move {
        let config = file.to_str().unwrap();
        let put = verb(&put_words(&file, &[], dir.path()), PLAIN).await;
        assert_eq!(put.code, status(0), "{put:?}");
        let manifest = format!("{FOLDER}l2/{id}");
        let junk = Bytes::from_static(b"not a manifest");
        rig.cold.delete(&manifest).await.unwrap();
        rig.cold.put(&manifest, junk).await.unwrap();
        let before = rig.keys(FOLDER).await;
        let gc = verb(&["gc", "--config", config, "--apply"], PLAIN).await;
        assert_eq!(gc.code, status(1), "{gc:?}");
        let lead = format!("tierstore tree gc: the manifest of tree {id}: {manifest}: ");
        assert!(gc.err.starts_with(&lead), "{gc:?}");
        assert!(gc.out.is_empty(), "{gc:?}");
        assert_eq!(rig.keys(FOLDER).await, before);
        let other = "0".repeat(64);
        let ran = verb(&["delete", "--config", config, &other], PLAIN).await;
        assert_eq!(ran.code, status(1), "{ran:?}");
        let said = format!("tierstore tree delete: no tree {other} in this store\n");
        assert_eq!(ran.err, said);
        let ran = verb(&["delete", "--config", config, "xyz"], PLAIN).await;
        assert_eq!(ran.code, status(2), "{ran:?}");
        assert!(ran.err.contains("not a tree id: xyz"), "{ran:?}");
    })
    .await;
}

/// Asserts the times to live: a number above 0 of seconds, minutes, hours or days, and nothing
/// else (no number, no unit, another unit, 0, a count past the largest number or one whose
/// seconds are). It would catch `7d` taken as seven seconds.
#[test]
fn a_time_to_live_is_a_number_and_a_unit() {
    let secs = Duration::from_secs;
    assert_eq!(parse_ttl("45s"), Ok(secs(45)));
    assert_eq!(parse_ttl("30m"), Ok(secs(1800)));
    assert_eq!(parse_ttl("2h"), Ok(secs(7200)));
    assert_eq!(parse_ttl("7d"), Ok(secs(604_800)));
    for text in [
        "",
        "7",
        "d",
        "7w",
        "0s",
        "99999999999999999999d",
        "18446744073709551615d",
    ] {
        let why = parse_ttl(text).unwrap_err();
        let said = format!(
            "{text:?} is not a time to live; use a number above 0 and s, m, h or d, as in 7d"
        );
        assert_eq!(why, said);
    }
}

/// Asserts that a wildcard address is reached on the loopback address of its family and any
/// other address as it is, and that the node file is the package's without `--config`. It would
/// catch a put sent to 0.0.0.0.
#[test]
fn a_wildcard_front_is_reached_on_loopback() {
    let at = |text: &str| text.parse::<SocketAddr>().unwrap();
    assert_eq!(loopback(at("0.0.0.0:9300")), at("127.0.0.1:9300"));
    assert_eq!(loopback(at("[::]:9300")), at("[::1]:9300"));
    assert_eq!(loopback(at("192.0.2.1:9300")), at("192.0.2.1:9300"));
    let named = PathBuf::from("node.toml");
    assert_eq!(config_path(Some(named.clone())), named);
    assert_eq!(config_path(None), PathBuf::from(super::DEFAULT_CONFIG));
}
