//! The TSTR tree path through the real node: this workspace's own `tierstore` binary started by
//! the live rig (`tierstore_blackbox::live`) with the rig's node file (a cache node over `fake-s3`,
//! with its mount provider and its FUSE mount) and `write_through` on, so that its S3 front takes
//! writes. The folder records of a tree ([`build_tree`]) and the input trees made of them
//! ([`input_tree`]) are written through the node's S3 front, create-only, as a client writes them;
//! the bytes of the files, whole objects `cas/l/<sha256>` and packs, are put straight into the
//! upstream, so that the node holds none of them before it reads them. What the node read is what
//! the upstream was asked for: `fake-s3` counts the requests that name each key (`seen <key>` on its
//! control socket), and each count a test judges is the difference over the step it judges.
//!
//! A test needs `/dev/fuse` and `fusermount3`; the node's `fs.owner` is the test's own user, so
//! its mount asks for no `allow_other` and `/etc/fuse.conf` need not say `user_allow_other`. A
//! test that finds no `/dev/fuse` or no `fusermount3` says so on stderr and does not run. The node is the
//! `tierstore` binary beside this crate's `fake-s3` in the build's directory, which a build of the
//! workspace's tests makes (`cargo test --workspace`). Its name ends in `_integration`: it runs a
//! node and mounts.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store};
use objstore_s3::{Capabilities, ObjectKey, ObjectStore as _};
use tierstore::s3::S3Backend;
use tierstore::{
    BlobSource, BuiltTree, ContentStore as _, ExtraBlob, Mode, NewEntry, NewKind, TreeDigest,
    TreeLimits, build_tree, input_tree, tree_record_key, write_tree_records,
};
use tierstore_blackbox::live::{Live, Setup, Tuning, control_line};
use tierstore_blackbox::provider::source;
use tierstore_blackbox::rig::Rig as _;
use tierstore_blackbox::tree::Tree;
use tierstore_testkit::dir::TestDir;

/// The access key of the node's S3 front in the rig's node file.
const FRONT_KEY: (&str, &str) = ("blackbox", "blackbox-front-secret-of-the-test");

/// The bucket of the node's front and of its upstream in the rig's node file.
const BUCKET: &str = "cas";

/// The agent the job mounts of a test are prepared for.
const AGENT: &str = "agent-tstr";

/// The files of the tree of the tests of input trees and of the two layouts: folders on a path
/// asked for and folders on none.
const FILES: [&str; 7] = [
    "src/app/main.rs",
    "src/app/util.rs",
    "src/lib/a.rs",
    "src/lib/deep/b.rs",
    "docs/readme",
    "tools/gen/x",
    "top",
];

/// Every folder of [`FILES`], the root as `""`.
const FOLDERS: [&str; 8] = [
    "",
    "src",
    "src/app",
    "src/lib",
    "src/lib/deep",
    "docs",
    "tools",
    "tools/gen",
];

/// The files of the tree of the lazy mount: one file four folders deep, and a sibling at each
/// level on its way.
const DEEP_FILES: [&str; 5] = [
    "a/b/c/d/deep.txt",
    "a/b/c/side.txt",
    "a/b/y/other.txt",
    "a/x/far.txt",
    "z/top.txt",
];

/// Every folder of [`DEEP_FILES`].
const DEEP_FOLDERS: [&str; 8] = ["", "a", "a/b", "a/b/c", "a/b/c/d", "a/b/y", "a/x", "z"];

/// The file of [`DEEP_FILES`] the lazy mount reads, and the folders on its path.
const DEEP: &str = "a/b/c/d/deep.txt";
const DEEP_PATH: [&str; 5] = ["", "a", "a/b", "a/b/c", "a/b/c/d"];

/// The bytes of the file at `path`: its own, and long enough to span several reads.
fn content(path: &str) -> Vec<u8> {
    format!("the bytes of {path}\n").repeat(97).into_bytes()
}

fn whole_key(bytes: &[u8]) -> String {
    format!("cas/l/{}", TreeDigest::of(bytes))
}

/// The files at `paths` as one pack: the pack's bytes and key, and each file's offset in it.
fn pack_of(paths: &[&str]) -> (Vec<u8>, String, BTreeMap<String, u64>) {
    let mut pack = Vec::new();
    let mut offsets = BTreeMap::new();
    for path in paths {
        offsets.insert((*path).to_owned(), pack.len() as u64);
        pack.extend_from_slice(&content(path));
    }
    let key = format!("cas/p/{}", TreeDigest::of(&pack));
    (pack, key, offsets)
}

/// The entries of the files at `paths`, below `under` (`""`: all of them) and named from it, each
/// with the location `from` gives its full path.
fn entries(
    paths: &[&str],
    under: &str,
    from: &dyn Fn(&str) -> Option<BlobSource>,
) -> Vec<NewEntry> {
    paths
        .iter()
        .filter_map(|path| {
            let name = if under.is_empty() {
                *path
            } else {
                path.strip_prefix(under)?.strip_prefix('/')?
            };
            let bytes = content(path);
            Some(NewEntry {
                path: name.to_owned(),
                kind: NewKind::File {
                    mode: None,
                    sha256: TreeDigest::of(&bytes),
                    size: bytes.len() as u64,
                    from: from(path),
                },
            })
        })
        .collect()
}

fn whole(_: &str) -> Option<BlobSource> {
    None
}

/// The tree of the files at `paths`, every file a whole object.
fn tree_of(paths: &[&str]) -> BuiltTree {
    build_tree(None, entries(paths, "", &whole), &TreeLimits::default()).unwrap()
}

/// The digest of the record of the folder `folder` of the tree of the files at `paths`: the root
/// of the tree of the files below it, which is that record. It is one of `tree`'s records.
fn folder_digest(paths: &[&str], folder: &str, tree: &BuiltTree) -> TreeDigest {
    let digest = build_tree(None, entries(paths, folder, &whole), &TreeLimits::default())
        .unwrap()
        .root;
    assert!(
        tree.records.iter().any(|(record, _)| *record == digest),
        "{folder:?} is a folder of the tree"
    );
    digest
}

/// The node and its upstream, and the directory that holds every file of theirs.
struct Rig {
    live: Live,
    dir: TestDir,
}

/// Why the node's mount cannot be made here, if it cannot: no `/dev/fuse` to open for reading and
/// writing, or no `fusermount3`.
fn no_fuse() -> Option<&'static str> {
    let device = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fuse")
        .is_ok();
    let helper = Command::new("fusermount3")
        .arg("--version")
        .output()
        .is_ok();
    match (device, helper) {
        (true, true) => None,
        (false, _) => Some("/dev/fuse cannot be opened for reading and writing"),
        (true, false) => Some("fusermount3 is not installed"),
    }
}

/// The `tierstore` binary of this build: beside this crate's `fake-s3`.
fn node_binary() -> PathBuf {
    let binary = Path::new(support::FAKE_S3).with_file_name("tierstore");
    assert!(
        binary.is_file(),
        "the node under test, {}, is not built: build the workspace's tests (`cargo test --workspace`) or the binary (`cargo build -p tierstore --features server`)",
        binary.display()
    );
    binary
}

/// Starts the node of the test `name`, with its mount and its provider; none, said on stderr,
/// where the mount cannot be made.
async fn start(name: &str) -> Option<Rig> {
    if let Some(why) = no_fuse() {
        let _ = writeln!(
            std::io::stderr(),
            "skipped: {why}; the node's mount needs it"
        );
        return None;
    }
    let binary = node_binary();
    let temp = std::env::temp_dir();
    let (dir, _) = TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        name,
        "provider.sock",
    );
    let setup = Setup {
        dir: dir.path().to_owned(),
        fake_s3: PathBuf::from(support::FAKE_S3),
        small_disk: None,
        budget_mib: 256,
        max_placements: None,
        write_through: true,
        max_concurrent_fills: None,
        answer_delay_ms: 0,
        fs: true,
        socket_wait: Duration::from_secs(60),
        switching: false,
        handover_wait: Duration::from_secs(30),
        farm: false,
        job: Vec::new(),
        tuning: Tuning::default(),
        ownership: None,
    };
    let command = Box::new(move |file: &Path| {
        let mut command = Command::new(&binary);
        command.arg("--config").arg(file);
        command
    });
    let live = Live::start(setup, command).await.unwrap_or_else(|why| {
        let log = dir.path().join("logs/tierstore.err");
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        panic!("{why}\n{}:\n{said}", log.display())
    });
    Some(Rig { live, dir })
}

impl Rig {
    fn s3_config(address: &str, key: (&str, &str)) -> S3Config {
        S3Config {
            endpoint: format!("http://{address}"),
            region: "us-east-1".to_owned(),
            bucket: BUCKET.to_owned(),
            addressing: Addressing::Path,
            ca_pem: None,
            credentials: Credentials::new(key.0, key.1),
            capabilities: Capabilities {
                conditional_put: true,
                object_lock: false,
            },
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
            min_body_rate: None,
        }
    }

    /// A client of the node's S3 front, with its access key.
    fn front(&self) -> S3Backend {
        S3Backend::new(Self::s3_config(self.live.node_address(), FRONT_KEY)).unwrap()
    }

    /// Puts `bytes` at `key` straight into the upstream, past the node.
    async fn put_upstream(&self, key: &str, bytes: Vec<u8>) {
        let upstream = S3Store::new(Self::s3_config(
            self.live.upstream_address(),
            ("upstream", "not checked by fake-s3"),
        ))
        .unwrap();
        upstream
            .put_new(&ObjectKey::new(key).unwrap(), Bytes::from(bytes), None)
            .await
            .unwrap();
    }

    /// Puts each file at `paths` into the upstream as the whole object `cas/l/<sha256>`.
    async fn put_whole(&self, paths: &[&str]) {
        for path in paths {
            let bytes = content(path);
            self.put_upstream(&whole_key(&bytes), bytes).await;
        }
    }

    /// The `HEAD`s the upstream was sent so far, whatever they named: the `requests_head` of
    /// `fake-s3`'s `stats`.
    async fn heads(&self) -> u64 {
        let stats = control_line(self.live.upstream_control(), "stats")
            .await
            .unwrap();
        let head = stats
            .split_whitespace()
            .find_map(|word| word.strip_prefix("requests_head="));
        head.unwrap_or_else(|| panic!("no requests_head in {stats:?}"))
            .parse()
            .unwrap()
    }

    /// The requests of the upstream that named `key`, so far.
    async fn seen(&mut self, key: &str) -> u64 {
        self.live.requests_of(key).await.unwrap()
    }

    /// The requests so far of the upstream that named each of `keys`, by key.
    async fn seen_all(&mut self, keys: &[String]) -> BTreeMap<String, u64> {
        let mut seen = BTreeMap::new();
        for key in keys {
            seen.insert(key.clone(), self.seen(key).await);
        }
        seen
    }

    /// Writes the input tree of `root` for `paths` and `extra` through the front, create-only at
    /// its key, then prepares and mounts it for the run `run`: the directory of the mount.
    async fn mount_input(
        &mut self,
        run: &str,
        root: TreeDigest,
        paths: &[&str],
        extra: &[ExtraBlob],
    ) -> PathBuf {
        let front = self.front();
        let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
        let made = input_tree(&front, root, &paths, extra).await.unwrap();
        assert_eq!(made.key, format!("cas/l/{}", made.digest));
        front
            .put_content(&made.key, &made.digest, Bytes::from(made.bytes))
            .await
            .unwrap();
        self.mount_ref(run, &made.key).await
    }

    /// Prepares and mounts the tree `reference` for the run `run`: the directory of the mount.
    async fn mount_ref(&mut self, run: &str, reference: &str) -> PathBuf {
        let one = source(AGENT, run, 0);
        self.live.prepare(&one, reference).await.unwrap();
        self.live.mount(&one).await.unwrap()
    }

    /// The directory of the tree `root` in the node's lazy mount: `<mountpoint>/trees/<root>`.
    fn lazy(&self, root: &TreeDigest) -> PathBuf {
        self.live.mountpoint().join("trees").join(root.to_string())
    }

    /// Stops the node, which takes its mount down, and the upstream; then removes their files.
    async fn stop(self) {
        let Self { live, dir } = self;
        live.stop().await.unwrap();
        drop(dir);
    }
}

/// Every path below `root`, each named from it, read through the mount: directories and files.
fn listing(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, at: &Path, found: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            found.insert(name);
            if path.is_dir() {
                walk(root, &path, found);
            }
        }
    }
    let mut found = BTreeSet::new();
    tokio::task::block_in_place(|| walk(root, root, &mut found));
    found
}

/// The bytes of the file at `path`, read through the mount.
fn read(path: &Path) -> Vec<u8> {
    tokio::task::block_in_place(|| std::fs::read(path))
        .unwrap_or_else(|why| panic!("{}: {why}", path.display()))
}

/// The keys of the records of `folders` of the tree of the files at `paths`, by folder.
fn record_keys(paths: &[&str], folders: &[&str], tree: &BuiltTree) -> BTreeMap<String, String> {
    folders
        .iter()
        .map(|folder| {
            let key = tree_record_key(&folder_digest(paths, folder, tree));
            ((*folder).to_owned(), key)
        })
        .collect()
}

/// The requests that named each key from `before` to `after`, by the name `names` gives each key.
fn grown(
    names: &BTreeMap<String, String>,
    before: &BTreeMap<String, u64>,
    after: &BTreeMap<String, u64>,
) -> BTreeMap<String, u64> {
    names
        .iter()
        .map(|(name, key)| (name.clone(), after[key] - before[key]))
        .collect()
}

/// Asserts that the keys of `reads` that the upstream was asked for are those named `on`, and
/// each of them as many times as each other: that count, 0 when `on` is empty. A read of a key is
/// not always one request (the node fills a folder record with a HEAD and a GET), but it is the
/// same for every key of one kind.
fn read_only(reads: &BTreeMap<String, u64>, on: &[&str]) -> u64 {
    let asked: BTreeSet<&str> = reads
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(name, _)| name.as_str())
        .collect();
    let expected: BTreeSet<&str> = on.iter().copied().collect();
    assert_eq!(asked, expected, "the keys read: {reads:?}");
    let counts: BTreeSet<u64> = on.iter().map(|name| reads[*name]).collect();
    assert!(counts.len() <= 1, "keys read unevenly: {reads:?}");
    counts.into_iter().next().unwrap_or(0)
}

/// Asserts that the files' bytes as whole objects and as ranges of a pack, which locate them in two
/// different ways, make one tree: the same root digest and the same records (a location that
/// leaked into a record would give it other bytes, and every folder above it another digest); that
/// the records of both are written through the front, the second write over the first's; that the
/// lazy mount of the root reads every file's bytes from the whole objects;
/// and that the job mount of an input tree whose files are the pack's ranges reads the same bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_pack_layouts_one_tree_digest() {
    let Some(mut rig) = start("tstr-layouts").await else {
        return;
    };
    let (pack, pack_key, offsets) = pack_of(&FILES);
    let in_pack = |path: &str| {
        Some(BlobSource {
            key: Arc::from(pack_key.as_str()),
            offset: offsets[path],
        })
    };
    let as_whole = build_tree(None, entries(&FILES, "", &whole), &TreeLimits::default()).unwrap();
    let as_pack = build_tree(None, entries(&FILES, "", &in_pack), &TreeLimits::default()).unwrap();
    // The two layouts locate every file in a different place ...
    assert!(as_whole.files.iter().all(|file| file.source.is_none()));
    assert!(as_pack.files.iter().all(|file| {
        file.source
            .as_ref()
            .is_some_and(|source| *source.key == *pack_key)
    }));
    // ... and make one tree.
    assert_eq!(as_pack.root, as_whole.root);
    assert_eq!(as_pack.records, as_whole.records);
    assert_eq!(as_whole.records.len(), FOLDERS.len());

    rig.put_whole(&FILES).await;
    rig.put_upstream(&pack_key, pack).await;
    let front = rig.front();
    write_tree_records(&front, &as_pack).await.unwrap();
    write_tree_records(&front, &as_whole).await.unwrap();

    let lazy = rig.lazy(&as_whole.root);
    for path in FILES {
        assert_eq!(
            read(&lazy.join(path)),
            content(path),
            "{path} in the lazy mount"
        );
    }

    let extra: Vec<ExtraBlob> = as_pack
        .files
        .iter()
        .map(|file| ExtraBlob {
            path: file.path.clone(),
            sha256: file.sha256,
            size: file.size,
            mode: Mode::FILE,
            from: file.source.clone(),
        })
        .collect();
    let packed = rig.mount_input("layouts", as_pack.root, &[], &extra).await;
    for path in FILES {
        assert_eq!(
            read(&packed.join(path)),
            content(path),
            "{path} in the pack's mount"
        );
    }
    rig.stop().await;
}

/// Asserts that the job mount of the input tree of two paths (a file and a folder) and two extra
/// blobs (a whole object and a range of a pack) lists exactly the paths asked for, the folders
/// above them, everything below the folder asked for, and the extra blobs, and nothing else: no
/// sibling of a path asked for appears. Each file of it reads its own bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_tree_has_exactly_the_paths() {
    let Some(mut rig) = start("tstr-paths").await else {
        return;
    };
    let tree = tree_of(&FILES);
    rig.put_whole(&FILES).await;
    write_tree_records(&rig.front(), &tree).await.unwrap();
    let gen_bytes = content("out/gen.h");
    rig.put_upstream(&whole_key(&gen_bytes), gen_bytes.clone())
        .await;
    let (pack, pack_key, _) = pack_of(&["out/pack/first", "out/pack/part"]);
    rig.put_upstream(&pack_key, pack).await;
    let part = content("out/pack/part");
    let extra = [
        ExtraBlob {
            path: "out/gen.h".to_owned(),
            sha256: TreeDigest::of(&gen_bytes),
            size: gen_bytes.len() as u64,
            mode: Mode::FILE,
            from: None,
        },
        ExtraBlob {
            path: "out/pack/part".to_owned(),
            sha256: TreeDigest::of(&part),
            size: part.len() as u64,
            mode: Mode::FILE,
            from: Some(BlobSource {
                key: Arc::from(pack_key.as_str()),
                offset: content("out/pack/first").len() as u64,
            }),
        },
    ];

    let mounted = rig
        .mount_input("paths", tree.root, &["src/app/main.rs", "src/lib"], &extra)
        .await;
    let expected: BTreeSet<String> = [
        "out",
        "out/gen.h",
        "out/pack",
        "out/pack/part",
        "src",
        "src/app",
        "src/app/main.rs",
        "src/lib",
        "src/lib/a.rs",
        "src/lib/deep",
        "src/lib/deep/b.rs",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(listing(&mounted), expected);
    for path in [
        "src/app/main.rs",
        "src/lib/a.rs",
        "src/lib/deep/b.rs",
        "out/gen.h",
        "out/pack/part",
    ] {
        assert_eq!(read(&mounted.join(path)), content(path), "{path}");
    }
    rig.stop().await;
}

/// Asserts that making the input tree of a file and a folder reads, through the node, each record
/// of the folders on those paths and below the folder, each as often as each other, and no record of a folder on no path
/// (`docs`, `tools`, `tools/gen`); and that its job mount, listed and read whole, reads no record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_tree_reads_only_the_folders_on_its_paths() {
    let Some(mut rig) = start("tstr-folders").await else {
        return;
    };
    let tree = tree_of(&FILES);
    rig.put_whole(&FILES).await;
    write_tree_records(&rig.front(), &tree).await.unwrap();
    let names = record_keys(&FILES, &FOLDERS, &tree);
    let keys: Vec<String> = names.values().cloned().collect();
    let before = rig.seen_all(&keys).await;

    let front = rig.front();
    let paths = ["src/app/main.rs".to_owned(), "src/lib".to_owned()];
    let made = input_tree(&front, tree.root, &paths, &[]).await.unwrap();
    let made_reads = rig.seen_all(&keys).await;
    let on_paths = ["", "src", "src/app", "src/lib", "src/lib/deep"];
    read_only(&grown(&names, &before, &made_reads), &on_paths);

    front
        .put_content(&made.key, &made.digest, Bytes::from(made.bytes))
        .await
        .unwrap();
    let mounted = rig.mount_ref("folders", &made.key).await;
    for path in ["src/app/main.rs", "src/lib/a.rs", "src/lib/deep/b.rs"] {
        assert_eq!(read(&mounted.join(path)), content(path), "{path}");
    }
    assert_eq!(listing(&mounted).len(), 7);
    let mounted_reads = rig.seen_all(&keys).await;
    read_only(&grown(&names, &made_reads, &mounted_reads), &[]);
    rig.stop().await;
}

/// Asserts that reading one file four folders deep through the lazy mount at `trees/<root>` reads
/// the record of each folder on its path, each as often as each other, and no other record, and the
/// bytes of that file alone; and that the lazy mount of a second tree that holds the same subtree,
/// read down to the same file, reads its own root's record from the upstream as often as the first
/// read each of its records, and the shared folders' records and
/// the file's bytes from the node's cache, asking the upstream for none of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lazy_worktree_mount_reads_on_demand() {
    let Some(mut rig) = start("tstr-lazy").await else {
        return;
    };
    let first = tree_of(&DEEP_FILES);
    rig.put_whole(&DEEP_FILES).await;
    write_tree_records(&rig.front(), &first).await.unwrap();
    let names = record_keys(&DEEP_FILES, &DEEP_FOLDERS, &first);
    let blobs: BTreeMap<String, String> = DEEP_FILES
        .iter()
        .map(|path| ((*path).to_owned(), whole_key(&content(path))))
        .collect();
    let mut keys: Vec<String> = names.values().cloned().collect();
    keys.extend(blobs.values().cloned());
    let before = rig.seen_all(&keys).await;

    assert_eq!(read(&rig.lazy(&first.root).join(DEEP)), content(DEEP));
    let read_first = rig.seen_all(&keys).await;
    let per_record = read_only(&grown(&names, &before, &read_first), &DEEP_PATH);
    read_only(&grown(&blobs, &before, &read_first), &[DEEP]);

    // The second tree holds the folder `a/b` of the first as its `shared`.
    let shared = folder_digest(&DEEP_FILES, "a/b", &first);
    let own = content("own.txt");
    let mut second_entries = entries(&["own.txt"], "", &whole);
    second_entries.push(NewEntry {
        path: "shared".to_owned(),
        kind: NewKind::Tree { digest: shared },
    });
    let second = build_tree(None, second_entries, &TreeLimits::default()).unwrap();
    assert_eq!(
        second.records.len(),
        1,
        "the second tree's own record is its root"
    );
    rig.put_upstream(&whole_key(&own), own).await;
    write_tree_records(&rig.front(), &second).await.unwrap();
    let second_root = tree_record_key(&second.root);
    let before_second = rig.seen(&second_root).await;
    let read_before_second = rig.seen_all(&keys).await;

    let at = rig.lazy(&second.root).join("shared/c/d/deep.txt");
    assert_eq!(read(&at), content(DEEP));
    assert_eq!(rig.seen(&second_root).await - before_second, per_record);
    let read_second = rig.seen_all(&keys).await;
    read_only(&grown(&names, &read_before_second, &read_second), &[]);
    read_only(&grown(&blobs, &read_before_second, &read_second), &[]);
    rig.stop().await;
}

/// Asserts that the job mount of a version 2 tree list over one pack with its sidecar (the TSTREE
/// tree the job agent mounts today, which the rig's [`Tree`] writes) still reads every file, empty
/// file, link and directory of the tree, and lists nothing else, on the node that serves the TSTR
/// trees above.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tstree_job_mount_still_reads_its_tree() {
    let Some(mut rig) = start("tstr-tstree").await else {
        return;
    };
    let tree = Tree::new("tstree", 12, 4096).unwrap();
    rig.live.put(&tree).await.unwrap();
    let mounted = rig.mount_ref("tstree", tree.key()).await;
    rig.live.read(&mounted, &tree).await.unwrap();
    tokio::task::block_in_place(|| tree.check_listing(&mounted)).unwrap();
    rig.live.release(&source(AGENT, "tstree", 0)).await.unwrap();
    rig.stop().await;
}

/// Asserts that the second job of a tree the node holds whole sends the upstream no request for
/// it: its Prepare and Mount, and the read of every file, send no `HEAD` at all (no `LOCATE` of
/// the tree's pack) and no request that names the pack. The first job read every file, so every
/// cell of the pack is in the cache, and its source is released before the second is prepared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_job_of_a_cached_tree_sends_no_head() {
    let Some(mut rig) = start("tstr-cached-tree").await else {
        return;
    };
    let tree = Tree::new("cached", 12, 4096).unwrap();
    rig.live.put(&tree).await.unwrap();
    let mounted = rig.mount_ref("cached-1", tree.key()).await;
    rig.live.read(&mounted, &tree).await.unwrap();
    rig.live
        .release(&source(AGENT, "cached-1", 0))
        .await
        .unwrap();

    let heads = rig.heads().await;
    let pack = rig.seen(tree.pack_key()).await;
    let mounted = rig.mount_ref("cached-2", tree.key()).await;
    rig.live.read(&mounted, &tree).await.unwrap();
    assert_eq!(rig.heads().await - heads, 0, "HEADs of the second job");
    assert_eq!(
        rig.seen(tree.pack_key()).await - pack,
        0,
        "requests of the pack"
    );
    rig.live
        .release(&source(AGENT, "cached-2", 0))
        .await
        .unwrap();
    rig.stop().await;
}
