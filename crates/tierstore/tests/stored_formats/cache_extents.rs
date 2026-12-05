//! The local cache's directory `extents-v1`, which a release before this one made: a sparse file
//! of an object's full size and a JSON sidecar `<hex>.ext` that lists the filled ranges. This
//! release neither reads nor writes it: the fixtures are what that release wrote, and a start over
//! a directory that holds them ignores them and leaves them where they are (`tierstore gc legacy`
//! removes them). `obj/` holds whole objects only, so the release before this one reads the
//! directory this release leaves.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tierstore::server::local_cache::{CacheConfig, LocalCache, SystemDisk};
use tierstore::{Backend, ByteRange, FaultyBackend, MemoryBackend, Op, TestClock};
use tierstore_testkit::dir::TestDir;

const SIDECAR: &[u8] = include_bytes!("fixtures/cache_extents.json");
const SIDECAR_NEWER: &[u8] = include_bytes!("fixtures/cache_extents_newer.json");

const KEY: &str = "models/pack.bin";
const BODY: &[u8] = b"0123456789abcdef";
/// The SHA-256 of the key, which names the files of an object that is not named by its content.
const HEX: &str = "12b3b178996cd91e0e6dfd04499b007e2f3ac35fd4291836e55fa677a2051e99";

fn data_path(root: &Path) -> PathBuf {
    root.join("extents-v1").join("12").join("b3").join(HEX)
}

fn meta_path(root: &Path) -> PathBuf {
    root.join("extents-v1")
        .join("12")
        .join("b3")
        .join(format!("{HEX}.ext"))
}

/// The bytes of the data file the fixture entry has: `BODY` in its two ranges and zeros elsewhere.
fn data_bytes() -> Vec<u8> {
    let mut bytes = vec![0; BODY.len()];
    bytes[4..9].copy_from_slice(&BODY[4..9]);
    bytes[10..13].copy_from_slice(&BODY[10..13]);
    bytes
}

/// A directory whose entry by extents has `data_bytes()` as its file, with `sidecar` as its
/// sidecar.
fn directory_with(scratch: &Path, sidecar: &[u8]) -> PathBuf {
    let root = scratch.join("cache");
    fs::create_dir_all(data_path(&root).parent().unwrap()).unwrap();
    fs::write(data_path(&root), data_bytes()).unwrap();
    fs::write(meta_path(&root), sidecar).unwrap();
    root
}

/// A cache over `root`: one that holds the lock of the directory if `locked`, else one that takes
/// none and is read-write.
fn open(
    root: &Path,
    upstream: Arc<dyn Backend>,
    clock: Arc<TestClock>,
    locked: bool,
) -> LocalCache {
    let config = CacheConfig::new(root, 1 << 20, vec![("models/".to_owned(), true)]);
    if locked {
        LocalCache::open_locked(config, upstream, Arc::new(SystemDisk), clock).unwrap()
    } else {
        LocalCache::open(config, upstream, Arc::new(SystemDisk), clock).unwrap()
    }
}

/// An upstream that holds `BODY` at `KEY`, counting its calls.
async fn upstream(clock: &Arc<TestClock>) -> Arc<FaultyBackend> {
    let memory = Arc::new(MemoryBackend::with_clock(clock.clone()));
    memory.put(KEY, BODY.to_vec().into()).await.unwrap();
    Arc::new(FaultyBackend::new(memory))
}

/// Asserts that a start over a directory that holds an entry by extents (the fixture, one a later
/// release added a field to, and one whose ranges are damaged) holds nothing of it, in a cache
/// that takes no lock and in one that holds it: no object and no byte indexed, nothing counted as
/// discarded, and the data file and the sidecar are still there byte for byte.
#[tokio::test]
async fn a_start_ignores_the_entry_by_extents_and_leaves_its_files() {
    let damaged = String::from_utf8(SIDECAR.to_vec())
        .unwrap()
        .replace("[[4,5],[10,3]]", "[[10,3],[4,5]]");
    let sidecars: [(&str, &[u8]); 3] = [
        ("fixture", SIDECAR),
        ("newer", SIDECAR_NEWER),
        ("damaged", damaged.as_bytes()),
    ];
    for (name, sidecar) in sidecars {
        for locked in [false, true] {
            let scratch = TestDir::under(
                env!("CARGO_TARGET_TMPDIR"),
                &format!("stored-extents-ignored-{name}-{locked}"),
            );
            let root = directory_with(scratch.path(), sidecar);
            let clock = Arc::new(TestClock::new());
            let cache = open(&root, upstream(&clock).await, clock, locked);
            let what = format!("{name}, locked {locked}");
            assert_eq!(cache.held(), (0, 0), "{what}");
            assert_eq!(cache.counters().discarded_at_start(), 0, "{what}");
            assert_eq!(fs::read(data_path(&root)).unwrap(), data_bytes(), "{what}");
            assert_eq!(fs::read(meta_path(&root)).unwrap(), sidecar, "{what}");
        }
    }
}

/// Asserts that a cache over a directory holding the entry of the fixture never serves from it: a
/// ranged read of a range the entry holds, and a read of the whole object, give the upstream's
/// bytes with a GET of the upstream, the whole read keeps the object in `obj/` under the same name
/// the entry has, and the entry's two files are as they were.
#[tokio::test]
async fn a_cache_reads_the_object_from_the_upstream_beside_the_entry_by_extents() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-extents-read");
    let root = directory_with(scratch.path(), SIDECAR);
    let clock = Arc::new(TestClock::new());
    let upstream = upstream(&clock).await;
    let cache = open(&root, upstream.clone(), clock, true);

    assert_eq!(
        cache.get(KEY, Some(ByteRange::new(5, 3))).await.unwrap(),
        "567"
    );
    assert!(upstream.calls(Op::Get) > 0);
    assert_eq!(cache.get(KEY, None).await.unwrap(), BODY);
    assert_eq!(cache.held(), (16, 1));
    let mut in_obj = names_under(&root.join("obj"));
    in_obj.sort();
    assert_eq!(in_obj, [HEX.to_owned(), format!("{HEX}.meta")]);
    assert_eq!(fs::read(data_path(&root)).unwrap(), data_bytes());
    assert_eq!(fs::read(meta_path(&root)).unwrap(), SIDECAR);
}

/// Asserts that this release makes no `extents-v1/` of its own: a cache over a directory of the
/// release before the extents, which has none, keeps an object in `obj/` as two files (its data and
/// its `.meta`) and makes no `extents-v1/`, so the release before this one finds in the directory
/// what it wrote.
#[tokio::test]
async fn a_cache_makes_no_extents_directory() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-extents-beside");
    let clock = Arc::new(TestClock::new());
    let upstream = upstream(&clock).await;
    upstream
        .put("models/other.bin", "hello".into())
        .await
        .unwrap();
    let root = scratch.path().join("cache");
    let cache = open(&root, upstream, clock, true);
    assert_eq!(cache.get("models/other.bin", None).await.unwrap(), "hello");
    assert_eq!(cache.get(KEY, None).await.unwrap(), BODY);

    let mut in_obj = names_under(&root.join("obj"));
    in_obj.sort();
    assert_eq!(in_obj.len(), 4);
    assert_eq!(
        in_obj.iter().filter(|name| name.ends_with(".meta")).count(),
        2
    );
    assert!(!root.join("extents-v1").exists());
}

/// The file names under `dir`, at any depth.
fn names_under(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            names.extend(names_under(&path));
        } else {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names
}
