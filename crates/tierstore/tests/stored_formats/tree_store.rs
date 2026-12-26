//! The tree store's files, version 1: the bytes of the first release's example, a records tree and
//! an image tree, each placed, as `fixtures/tree_store/` has them.
//!
//! The directory is a cache directory's `trees/` and `placements/`: the records tree
//! `704da45d...` (the fixtures of `tree_record.rs`: `records` and `sources`) placed at the S3
//! prefix `build-cas/rec/` and the mount path `rec`, and the image tree `fec08016...` (the bytes
//! of `fixtures/tree_list_v2.bin` as `image`) placed at the mount path `img`, both created at
//! 1800000000000 ms with a lease of an hour. This release's store writes those files byte for byte
//! and reads them back; the Mojo tree store of `src/tierstore_cache` writes and reads the same
//! bytes (its test `tests/test_tree_store_fixture.mojo`), so a change of either side that the
//! other cannot read fails in one of the two tests.
//!
//! This is the format's first release in this directory, so there is no earlier reader to run on
//! newer files and no earlier files to read; the test that runs the previous release on newer
//! files and the newer on the previous release's arrives with the first change of the format, and
//! starts from these fixtures. Beside it, `compat/tests/trees.rs` runs the two releases over one
//! cache directory.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tierstore::server::local_cache::trees::{
    CreateRequest, ImageRequest, Location, TreeStore, TreesConfig,
};
use tierstore::server::local_cache::{CacheConfig, Disk, LocalCache, Space, SystemDisk};
use tierstore::{
    Backend, BlobSource, DirBackend, Mode, NewEntry, NewKind, TestClock, TreeDigest, TreeImage,
    TreeLimits, build_tree,
};
use tierstore_testkit::dir::TestDir;

/// The tree of the records fixtures.
const ROOT: &str = "704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899";
/// The image tree: the SHA-256 of `tree_list_v2.bin`.
const IMAGE: &str = "fec08016bb468cc39dc5155cada5ebfe6806cdb10b5d0cb58b7df724f6ac72dc";
/// The placement of the records tree at `[s3 build-cas rec/, fs rec]`.
const RECORDS_ID: &str = "1ea84a645b67ca2df9564c4d6b6401a8";
/// The placement of the image tree at `[fs img]`.
const IMAGE_ID: &str = "d8471bc0cf711835fef56ba7a683f15e";
/// When the placements were made, in milliseconds since the Unix epoch.
const CREATED_MS: u64 = 1_800_000_000_000;
/// When their leases end.
const EXPIRES_MS: u64 = 1_800_003_600_000;
/// The lease of both placements.
const TTL: Duration = Duration::from_secs(3600);

const IMAGE_BYTES: &[u8] = include_bytes!("fixtures/tree_list_v2.bin");

/// The directory of the fixtures of the tree store.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/stored_formats/fixtures/tree_store")
}

/// A disk whose free space is always ample, so that no test depends on the host's disk.
#[derive(Debug)]
struct AmpleDisk;

impl Disk for AmpleDisk {
    fn space(&self, _path: &Path) -> io::Result<Space> {
        Ok(Space {
            total: 1 << 40,
            free: 1 << 40,
        })
    }

    fn link(&self, from: &Path, to: &Path) -> io::Result<()> {
        SystemDisk.link(from, to)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        SystemDisk.links(path)
    }

    fn touch(&self, path: &Path, millis: u64) -> io::Result<()> {
        SystemDisk.touch(path, millis)
    }
}

fn digest(text: &str) -> TreeDigest {
    TreeDigest::from_hex(text).unwrap()
}

fn mode(bits: u16) -> Mode {
    Mode::new(bits).unwrap()
}

/// The entries of the request of `tree_record.rs`, in its order.
fn entries() -> Vec<NewEntry> {
    let file = |path: &str, mode: Option<Mode>, size: u64, sha256: TreeDigest, from| NewEntry {
        path: path.into(),
        kind: NewKind::File {
            mode,
            sha256,
            size,
            from,
        },
    };
    vec![
        NewEntry {
            path: "lib".into(),
            kind: NewKind::Symlink {
                target: "bin".into(),
            },
        },
        file(
            "su",
            Some(self::mode(0o4755)),
            16,
            digest(&"33".repeat(32)),
            Some(BlobSource {
                key: "cas/d/n7/b2/0000000000000041".into(),
                offset: 524_288,
            }),
        ),
        file("empty.h", None, 0, TreeDigest::of(b""), None),
        file(
            "cc",
            Some(self::mode(0o755)),
            1_048_576,
            digest(&"22".repeat(32)),
            None,
        ),
        file("bin/a.txt", None, 3, TreeDigest::of(b"abc"), None),
        NewEntry {
            path: "bin".into(),
            kind: NewKind::Dir {
                mode: Some(self::mode(0o1777)),
            },
        },
    ]
}

/// The scratch directory of a test, and the cache directory in it.
fn scratch(name: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), name);
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    (dir, cache)
}

/// The tree store over the cache directory `cache`, read-write, at `now` milliseconds.
fn store(scratch: &Path, cache: &Path, now: u64) -> TreeStore {
    let upstream = scratch.join("upstream");
    std::fs::create_dir_all(&upstream).unwrap();
    let clock = Arc::new(TestClock::new());
    clock.set(now);
    let config = CacheConfig::new(cache, 1 << 20, vec![("cas/".to_owned(), true)]);
    let backend: Arc<dyn Backend> = Arc::new(DirBackend::open(&upstream).unwrap());
    let cache = LocalCache::open(config, backend, Arc::new(AmpleDisk), clock).unwrap();
    TreeStore::open(cache, TreesConfig::default()).unwrap()
}

/// Every file under `trees/` and `placements/` of `root`, by its path below `root` and its bytes.
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                out.insert(name.to_owned(), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    for name in ["trees", "placements"] {
        walk(root, &root.join(name), &mut out);
    }
    out
}

/// Copies the directory `from` into `to`, files and directories.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_dir(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

/// A store at 1800000000000 over an empty cache directory writes the records tree at
/// `[s3 build-cas rec/, fs rec]` and the image tree at `[fs img]`, and the files it leaves under
/// `trees/` and `placements/` are the fixtures, by name and by bytes, and no others.
#[test]
fn the_tree_store_writes_the_fixture_files() {
    let (scratch, cache) = scratch("stored-tree-store-write");
    let store = store(scratch.path(), &cache, CREATED_MS);

    let built = build_tree(None, entries(), &TreeLimits::default()).unwrap();
    let records = store
        .create(CreateRequest {
            built,
            at: vec![
                Location::s3("build-cas", "rec/").unwrap(),
                Location::fs("rec").unwrap(),
            ],
            ttl: Some(TTL),
            ready: false,
        })
        .unwrap();
    assert_eq!(records.tree, digest(ROOT));
    assert_eq!(records.placement.as_str(), RECORDS_ID);

    let bytes = Bytes::from_static(IMAGE_BYTES);
    let image = TreeImage::open(bytes.clone(), &TreeLimits::default(), |_| {}).unwrap();
    let made = store
        .create_image(ImageRequest {
            image: Arc::new(image),
            digest: TreeDigest::of(&bytes),
            at: vec![Location::fs("img").unwrap()],
            ttl: Some(TTL),
            ready: false,
            staged: None,
        })
        .unwrap();
    assert_eq!(made.tree, digest(IMAGE));
    assert_eq!(made.placement.as_str(), IMAGE_ID);

    let written = files(&cache);
    let fixture = files(&fixtures());
    assert_eq!(
        written.keys().collect::<Vec<_>>(),
        fixture.keys().collect::<Vec<_>>(),
        "the names of the files"
    );
    for (name, bytes) in &fixture {
        assert!(written[name] == *bytes, "the bytes of {name}");
    }
}

/// A store at 1800000000000 over a copy of the fixtures keeps both trees and both placements, with
/// their trees, locations and times; a key under each locates to its tree; and every fixture file
/// is still in the directory.
#[test]
fn the_tree_store_keeps_the_fixture_trees_and_placements() {
    let (scratch, cache) = scratch("stored-tree-store-read");
    copy_dir(&fixtures(), &cache);
    let store = store(scratch.path(), &cache, CREATED_MS);

    let at_s3 = store.locate_s3("build-cas", "rec/bin/a.txt").unwrap();
    assert_eq!(at_s3.placement.as_str(), RECORDS_ID);
    assert_eq!(at_s3.tree, digest(ROOT));
    assert_eq!(at_s3.path, "bin/a.txt");
    let at_fs = store.locate_fs("rec/cc").unwrap();
    assert_eq!(at_fs.placement, at_s3.placement);
    assert_eq!(at_fs.path, "cc");
    let info = store.placement(&at_s3.placement).unwrap();
    assert_eq!(info.tree, digest(ROOT));
    assert_eq!(
        info.locations,
        vec![
            Location::s3("build-cas", "rec/").unwrap(),
            Location::fs("rec").unwrap()
        ]
    );
    assert_eq!((info.created_ms, info.expires_ms), (CREATED_MS, EXPIRES_MS));
    assert!(!info.released);

    let at_img = store.locate_fs("img/bin/cc").unwrap();
    assert_eq!(at_img.placement.as_str(), IMAGE_ID);
    assert_eq!(at_img.path, "bin/cc");
    assert_eq!(at_img.tree, digest(IMAGE));
    let info = store.placement(&at_img.placement).unwrap();
    assert_eq!(info.tree, digest(IMAGE));
    assert_eq!(info.locations, vec![Location::fs("img").unwrap()]);
    assert_eq!((info.created_ms, info.expires_ms), (CREATED_MS, EXPIRES_MS));

    assert!(store.locate_s3("build-cas", "other/x").is_none());
    assert!(
        files(&cache) == files(&fixtures()),
        "nothing of the fixtures was dropped or changed"
    );
}
