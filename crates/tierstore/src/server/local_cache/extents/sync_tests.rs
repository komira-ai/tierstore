//! The order of a range's fill: its bytes are made durable (`fdatasync`, the disk's `sync_data`)
//! before the range is recorded, in memory or in the sidecar, so that a write the drive did not
//! take is a failed fill and never a range recorded over bytes that are not there; and a new
//! entry made over the files of an old one never leaves the old sidecar over a file of zeros.

use std::os::unix::fs::FileExt as _;

use super::super::layout::name_of;
use super::super::pack_testing::Pack;
use super::super::testing::{Quirk, Rig};
use super::RangeError;
use super::files::{self, ExtentSidecar, meta_of};
use super::fill_tests::{data, fill, pack_in};
use super::front::make_data;
use crate::Op;

/// Asserts that a fill whose sync fails (a writeback error the drive reported) records nothing:
/// the fill fails as `io`, the cache holds no range of the pack and the directory no sidecar of
/// it, a restart finds no entry, and a fill of the same range once the drive takes writes again
/// keeps it, read from the upstream again.
#[tokio::test]
async fn a_range_whose_sync_fails_is_not_recorded() {
    let rig = Rig::new("tsext-sync-fails");
    let pack = pack_in(&rig).await;
    rig.disk.set(Quirk::SyncFails);
    assert_eq!(fill(&rig, &pack, 1000, 3000).await, Err(RangeError::Io));
    assert_eq!(rig.disk.synced(), 1);
    assert_eq!(rig.cache.span_of(&pack.key, 1000, 2000), None);
    assert_eq!(rig.cache.extents_held(), (0, 0));
    let hex = name_of(&pack.key).hex;
    assert!(!meta_of(&rig.config.path, &hex).exists());
    assert_eq!(rig.reopen().span_of(&pack.key, 1000, 2000), None);
    assert_eq!(
        rig.cache.inner.extents.counters.failures("io"),
        1,
        "counted as a fill that failed on the disk"
    );
    rig.disk.set(Quirk::None);
    let gets = rig.calls(Op::Get);
    fill(&rig, &pack, 1000, 3000).await.unwrap();
    assert!(rig.calls(Op::Get) > gets);
    assert!(rig.cache.span_of(&pack.key, 1000, 2000).is_some());
    let mut bytes = vec![0; 2000];
    let file = std::fs::File::open(data(&rig, &pack)).unwrap();
    file.read_exact_at(&mut bytes, 1000).unwrap();
    assert_eq!(bytes, pack.bytes()[1000..3000]);
}

/// Asserts that a fill of parts whose sync fails records none of them, though every part hashed
/// to its digest as it passed.
#[tokio::test]
async fn parts_whose_sync_fails_are_not_recorded() {
    let rig = Rig::new("tsext-sync-parts");
    let pack = pack_in(&rig).await;
    rig.disk.set(Quirk::SyncFails);
    let parts: Vec<(u64, u64, String)> = pack
        .blobs
        .iter()
        .take(2)
        .map(|(sha, offset, size)| (*offset, *size, sha.clone()))
        .collect();
    let parts: Vec<super::RangePart<'_>> = parts
        .iter()
        .map(|(offset, len, sha256)| super::RangePart {
            offset: *offset,
            len: *len,
            sha256,
        })
        .collect();
    let want = super::PartsWant {
        pack: &pack.key,
        known: None,
        parts: &parts,
    };
    assert_eq!(rig.cache.fill_parts(&want).await, Err(RangeError::Io));
    assert_eq!(rig.cache.extents_held(), (0, 0));
}

/// Asserts that a range is synced once, after its bytes are written and before it is recorded:
/// a fill that keeps a range syncs the pack's file, and a request for a range the cache holds
/// syncs nothing.
#[tokio::test]
async fn a_range_is_synced_once_before_it_is_recorded() {
    let rig = Rig::new("tsext-sync-once");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 1000).await.unwrap();
    assert_eq!(rig.disk.synced(), 1);
    fill(&rig, &pack, 0, 1000).await.unwrap();
    assert_eq!(rig.disk.synced(), 1);
}

/// The sidecar of `hex` that says the whole of `pack` is filled, written by hand.
fn whole_sidecar(rig: &Rig, pack: &Pack, hex: &str) {
    let sidecar = ExtentSidecar {
        key: pack.key.clone(),
        size: 6000,
        tag: "\"old\"".to_owned(),
        modified: 0,
        extents: vec![[0, 6000]],
    };
    let path = meta_of(&rig.config.path, hex);
    std::fs::write(path, serde_json::to_vec(&sidecar).unwrap()).unwrap();
}

/// Asserts that the data file of a new entry, made over the files an old entry of the name left
/// (the index did not know them), leaves no sidecar that says its ranges are filled: the file
/// is a file of zeros of the object's size once it is made, and a restart that came before the
/// new entry's first range was recorded would otherwise serve those zeros as the old ranges.
#[tokio::test]
async fn a_new_data_file_takes_the_old_sidecar_away() {
    let rig = Rig::new("tsext-make-data");
    let pack = pack_in(&rig).await;
    let hex = name_of(&pack.key).hex;
    files::make(&rig.config.path, &hex).unwrap();
    std::fs::write(data(&rig, &pack), pack.bytes()).unwrap();
    whole_sidecar(&rig, &pack, &hex);
    assert!(files::found_at(&rig.config.path, &hex).is_some());
    make_data(&rig.config.path, &hex, 6000).unwrap();
    assert!(
        std::fs::read(data(&rig, &pack))
            .unwrap()
            .iter()
            .all(|b| *b == 0)
    );
    assert_eq!(files::found_at(&rig.config.path, &hex), None);
}

/// Asserts that the data file of a new entry is not made where the old sidecar cannot be taken
/// away (a directory of its name): the make fails, and no file of zeros is left under the old
/// sidecar's name.
#[tokio::test]
async fn a_sidecar_that_stays_makes_no_data_file() {
    let rig = Rig::new("tsext-make-data-stays");
    let pack = pack_in(&rig).await;
    let hex = name_of(&pack.key).hex;
    files::make(&rig.config.path, &hex).unwrap();
    std::fs::create_dir(meta_of(&rig.config.path, &hex)).unwrap();
    assert!(make_data(&rig.config.path, &hex, 6000).is_err());
    assert!(!data(&rig, &pack).exists());
}
