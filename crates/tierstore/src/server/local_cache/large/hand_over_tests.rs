//! A live hand-over of a cache node whose local cache and read path share one budget and one file
//! system, with reads during it. The evictor's and the committer's clock is injected and moved by
//! hand; the hand-over is driven by its own steps (the offer, `ready`, the end of the old
//! instance's writes, the take), and the old instance's end by its drop.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use hyper::StatusCode;
use tierstore_fetch_api::entry::EntryStore as _;
use tierstore_journal::FileKind;

use super::super::testing::{FakeDisk, Rig, digest, pattern};
use super::stack::{self, Held, Stack, StackParts};
use super::stack_tests::{Front, gone, holding, parts, settled};
use super::testing::{MIB, generation, object, pack_id};
use crate::Backend as _;
use crate::server::handoff::testing::within;
use crate::server::local_cache::reconcile::Reconciled;
use crate::server::local_cache::{LocalCache, Mode, Tick, locked};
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

/// The bytes of the disk the files of the entries under `packs` take (their data, journal and
/// snapshot files: their blocks).
fn entry_bytes(packs: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(packs) else {
        return 0;
    };
    let taken = entries.flatten().map(|entry| {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let of_entry = FileKind::ALL
            .iter()
            .any(|kind| name.ends_with(kind.suffix()));
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => entry_bytes(&path),
            Ok(meta) if of_entry => meta.blocks().saturating_mul(512),
            _ => 0,
        }
    });
    taken.sum()
}

/// Sets the time of last change of the file at `path` to `seconds` after the epoch.
fn written_at(path: &Path, seconds: u64) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

/// Reads `key` through `front` (its bytes are `bytes`, of the generation `g`) into the read path
/// `stack`, and lets the store go of the entry, its data file last written `seconds` after the
/// epoch: a pass of the evictor's loop first commits its cells (the committer holds the entry
/// until then), the let-go closes it, and a second pass counts it against the budget (`looked` is
/// called before each pass). The entry's data file.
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
    // At most the entry read: one that a pass short of the free floor evicted is not there to let
    // go (what the floor does to the fills beside the read path is asserted by the caller).
    assert!(stack.store().let_go_unused().unwrap() <= 1, "{key} let go");
    looked();
    assert!(stack.pass().is_some());
    data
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

/// Fills the object `cas/l/<sha>` into `cache` by reading it, as the S3 path does.
async fn fill(cache: &LocalCache, sha: &str) -> Result<(), crate::Error> {
    cache.get(&format!("cas/l/{sha}"), None).await.map(drop)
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
/// - the new instance's read path counts closed what the files of the old one's entries take,
///   all of which the old one let go of: the take counted them, so its admission counts them as
///   room the device can give;
/// - the new instance's index holds the old one's objects, the same count and bytes: the take
///   loaded the saved index, and a check of the directory that the cache stops at its first name
///   (its line says 0 objects added, 0 loaded entries checked, stopped) takes none of them out;
/// - every read is answered: the old one's blobs are hits, two blobs of 3 MiB it never had are
///   filled (no fill is refused as `no space` while the cache holds less than its budget), and two
///   large objects are read through the new read path.
///
/// Once the old instance is gone, the new one's next pass takes the evictor lock and counts the
/// entries the old one left; once it lets go of its own, what its store counts closed is what
/// the files of the entries in `packs-v2/` take, within the budget less what the local cache
/// holds. A read path that counted its open entries alone left the entries it let go of
/// uncounted: they filled the file system to its floor, and the fills of the new instance were
/// refused as `no space`.
///
/// The free space of the file system is what the files under the test's directory leave of its
/// 40 MiB, read before each pass and each fill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_hand_over_keeps_the_index_and_the_count_and_answers_every_read() {
    let budget = 24 * MIB;
    let rig = Rig::with("tshand-over", |cache| cache.budget = budget);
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
    old_stack.first_take().await;
    stack::attach(&old, &old_stack, true);
    assert!(old_stack.is_evictor());
    let mut small = Vec::new();
    for n in 0..4 {
        let sha = blob(&rig, 64 * 1024 + n).await;
        looked();
        fill(&old, &sha).await.unwrap();
        small.push(sha);
    }
    let old_front = Front::over("tshand-over-old", &old_stack);
    for ((key, bytes, g), seconds) in large[..20].iter().zip(1..) {
        let read = (key.as_str(), bytes, *g);
        read_and_let_go((&old_front, &old_stack, &looked), read, seconds).await;
    }

    let new = open();
    assert_eq!(new.mode(), Mode::ReadOnly);
    let new_stack = stack::start(node_parts(node, &new, &upstream)).unwrap();
    new_stack.first_take().await;
    stack::attach(&new, &new_stack, true);
    assert!(!new_stack.is_evictor());
    let (path, fd) = old.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    old.hand_writes();
    old.writes_ended().await;
    assert_eq!(new.take_handed(received).unwrap(), Tick::Took);
    assert_eq!(new.mode(), Mode::ReadWrite);
    // The take counts what the old instance let go of, which it still runs beside as the
    // evictor: the files of every entry in `packs-v2/`, none of which it has open.
    within("the take's count", new_stack.served().counted(1)).await;
    assert!(!new_stack.is_evictor());
    let let_go = entry_bytes(&root.join("packs-v2"));
    assert!(let_go > 0);
    assert_eq!(
        new_stack.store().closed_bytes(),
        let_go,
        "counted at the take"
    );
    assert_eq!(new.held(), old.held(), "the old instance's objects");
    assert_eq!(new.held().1, small.len());
    // The take loaded the saved index the old instance wrote at the end of its writes: its
    // entries wait for their check, and the check is due.
    assert!(new.inner.reconcile_due.load(Ordering::SeqCst));
    let unchecked = locked(&new.inner.index).unverified_names().len();
    assert_eq!(unchecked, small.len());
    // A check that the cache stops at its first name, as the next hand-over stops one, adds and
    // checks nothing: the zeros of its line count its work, not the index, which keeps them all.
    let stopped = new.inner.reconcile_while(&|| false);
    let none = Reconciled {
        stopped: true,
        ..Reconciled::default()
    };
    assert_eq!(stopped, none);
    assert_eq!(new.held(), old.held());
    let checked = Reconciled {
        checked: small.len(),
        ..Reconciled::default()
    };
    assert_eq!(new.inner.reconcile(), checked);

    // The old instance runs on, the evictor, until it exits.
    looked();
    assert!(old_stack.pass().is_some());
    for sha in &small {
        looked();
        assert_eq!(fill(&new, sha).await, Ok(()), "a hit of {sha}");
    }
    for n in 0..2 {
        let sha = blob(&rig, usize::try_from(3 * MIB).unwrap() + n).await;
        looked();
        assert_eq!(fill(&new, &sha).await, Ok(()), "a fill of {sha}");
    }
    let new_front = Front::over("tshand-over-new", &new_stack);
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
    let passed = new_stack.pass();
    assert!(passed.is_some(), "evictor {}", new_stack.is_evictor());
    assert!(new_stack.is_evictor());
    assert_eq!(
        new_stack.store().let_go_unused().unwrap(),
        2,
        "its own reads"
    );
    looked();
    assert!(new_stack.pass().is_some());
    assert!(new_stack.store().entries().is_empty());
    let on_disk = entry_bytes(&root.join("packs-v2"));
    assert_eq!(new_stack.store().closed_bytes(), on_disk);
    let share = budget - new.held().0;
    assert!(on_disk <= share, "{on_disk} bytes past {share}");
}
