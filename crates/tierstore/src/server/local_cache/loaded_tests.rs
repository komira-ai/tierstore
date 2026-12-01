//! The first use of an entry loaded from the saved index: an entry whose files are what the index
//! says is a hit, and one whose files are not is dropped then, not at the start.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use super::super::extents::files::{data_of, meta_of};
use super::super::layout::{data_path, meta_path, name_of};
use super::super::pack_testing::Pack;
use super::super::saved_index::{self, Saved, encode, stage_stamp};
use super::super::testing::{Rig, digest, pattern, until};
use super::super::{LocalCache, Mode, RangeWant, locked};
use super::Checked;
use crate::{Backend, ByteRange, Op};

/// The key of the object the tests keep.
const KEY: &str = "cas/b/one";

/// Waits until the fills of `rig`'s cache have left nothing in `.stage/`, then has the cache write
/// its saved index (its first tick after the start writes it), and gives a cache opened again
/// over the directory, which loads it.
async fn saved_and_reopened(rig: &Rig) -> LocalCache {
    until("the stage is empty", || rig.staged_files() == 0).await;
    rig.cache.tick().unwrap();
    rig.reopen()
}

/// A rig whose cache keeps `KEY` (40 bytes), and a cache opened again that loaded it.
async fn kept() -> (Rig, LocalCache) {
    let rig = Rig::new("tscache-loaded");
    rig.put(KEY, &pattern(40)).await;
    let _ = rig.get(KEY).await.unwrap();
    let again = saved_and_reopened(&rig).await;
    (rig, again)
}

/// Makes `path` writable and writes `bytes` over it.
fn overwrite(path: &Path, bytes: &[u8]) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Whether the cache has `KEY` and has not checked it since it loaded it.
fn unverified(cache: &LocalCache) -> bool {
    locked(&cache.inner.index).unverified(&name_of(KEY).hex)
}

/// Asserts that a start that loads the saved index takes its entries as they are, without a look
/// at their files, and that the first read of a good one is a hit, with no call upstream, after
/// which the entry is checked.
#[tokio::test]
async fn a_loaded_entry_whose_files_are_good_is_a_hit() {
    let (rig, again) = kept().await;
    assert!(unverified(&again));
    let gets = rig.calls(Op::Get);
    assert_eq!(again.get(KEY, None).await.unwrap(), pattern(40));
    assert_eq!(rig.calls(Op::Get), gets);
    assert!(!unverified(&again));
    assert_eq!(again.counters().discarded_at_start(), 0);
}

/// Asserts that a HEAD of a loaded entry whose files are good is answered by the index after the
/// check, with no call upstream; and that the core's look at a loaded object whose data file is
/// gone (`present`) is no, and drops the entry.
#[tokio::test]
async fn a_head_and_the_cores_look_check_a_loaded_entry_first() {
    let (rig, again) = kept().await;
    let heads = rig.calls(Op::Head);
    assert_eq!(again.head(KEY).await.unwrap().size, 40);
    assert_eq!(rig.calls(Op::Head), heads);
    assert!(!unverified(&again));

    let (rig, again) = kept().await;
    std::fs::remove_file(rig.file(KEY)).unwrap();
    assert!(!again.inner.present(&name_of(KEY)).await);
    assert_eq!(again.held().1, 0);
}

/// Asserts (T13) that the marks of a check change only the entry that was loaded and not checked:
/// a name the index does not hold, an object of another size or tag, one checked already, and an
/// entry by extents of another serial are left as they are.
#[tokio::test]
async fn a_check_marks_only_the_entry_that_was_loaded() {
    use super::super::extents::map::ExtentMap;
    use super::super::layout::Origin;
    let (_rig, again) = kept().await;
    let hex = name_of(KEY).hex;
    let mut index = locked(&again.inner.index);
    let tag = index.get(&hex).unwrap().tag.clone();
    index.verify(&"0".repeat(64), (40, &tag, 1, Origin::Object));
    index.verify(&hex, (41, &tag, 1, Origin::Object));
    index.verify(&hex, (40, "other", 1, Origin::Object));
    assert!(index.unverified(&hex));
    let changes = index.stamp();
    index.verify(&hex, (40, &tag, 9, Origin::Span));
    assert!(!index.unverified(&hex));
    assert_eq!(index.get(&hex).unwrap().modified, 9);
    assert_eq!(index.stamp(), changes + 1);
    index.verify(&hex, (40, &tag, 10, Origin::Object));
    assert_eq!(index.get(&hex).unwrap().modified, 9);
    let map = ExtentMap::from_pairs(&[[0, 1]], 2).unwrap();
    index.extent_verified(&"1".repeat(64), 1, map);
    assert_eq!(index.partials.len(), 0);
}

/// Asserts (T13) that an entry whose data file was cut short after the index was written is not
/// dropped at the start (it is in the index, its files on the disk) and is dropped at its first
/// read, which is a miss that gives the upstream's bytes and fills the object again; the short
/// bytes are never served. Catches a start that checks every file, and a first read that trusts
/// the loaded entry.
#[tokio::test]
async fn a_corrupt_entry_is_dropped_on_its_first_read_not_at_start() {
    let rig = Rig::new("tscache-loaded-short");
    rig.put(KEY, &pattern(40)).await;
    let _ = rig.get(KEY).await.unwrap();
    until("the stage is empty", || rig.staged_files() == 0).await;
    rig.cache.tick().unwrap();
    overwrite(&rig.file(KEY), &pattern(40)[..17]);
    let again = rig.reopen();
    assert!(unverified(&again));
    assert_eq!(again.held(), (40, 1));
    assert_eq!(std::fs::metadata(rig.file(KEY)).unwrap().len(), 17);
    let gets = rig.calls(Op::Get);
    assert_eq!(again.get(KEY, None).await.unwrap(), pattern(40));
    assert!(rig.calls(Op::Get) > gets);
    assert!(!unverified(&again));
    assert_eq!(std::fs::read(rig.file(KEY)).unwrap(), pattern(40));
}

/// Asserts (T13) that an entry whose manifest says another tag (the object was put again since the
/// index was written) is answered by the upstream at its first HEAD and dropped, and that one whose
/// manifest is gone is a miss too; neither is a hit.
#[tokio::test]
async fn an_entry_whose_manifest_is_another_version_or_gone_is_dropped_at_its_first_head() {
    let (rig, _) = kept().await;
    let hex = name_of(KEY).hex;
    let text = std::fs::read(meta_path(&rig.config.path, &hex)).unwrap();
    let other = String::from_utf8(text)
        .unwrap()
        .replace("\"tag\":\"", "\"tag\":\"other-");
    overwrite(&meta_path(&rig.config.path, &hex), other.as_bytes());
    let again = rig.reopen();
    let heads = rig.calls(Op::Head);
    let meta = again.head(KEY).await.unwrap();
    assert_eq!(rig.calls(Op::Head), heads + 1);
    assert_eq!(meta.size, 40);
    assert_eq!(again.held().1, 0);
    assert!(!rig.has_file(KEY));

    let (rig, _) = kept().await;
    std::fs::remove_file(meta_path(&rig.config.path, &name_of(KEY).hex)).unwrap();
    let again = rig.reopen();
    let gets = rig.calls(Op::Get);
    assert_eq!(again.get(KEY, None).await.unwrap(), pattern(40));
    assert!(rig.calls(Op::Get) > gets);
}

/// Asserts (T13) that a read-only cache that loaded an entry whose data file is gone answers a
/// read from the upstream and drops nothing: the entry stays, and nothing in the directory is
/// removed. Also that the check of a name with no loaded entry is nothing.
#[tokio::test]
async fn a_read_only_cache_drops_nothing_at_a_first_use() {
    let (rig, again) = kept().await;
    drop(again);
    let holder = rig.locked();
    std::fs::remove_file(rig.file(KEY)).unwrap();
    let reader = rig.locked();
    assert_eq!(reader.mode(), Mode::ReadOnly);
    assert!(unverified(&reader));
    assert_eq!(reader.get(KEY, None).await.unwrap(), pattern(40));
    assert!(unverified(&reader));
    assert!(meta_path(&rig.config.path, &name_of(KEY).hex).exists());
    assert_eq!(
        reader.inner.check_loaded("0".repeat(64).as_str()),
        Checked::Nothing
    );
    drop(holder);
}

/// Asserts that a loaded object whose data file is gone is not given as a span, and is not present
/// for the core's fill: both check it first and drop it.
#[tokio::test]
async fn a_loaded_object_whose_file_is_gone_is_no_span() {
    let rig = Rig::new("tscache-loaded-span");
    let pack = Pack::put(&rig, "cas/pack/one", &[1000, 2000]).await;
    let _ = rig.get(&pack.key).await.unwrap();
    let again = saved_and_reopened(&rig).await;
    assert!(again.holds_span(&pack.key, 0, 1000));
    std::fs::remove_file(rig.file(&pack.key)).unwrap();
    assert_eq!(again.span_of(&pack.key, 0, 1000), None);
    assert_eq!(again.held().1, 0);
    assert!(!again.holds_span(&pack.key, 0, 1000));
    assert!(!again.holds_span(&pack.key, 0, 0));
    assert!(!again.holds_span("other/key", 0, 1));
}

/// Asserts (T13) that an entry by extents loaded from the saved index serves only the ranges its
/// manifest says: an entry made again with fewer ranges after the index was written (its file a
/// hole where the index says bytes) is believed by the tree store's look (`holds_span`), but a span
/// of the lost range is none and a read of it gives the upstream's bytes, never the hole; a span
/// of a range the manifest has is the entry's file. Catches a first use that trusts the loaded
/// ranges.
#[tokio::test]
async fn a_loaded_entry_by_extents_serves_only_what_its_manifest_says() {
    let rig = Rig::new("tscache-loaded-extents");
    let pack = Pack::put(&rig, "cas/pack/two", &[1000, 2000, 3000]).await;
    fill(&rig.cache, &pack, 0, 3000).await;
    rig.cache.tick().unwrap();
    let hex = name_of(&pack.key).hex;
    let root = rig.config.path.clone();
    let text = std::fs::read(meta_of(&root, &hex)).unwrap();
    let fewer = String::from_utf8(text)
        .unwrap()
        .replace("[[0,3000]]", "[[0,1000]]");
    std::fs::write(meta_of(&root, &hex), fewer).unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(data_of(&root, &hex))
        .unwrap();
    file.set_len(0).unwrap();
    file.set_len(6000).unwrap();
    drop(file);
    let again = rig.reopen();
    assert!(again.holds_span(&pack.key, 1500, 500));
    assert!(again.span_of(&pack.key, 1500, 500).is_none());
    assert!(!again.holds_span(&pack.key, 1500, 500));
    let span = again.span_of(&pack.key, 0, 1000).unwrap();
    assert_eq!(span.path, data_of(&root, &hex));
    let range = again
        .get(&pack.key, Some(ByteRange::new(1500, 500)))
        .await
        .unwrap();
    assert_eq!(&range[..], &pack.bytes()[1500..2000]);
}

/// Asserts (T13) that an entry by extents loaded from the saved index whose manifest is gone, or
/// says another tag, is dropped at its first use, with its files, and the range is filled again;
/// and that a fill of a loaded entry takes the manifest's ranges first.
#[tokio::test]
async fn a_loaded_entry_by_extents_with_a_bad_manifest_is_dropped() {
    let rig = Rig::new("tscache-loaded-extents-bad");
    let pack = Pack::put(&rig, "cas/pack/three", &[1000, 2000]).await;
    fill(&rig.cache, &pack, 0, 1000).await;
    rig.cache.tick().unwrap();
    let hex = name_of(&pack.key).hex;
    let root = rig.config.path.clone();
    let text = std::fs::read(meta_of(&root, &hex)).unwrap();
    let other = String::from_utf8(text)
        .unwrap()
        .replace("\"tag\":\"", "\"tag\":\"other-");
    std::fs::write(meta_of(&root, &hex), other).unwrap();
    let again = rig.reopen();
    assert_eq!(again.inner.check_loaded(&hex), Checked::Bad);
    assert!(!data_of(&root, &hex).exists());
    assert_eq!(again.extents_held(), (0, 0));

    let rig = Rig::new("tscache-loaded-extents-fill");
    let pack = Pack::put(&rig, "cas/pack/four", &[1000, 2000]).await;
    fill(&rig.cache, &pack, 0, 1000).await;
    rig.cache.tick().unwrap();
    let again = rig.reopen();
    fill(&again, &pack, 1000, 3000).await;
    assert_eq!(again.extents_held(), (0, 0));
    assert_eq!(std::fs::read(rig.file(&pack.key)).unwrap(), pack.bytes());
}

/// Asserts (T13) that a cache that lost the lock of its directory gives no span of a loaded entry by
/// extents whose manifest says another tag, and drops nothing: the files are the new holder's.
#[tokio::test]
async fn a_cache_that_lost_its_lock_gives_no_span_of_a_bad_loaded_entry() {
    let rig = Rig::new("tscache-loaded-extents-lost");
    let pack = Pack::put(&rig, "cas/pack/five", &[1000, 2000]).await;
    fill(&rig.cache, &pack, 0, 1000).await;
    rig.cache.tick().unwrap();
    let holder = rig.locked();
    assert_eq!(holder.mode(), Mode::ReadWrite);
    let hex = name_of(&pack.key).hex;
    let root = rig.config.path.clone();
    let text = std::fs::read(meta_of(&root, &hex)).unwrap();
    let other = String::from_utf8(text)
        .unwrap()
        .replace("\"tag\":\"", "\"tag\":\"other-");
    std::fs::write(meta_of(&root, &hex), other).unwrap();
    std::fs::remove_file(root.join(".lock")).unwrap();
    let other = rig.locked();
    assert_eq!(holder.tick().unwrap(), super::super::Tick::Lost);
    assert_eq!(holder.span_of(&pack.key, 0, 500), None);
    assert!(data_of(&root, &hex).exists());
    drop(other);
}

/// Asserts that a start whose saved index holds a hundred thousand entries loads them all without
/// a look at any of their files: none of them has a file, and every one is in the index after the
/// open, none removed. A start that checked each entry's files would find none.
#[tokio::test]
async fn a_start_loads_a_large_saved_index_without_reading_its_files() {
    let rig = Rig::new("tscache-loaded-many");
    let root = rig.config.path.clone();
    let entries: Vec<Saved> = (0..100_000_u64)
        .map(|n| {
            Saved::Whole(super::super::layout::Whole {
                hex: digest(&n.to_le_bytes()),
                size: 1,
                tag: "t".to_owned(),
                modified: 0,
                origin: super::super::layout::Origin::Object,
                used: 0,
            })
        })
        .collect();
    let text = encode(stage_stamp(&root), &entries).unwrap();
    saved_index::write(&root, "test", &text, &|| true).unwrap();
    let again = rig.reopen();
    assert_eq!(again.held(), (100_000, 100_000));
    assert_eq!(again.counters().discarded_at_start(), 0);
    assert!(!data_path(&root, &digest(&0_u64.to_le_bytes())).exists());
    assert!(
        again
            .inner
            .reconcile_due
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

/// Fills `[from, to)` of `pack` through `cache`, under the digest of its true bytes.
async fn fill(cache: &LocalCache, pack: &Pack, from: u64, to: u64) {
    let bytes = &pack.bytes()[from as usize..to as usize];
    let sha = digest(bytes);
    let want = RangeWant {
        pack: &pack.key,
        known: None,
        offset: from,
        len: to - from,
        sha256: &sha,
    };
    cache.fill_range(&want).await.unwrap();
}
