//! The entries of `packs-v2/` that no process has open, counted against the budget: by a pass
//! after the store let go of them, and across a live hand-over of a cache node, whose local cache
//! and read path share one budget and one file system. The evictor's and the committer's clock is
//! injected and moved by hand; the hand-over is driven by its own steps (the offer, `ready`, the
//! end of the old instance's writes, the take), and the old instance's end by its drop.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use hyper::StatusCode;
use tierstore_fetch_api::entry::EntryStore as _;
use tierstore_journal::FileKind;
use tierstore_testkit::dir::TestDir;

use super::super::testing::{FakeDisk, Rig, digest, pattern};
use super::stack::{self, Held, Stack, StackParts};
use super::stack_tests::{Front, gone, holding, parts, settled};
use super::testing::{MIB, generation, object, pack_id};
use crate::server::local_cache::{LocalCache, Mode, Tick};
use crate::server::lock::Received;

/// The bytes of the disk the files under `dir`, at any depth, take (their blocks).
fn taken_under(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let taken = entries.flatten().map(|entry| match entry.metadata() {
        Ok(meta) if meta.is_dir() => taken_under(&entry.path()),
        Ok(meta) => meta.blocks().saturating_mul(512),
        Err(_) => 0,
    });
    taken.sum()
}

/// The bytes of the disk the data files of the entries under `packs` take.
fn data_bytes(packs: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(packs) else {
        return 0;
    };
    let taken = entries.flatten().map(|entry| {
        let path = entry.path();
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => data_bytes(&path),
            Ok(meta) if path.extension().is_some_and(|ext| ext == "pack") => {
                meta.blocks().saturating_mul(512)
            }
            _ => 0,
        }
    });
    taken.sum()
}

/// The file of `kind` beside the data file `data` of an entry.
fn beside(data: &Path, kind: FileKind) -> PathBuf {
    let mut name = data.with_extension("").into_os_string();
    name.push(kind.suffix());
    PathBuf::from(name)
}

/// Sets the time of last change of the file at `path` to `seconds` after the epoch.
fn written_at(path: &Path, seconds: u64) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

/// Reads `key` through `front` (its bytes are `bytes`, of the generation `g`) into the read path
/// `stack`, and lets the store go of the entry the way a pass past the bound of the open entries
/// does, once a pass of the evictor's loop has seen it open (`looked` is called before the pass):
/// its data file, last written `seconds` after the epoch.
async fn read_and_let_go(
    (front, stack, looked): (&Front, &Stack, &dyn Fn()),
    (key, bytes, g): (&str, &Bytes, u8),
    seconds: u64,
) -> PathBuf {
    front.holds(&[(key, bytes)]).await;
    assert_eq!(front.get(key).await, (StatusCode::OK, bytes.to_vec()));
    settled(stack).await;
    let data = (stack.store().entry(&pack_id(key, generation(g))))
        .unwrap()
        .path(FileKind::Data);
    written_at(&data, seconds);
    looked();
    assert!(stack.pass().is_some());
    assert_eq!(stack.served().let_go_past(0, usize::MAX), 1);
    data
}

/// Asserts that a pass counts the entries the store let go of against the budget, with the file
/// system far from its floor: three objects of 3 MiB read one at a time and each let go of once a
/// pass saw it open leave 9 MiB in `packs-v2/` that no entry of the store counts; with a budget
/// of 8 MiB the oldest of them is removed (its data, journal and snapshot), the other two are
/// kept, and the evictor counts the 6 MiB their data files take. One of them read again is open
/// and still counted as closed, 9 MiB in all: the next pass looks at the directory, removes
/// nothing, and counts 6 MiB again. A pass that judged the open entries alone removed none of
/// them, and `packs-v2/` grew past its budget with every let-go until the file system was down
/// to its floor.
#[tokio::test]
async fn a_pass_counts_the_entries_let_go_of_against_the_budget() {
    let dir = TestDir::under(std::env::temp_dir(), "tsclosed-budget");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let objects: Vec<(String, Bytes, u8)> = (0..3_u8)
        .map(|n| (format!("cas/kept{n}"), object(3 * MIB, 11 + n), 11 + n))
        .collect();
    let held: Vec<_> = (objects.iter())
        .map(|(key, bytes, g)| (key.as_str(), bytes, generation(*g)))
        .collect();
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &holding(&held))).unwrap();
    let front = Front::over("tsclosed-budget-front", &stack);
    let mut data = Vec::new();
    for ((key, bytes, g), seconds) in objects.iter().zip([10, 20, 30]) {
        let read = (key.as_str(), bytes, *g);
        data.push(read_and_let_go((&front, &stack, &|| {}), read, seconds).await);
    }
    assert!(stack.store().packs().is_empty());
    assert!(stack.pass().is_some());
    for kind in [FileKind::Data, FileKind::Journal, FileKind::Snapshot] {
        let path = beside(&data[0], kind);
        assert!(!path.exists(), "{path:?} of the oldest entry");
    }
    assert!(
        data[1].exists() && data[2].exists(),
        "the budget holds them"
    );
    assert_eq!(stack.counted(), 6 * MIB);
    assert_eq!(stack.counted(), data_bytes(&root.join("packs-v2")));
    let (key, bytes, _) = &objects[1];
    assert_eq!(front.get(key).await, (StatusCode::OK, bytes.to_vec()));
    settled(&stack).await;
    assert!(stack.pass().is_some());
    assert!(
        data[1].exists() && data[2].exists(),
        "counted twice, removed for nothing"
    );
    assert_eq!(stack.counted(), 6 * MIB);
}

/// The parts of the read path of a cache node over `root` that shares `cache`'s budget of
/// `budget` and its file system `disk`.
fn node_parts(
    (root, budget, disk): (&Path, u64, &Arc<FakeDisk>),
    cache: &LocalCache,
    upstream: &Arc<tierstore_fetch_api::fake::FakeUpstream>,
) -> StackParts {
    let mut parts = parts(root, budget, root, upstream);
    let cache = cache.clone();
    let held: Held = Arc::new(move || cache.held().0);
    parts.beside = Some(held);
    parts.disk = disk.clone();
    parts
}

/// A blob of `len` bytes kept under `cas/l/` in `rig`'s upstream: its digest.
async fn blob(rig: &Rig, len: usize) -> String {
    let bytes = pattern(len);
    let sha = digest(&bytes);
    rig.put(&format!("cas/l/{sha}"), &bytes).await;
    sha
}

/// Asserts a live hand-over of a cache node whose local cache of 24 MiB and read path share that
/// budget and a file system of 40 MiB that keeps 4 MiB (10 percent) free. The old instance keeps
/// small blobs whole, then serves twenty large objects of 2 MiB from its read path, each let go
/// of once read: 40 MiB in all, more than the budget, which its passes keep `packs-v2/` within.
/// The new instance starts beside it read-only and without the evictor lock; the hand-over runs
/// its steps (the offer, `ready`, the end of the old instance's writes and the write of its saved
/// index, the take). Then, while the old instance still runs and is still the evictor:
///
/// - the new instance's index holds the old one's objects, the same count and bytes;
/// - every read is answered: the old one's blobs are hits, two blobs of 3 MiB it never had are
///   filled (no fill is refused as `no space` while the cache holds less than its budget), and two
///   large objects are read through the new read path.
///
/// Once the old instance is gone, the new one's next pass takes the evictor lock, and what its
/// evictor counts in `packs-v2/` is what the data files on disk take, within the budget less what
/// the local cache holds. A read path that judged its open entries alone left the entries it let
/// go of uncounted: they filled the file system to its floor, the fills of the new instance were
/// refused as `no space`, and a FUSE open of a file they would have given failed.
///
/// The free space of the file system is what the files under the test's directory leave of its
/// 40 MiB, read before each pass and each fill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_hand_over_keeps_the_index_and_the_count_and_answers_every_read() {
    let budget = 24 * MIB;
    let rig = Rig::with("tsclosed-hand", |cache| cache.budget = budget);
    let root = rig.config.path.clone();
    let looked = || {
        let total = 40 * MIB;
        let free = total.saturating_sub(taken_under(rig.dir.path()));
        rig.disk.set_space(total, free);
    };
    let open = || rig.locked();
    let large: Vec<(String, Bytes, u8)> = (0..22_u8)
        .map(|n| (format!("cas/large{n:02}"), object(2 * MIB, 40 + n), 40 + n))
        .collect();
    let stored: Vec<_> = (large.iter())
        .map(|(key, bytes, g)| (key.as_str(), bytes, generation(*g)))
        .collect();
    let upstream = holding(&stored);
    let node = (root.as_path(), budget, &rig.disk);

    let old = open();
    assert_eq!(old.mode(), Mode::ReadWrite);
    let old_stack = stack::start(node_parts(node, &old, &upstream)).unwrap();
    stack::attach(&old, &old_stack, true);
    assert!(old_stack.is_evictor());
    let mut small = Vec::new();
    for n in 0..4 {
        let sha = blob(&rig, 64 * 1024 + n).await;
        looked();
        old.fill_manifest(&sha).await.unwrap();
        small.push(sha);
    }
    let old_front = Front::over("tsclosed-hand-old", &old_stack);
    for ((key, bytes, g), seconds) in large[..20].iter().zip(1..) {
        let read = (key.as_str(), bytes, *g);
        read_and_let_go((&old_front, &old_stack, &looked), read, seconds).await;
    }
    looked();
    assert!(old_stack.pass().is_some());

    let new = open();
    assert_eq!(new.mode(), Mode::ReadOnly);
    let new_stack = stack::start(node_parts(node, &new, &upstream)).unwrap();
    stack::attach(&new, &new_stack, true);
    assert!(!new_stack.is_evictor());
    let (path, fd) = old.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    old.hand_writes();
    old.writes_ended().await;
    assert_eq!(new.take_handed(received).unwrap(), Tick::Took);
    assert_eq!(new.mode(), Mode::ReadWrite);
    assert_eq!(new.held(), old.held(), "the old instance's objects");
    assert_eq!(new.held().1, small.len());

    // The old instance runs on, the evictor, until it exits.
    looked();
    assert!(old_stack.pass().is_some());
    for sha in &small {
        looked();
        assert_eq!(new.fill_manifest(sha).await, Ok(()), "a hit of {sha}");
    }
    for n in 0..2 {
        let sha = blob(&rig, usize::try_from(3 * MIB).unwrap() + n).await;
        looked();
        assert_eq!(new.fill_manifest(&sha).await, Ok(()), "a fill of {sha}");
    }
    let new_front = Front::over("tsclosed-hand-new", &new_stack);
    for (key, bytes, _) in &large[20..] {
        new_front.holds(&[(key.as_str(), bytes)]).await;
        assert_eq!(new_front.get(key).await, (StatusCode::OK, bytes.to_vec()));
    }

    let store = Arc::downgrade(old_stack.store());
    drop(old_front);
    drop(old_stack);
    drop(old);
    gone(store).await;
    settled(&new_stack).await;
    looked();
    assert!(new_stack.pass().is_some());
    assert!(new_stack.is_evictor());
    let on_disk = data_bytes(&root.join("packs-v2"));
    assert_eq!(new_stack.counted(), on_disk);
    let share = budget - new.held().0;
    assert!(on_disk <= share, "{on_disk} bytes past {share}");
}
