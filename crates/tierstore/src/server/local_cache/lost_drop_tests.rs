//! The drop of an entry whose file a read finds gone or short: only while the name is still the
//! file the read found (or still none), so that an object a fill put on the name again between the
//! read of the size and the open is kept. The fill is played by the test at the trace point before
//! the drop: a fresh file renamed over the name, and its entry put in the index.

use std::sync::Arc;

use super::hold::Trace;
use super::layout::name_of;
use super::locked;
use super::testing::{Rig, pattern};
use crate::Op;

/// The size of the object a fill put on the name again.
const FRESH: usize = 500;

/// A cache that holds `key`, a thousand bytes read once through it.
async fn kept(name: &str, key: &str) -> Rig {
    let rig = Rig::new(name);
    rig.put(key, &pattern(1000)).await;
    assert_eq!(rig.get(key).await.unwrap().len(), 1000);
    assert_eq!(rig.cache.held(), (1000, 1));
    rig
}

/// Has the trace point before the drop put a fresh object of [`FRESH`] bytes on the name of
/// `key`: a new file renamed over the name (a new inode) and its entry in the index, as a fill
/// that published it does.
fn refill_before_the_drop(rig: &Rig, key: &str) {
    let path = rig.file(key);
    let fresh = rig.config.path.join("fresh");
    let inner = Arc::clone(&rig.cache.inner);
    let hex = name_of(key).hex;
    rig.cache.inner.set_trace(Trace {
        before_lost_drop: Some(Arc::new(move || {
            std::fs::write(&fresh, pattern(FRESH)).unwrap();
            std::fs::rename(&fresh, &path).unwrap();
            let meta = (FRESH as u64, "fresh".to_owned(), 0);
            locked(&inner.index).insert(&hex, meta, None);
        })),
        ..Trace::default()
    });
}

/// Asserts that the object a fill put again is still in the cache, its file and its entry, and
/// that the next read is a hit of its bytes that asks the upstream nothing.
async fn fresh_is_kept(rig: &Rig, key: &str) {
    rig.cache.inner.set_trace(Trace::default());
    assert_eq!(rig.cache.held(), (FRESH as u64, 1));
    assert_eq!(std::fs::read(rig.file(key)).unwrap(), pattern(FRESH));
    let gets = rig.calls(Op::Get);
    assert_eq!(rig.get(key).await.unwrap(), pattern(FRESH));
    assert_eq!(rig.calls(Op::Get), gets);
}

// Catches: a read that finds the file of an entry gone dropping whatever the name holds by then,
// the object a fill put again among it.
#[tokio::test]
async fn a_read_that_finds_its_file_gone_keeps_the_object_filled_again_meanwhile() {
    let key = "cas/b/gone";
    let rig = kept("tscache-lost-gone", key).await;
    std::fs::remove_file(rig.file(key)).unwrap();
    refill_before_the_drop(&rig, key);
    let opened = rig
        .cache
        .inner
        .open_kept(key, &name_of(key), None, true)
        .await;
    assert!(opened.unwrap().is_none());
    fresh_is_kept(&rig, key).await;
}

// Catches: a read that finds the file of an entry short dropping the file a fill renamed over the
// name since, which is another file than the short one it opened.
#[tokio::test]
async fn a_read_that_finds_its_file_short_keeps_the_object_filled_again_meanwhile() {
    let key = "cas/b/short";
    let rig = kept("tscache-lost-short", key).await;
    let path = rig.file(key);
    let short = rig.config.path.join("short");
    std::fs::write(&short, pattern(10)).unwrap();
    std::fs::rename(&short, &path).unwrap();
    refill_before_the_drop(&rig, key);
    let opened = rig
        .cache
        .inner
        .open_kept(key, &name_of(key), None, true)
        .await;
    assert!(opened.unwrap().is_none());
    fresh_is_kept(&rig, key).await;
}

// Catches: a read that finds the file of an entry short and keeps the entry when nothing was put
// on the name since: the short file is dropped, and the next read is a miss that fills it whole.
#[tokio::test]
async fn a_read_that_finds_its_file_short_drops_it_when_nothing_was_filled_since() {
    let key = "cas/b/cut";
    let rig = kept("tscache-lost-cut", key).await;
    let path = rig.file(key);
    let short = rig.config.path.join("short");
    std::fs::write(&short, pattern(10)).unwrap();
    std::fs::rename(&short, &path).unwrap();
    let opened = rig
        .cache
        .inner
        .open_kept(key, &name_of(key), None, true)
        .await;
    assert!(opened.unwrap().is_none());
    assert_eq!(rig.cache.held(), (0, 0));
    assert!(!rig.has_file(key));
    assert_eq!(rig.get(key).await.unwrap(), pattern(1000));
    assert_eq!(rig.cache.held(), (1000, 1));
}

// Catches: the check of a request of the core (`present`) dropping the object a fill put again
// after it read the size of the entry whose file was gone.
#[tokio::test]
async fn the_check_of_a_request_keeps_the_object_filled_again_meanwhile() {
    let key = "cas/b/asked";
    let rig = kept("tscache-lost-present", key).await;
    std::fs::remove_file(rig.file(key)).unwrap();
    refill_before_the_drop(&rig, key);
    assert!(!rig.cache.inner.present(&name_of(key)).await);
    fresh_is_kept(&rig, key).await;
    // Then the same check finds the object whole.
    assert!(rig.cache.inner.present(&name_of(key)).await);
}

// Catches: the check of a request keeping an entry whose file is short when nothing was put on
// the name since, which would answer for bytes the cache does not have.
#[tokio::test]
async fn the_check_of_a_request_drops_a_short_file_when_nothing_was_filled_since() {
    let key = "cas/b/asked-short";
    let rig = kept("tscache-lost-present-short", key).await;
    let path = rig.file(key);
    let short = rig.config.path.join("short");
    std::fs::write(&short, pattern(10)).unwrap();
    std::fs::rename(&short, &path).unwrap();
    assert!(!rig.cache.inner.present(&name_of(key)).await);
    assert_eq!(rig.cache.held(), (0, 0));
    assert!(!rig.has_file(key));
}
