//! The local cache's saved index, `index`: JSON lines that a holder of the cache directory writes
//! so that a start loads one file instead of reading every object's files. A release that does not
//! know the file reads the directory as before and leaves the file where it is. The file of the
//! release before this one, which also has lines for entries by extents and objects of origin
//! `span`, loads here without them.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use sha2::{Digest as _, Sha256};
use tierstore::server::local_cache::{CacheConfig, LocalCache, SystemDisk};
use tierstore::{Backend, FaultyBackend, MemoryBackend, Op, TestClock};
use tierstore_testkit::dir::TestDir;

const INDEX: &[u8] = include_bytes!("fixtures/cache_index.jsonl");
const INDEX_NEWER: &[u8] = include_bytes!("fixtures/cache_index_newer.jsonl");

/// The object of the fixture whose files are in the directory, and its bytes.
const KEY_A: &str = "models/a.bin";
const BODY_A: &[u8] = b"index fixture";
const HEX_A: &str = "bad625a3890ea33470a191b8cf197639d3565ab738e4d040304dbf4c1707d7af";
/// The object of the fixture whose files are not: the index holds it, and its first read finds it
/// gone.
const KEY_B: &str = "models/b.bin";
const BODY_B: &[u8] = b"seven b";
/// The pack the fixture holds an entry by extents of (which this release does not keep), and its
/// bytes.
const KEY_P: &str = "models/pack.bin";
const BODY_P: &[u8] = b"0123456789abcdef";
const HEX_P: &str = "12b3b178996cd91e0e6dfd04499b007e2f3ac35fd4291836e55fa677a2051e99";
/// The time the fixture says of every object, and the time of the data file of `KEY_A`.
const MODIFIED: u64 = 1_790_000_000_000;

/// A directory with the files of `KEY_A` (a data file whose time is `MODIFIED` and its manifest)
/// and of the entry by extents of `KEY_P` the release before this one made (its ranges `[4, 9)` and
/// `[10, 13)` filled, the rest a hole), and no saved index.
fn directory(scratch: &Path) -> PathBuf {
    let root = scratch.join("cache");
    let leaf = root.join("obj").join(&HEX_A[..2]).join(&HEX_A[2..4]);
    fs::create_dir_all(&leaf).unwrap();
    let manifest = format!(
        r#"{{"key":"{KEY_A}","size":13,"sha256":"{}","tag":"\"a1\"","modified":{MODIFIED}}}"#,
        hex::encode(Sha256::digest(BODY_A))
    );
    fs::write(leaf.join(format!("{HEX_A}.meta")), manifest).unwrap();
    fs::write(leaf.join(HEX_A), BODY_A).unwrap();
    let file = fs::File::options()
        .write(true)
        .open(leaf.join(HEX_A))
        .unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_millis(MODIFIED))
        .unwrap();
    let extents = root.join("extents-v1").join(&HEX_P[..2]).join(&HEX_P[2..4]);
    fs::create_dir_all(&extents).unwrap();
    let mut bytes = vec![0; BODY_P.len()];
    bytes[4..9].copy_from_slice(&BODY_P[4..9]);
    bytes[10..13].copy_from_slice(&BODY_P[10..13]);
    fs::write(extents.join(HEX_P), bytes).unwrap();
    let manifest = format!(
        r#"{{"key":"{KEY_P}","size":16,"tag":"\"p1\"","modified":{MODIFIED},"extents":[[4,5],[10,3]]}}"#
    );
    fs::write(extents.join(format!("{HEX_P}.ext")), manifest).unwrap();
    root
}

/// The data file of the entry by extents `directory` makes.
fn extents_file(root: &Path) -> PathBuf {
    let leaf = root.join("extents-v1").join(&HEX_P[..2]).join(&HEX_P[2..4]);
    leaf.join(HEX_P)
}

/// `fixture` with the stamp of `.stage/` under `root` in its header (made if it is not there), and
/// its end line made again: the file a holder of this directory would have written.
fn stamped(root: &Path, fixture: &[u8]) -> Vec<u8> {
    let stage = root.join(".stage");
    fs::create_dir_all(&stage).unwrap();
    let meta = fs::metadata(&stage).unwrap();
    let stamp = format!(
        r#""stage":[{},{},{},{}]"#,
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec()
    );
    let text = String::from_utf8(fixture.to_vec()).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.pop();
    let header = lines[0].replace(r#""stage":[1,1,1,1]"#, &stamp);
    let mut body = format!("{header}\n");
    for line in &lines[1..] {
        body.push_str(line);
        body.push('\n');
    }
    let sha = hex::encode(Sha256::digest(body.as_bytes()));
    let entries = lines.len() - 1;
    body.push_str(&format!(
        r#"{{"end":{{"entries":{entries},"sha256":"{sha}"}}}}"#
    ));
    body.push('\n');
    body.into_bytes()
}

/// A cache over `root` that keeps what is under `models/`, which takes no lock.
fn open(root: &Path, upstream: Arc<dyn Backend>) -> LocalCache {
    let config = CacheConfig::new(root, 1 << 20, vec![("models/".to_owned(), true)]);
    let clock = Arc::new(TestClock::new());
    LocalCache::open(config, upstream, Arc::new(SystemDisk), clock).unwrap()
}

/// An upstream that holds the three objects, counting its calls.
async fn upstream() -> Arc<FaultyBackend> {
    let memory = Arc::new(MemoryBackend::new());
    for (key, body) in [(KEY_A, BODY_A), (KEY_B, BODY_B), (KEY_P, BODY_P)] {
        memory.put(key, body.to_vec().into()).await.unwrap();
    }
    Arc::new(FaultyBackend::new(memory))
}

/// Asserts that a cache over a directory whose saved index is `fixture` (with the stamp of the
/// directory's `.stage/`) loads it without a look at the files: it holds the object whose files
/// are gone too, and none of the entries by extents or of origin `span` the file may have (the
/// pack is not held, and its entry of the release before is left as it is); that the object whose
/// files are there is a hit, and the objects whose files are gone are read from the upstream.
async fn loads(name: &str, fixture: &[u8]) {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), name);
    let root = directory(scratch.path());
    fs::write(root.join("index"), stamped(&root, fixture)).unwrap();
    let upstream = upstream().await;
    let cache = open(&root, upstream.clone());
    let before = fs::read(extents_file(&root)).unwrap();
    assert_eq!(cache.held(), (13 + 7, 2));
    assert_eq!(cache.get(KEY_A, None).await.unwrap(), BODY_A);
    assert_eq!(upstream.calls(Op::Get), 0);
    assert_eq!(cache.get(KEY_B, None).await.unwrap(), BODY_B);
    assert_eq!(upstream.calls(Op::Get), 1);
    // The pack is read whole from the upstream, not served from the ranges the old entry holds.
    assert_eq!(cache.get(KEY_P, None).await.unwrap(), BODY_P);
    assert_eq!(upstream.calls(Op::Get), 2);
    let after = fs::read(extents_file(&root)).unwrap();
    assert_eq!(after, before);
}

/// Asserts that this release loads the fixture.
#[tokio::test]
async fn this_release_loads_the_fixture() {
    loads("stored-index-read", INDEX).await;
}

/// Asserts that this release loads a file of a later release that has a header field, a line kind
/// and an entry field it does not know.
#[tokio::test]
async fn this_release_loads_a_file_with_lines_and_fields_it_does_not_know() {
    loads("stored-index-newer", INDEX_NEWER).await;
}

/// Asserts that this release loads the fixture with an object of origin `span` added to it, as the
/// release before this one wrote it for the bytes it cut out of a pack: the object is not held,
/// and the others are.
#[tokio::test]
async fn this_release_passes_over_an_object_of_origin_span() {
    let text = String::from_utf8(INDEX.to_vec()).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    let end = lines.pop().unwrap();
    let span = format!(
        r#"{{"whole":{{"hex":"{}","size":9,"tag":"\"s1\"","modified":{MODIFIED},"origin":"span","seed":5}}}}"#,
        "ab".repeat(32)
    );
    lines.push(&span);
    lines.push(end);
    let with_span = format!("{}\n", lines.join("\n"));
    loads("stored-index-span", with_span.as_bytes()).await;
}

/// Asserts that a directory that holds the saved index is read by the scan of `obj/` as a release
/// that does not know the file reads it (here because `.stage/` has not the fixture's stamp): it
/// holds what the files hold and no more, and the file is left where it is.
#[tokio::test]
async fn the_scan_reads_a_directory_with_the_file_as_before_and_leaves_it() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-index-scan");
    let root = directory(scratch.path());
    fs::write(root.join("index"), INDEX).unwrap();
    let upstream = upstream().await;
    let cache = open(&root, upstream.clone());
    assert_eq!(cache.held(), (13, 1));
    assert_eq!(fs::read(root.join("index")).unwrap(), INDEX);
    assert_eq!(cache.get(KEY_A, None).await.unwrap(), BODY_A);
    assert_eq!(upstream.calls(Op::Get), 0);
}

/// Asserts that a holder that read the directory writes the line of the fixture for its object,
/// byte for byte, and no line for the entry by extents of the release before. Catches a renamed,
/// removed or re-meant field of a line.
#[tokio::test]
async fn a_holder_writes_the_lines_of_the_fixture() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-index-write");
    let root = directory(scratch.path());
    let cache = open(&root, upstream().await);
    cache.tick().unwrap();
    let written = String::from_utf8(fs::read(root.join("index")).unwrap()).unwrap();
    let fixture = String::from_utf8(INDEX.to_vec()).unwrap();
    let lines: Vec<&str> = written.lines().collect();
    let wanted: Vec<&str> = fixture.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with(r#"{"format":"tierstore-cache-index","version":1,"stage":["#));
    assert_eq!(lines[1], wanted[1]);
    assert!(lines[2].starts_with(r#"{"end":{"entries":1,"sha256":""#));
}
