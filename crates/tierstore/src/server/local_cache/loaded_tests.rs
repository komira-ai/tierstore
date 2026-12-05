//! The first use of an entry loaded from the saved index: an entry whose files are what the index
//! says is a hit, and one whose files are not is dropped then, not at the start.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use super::super::layout::{data_path, meta_path, name_of};
use super::super::saved_index::{self, encode, stage_stamp};
use super::super::testing::{Rig, digest, pattern, until};
use super::super::{LocalCache, Mode, locked};
use super::Checked;
use crate::{Backend, Op};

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
/// check, with no call upstream; and that a HEAD of a loaded entry whose data file is gone drops
/// the entry and is answered by the upstream.
#[tokio::test]
async fn a_head_checks_a_loaded_entry_first() {
    let (rig, again) = kept().await;
    let heads = rig.calls(Op::Head);
    assert_eq!(again.head(KEY).await.unwrap().size, 40);
    assert_eq!(rig.calls(Op::Head), heads);
    assert!(!unverified(&again));

    let (rig, again) = kept().await;
    std::fs::remove_file(rig.file(KEY)).unwrap();
    let heads = rig.calls(Op::Head);
    assert_eq!(again.head(KEY).await.unwrap().size, 40);
    assert_eq!(rig.calls(Op::Head), heads + 1);
    assert_eq!(again.held().1, 0);
}

/// Asserts (T13) that the marks of a check change only the entry that was loaded and not checked:
/// a name the index does not hold, an object of another size or tag, and one checked already are
/// left as they are.
#[tokio::test]
async fn a_check_marks_only_the_entry_that_was_loaded() {
    let (_rig, again) = kept().await;
    let hex = name_of(KEY).hex;
    let mut index = locked(&again.inner.index);
    let tag = index.get(&hex).unwrap().tag.clone();
    index.verify(&"0".repeat(64), (40, &tag, 1));
    index.verify(&hex, (41, &tag, 1));
    index.verify(&hex, (40, "other", 1));
    assert!(index.unverified(&hex));
    let changes = index.stamp();
    index.verify(&hex, (40, &tag, 9));
    assert!(!index.unverified(&hex));
    assert_eq!(index.get(&hex).unwrap().modified, 9);
    assert_eq!(index.stamp(), changes + 1);
    index.verify(&hex, (40, &tag, 10));
    assert_eq!(index.get(&hex).unwrap().modified, 9);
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

/// Asserts that an entry whose manifest says origin `span` (the bytes were cut out of a pack by
/// the release before this one, which this release does not keep) is dropped at its first use with
/// its files, as the scan drops it, and that the use is a miss that gives the upstream's bytes.
#[tokio::test]
async fn a_loaded_entry_whose_manifest_says_span_is_dropped_at_its_first_use() {
    let (rig, _) = kept().await;
    let hex = name_of(KEY).hex;
    let manifest = meta_path(&rig.config.path, &hex);
    let mut said: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    said["origin"] = serde_json::Value::from("span");
    overwrite(&manifest, said.to_string().as_bytes());
    let again = rig.reopen();
    assert!(unverified(&again));
    assert_eq!(again.inner.check_loaded(&hex), Checked::Bad);
    assert_eq!(again.held().1, 0);
    assert!(!rig.has_file(KEY));
    let gets = rig.calls(Op::Get);
    assert_eq!(again.get(KEY, None).await.unwrap(), pattern(40));
    assert!(rig.calls(Op::Get) > gets);
}

/// Asserts that a start whose saved index holds a hundred thousand entries loads them all without
/// a look at any of their files: none of them has a file, and every one is in the index after the
/// open, none removed. A start that checked each entry's files would find none.
#[tokio::test]
async fn a_start_loads_a_large_saved_index_without_reading_its_files() {
    let rig = Rig::new("tscache-loaded-many");
    let root = rig.config.path.clone();
    let entries: Vec<super::super::layout::Whole> = (0..100_000_u64)
        .map(|n| super::super::layout::Whole {
            hex: digest(&n.to_le_bytes()),
            size: 1,
            tag: "t".to_owned(),
            modified: 0,
            used: 0,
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
