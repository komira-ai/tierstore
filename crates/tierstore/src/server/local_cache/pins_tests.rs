//! The pins of the cache: what eviction does with a pinned object, the limit, what still removes
//! a pinned object, what a put does to the pins of the object it replaces, the answers a cache that
//! is not the holder of the lock gives, and that a pins file of an earlier release is neither read
//! nor written. The pins are the created trees' (`Inner::pin` under the mount of the tree store).
//! Time is the rig's clock, moved by hand.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use tokio::sync::Notify;

use super::hold::Trace;
use super::layout;
use super::metrics::read;
use super::pin_set::{Owner, TREE_MOUNT};
use super::pins::PinError;
use super::testing::{Rig, digest, pattern, wait_until};
use super::{LocalCache, Mode, PinAnswer, Tick, locked};
use crate::{Backend as _, Error, PutClaim};

/// Pins the blobs `blobs` for `tree`, as the tree store does.
fn pin(cache: &LocalCache, tree: &str, blobs: &[String]) -> Result<PinAnswer, PinError> {
    cache.inner.pin(TREE_MOUNT, tree, blobs)
}

/// Takes away every pin of `tree`; gives the number of blobs it pinned.
fn unpin(cache: &LocalCache, tree: &str) -> usize {
    let owner = Owner {
        mount: TREE_MOUNT.to_owned(),
        tree: tree.to_owned(),
    };
    locked(&cache.inner.index).pins.unpin(&owner)
}

/// The digests (names of `cas/l/` keys) of the objects `from` to `to` of `size` bytes, put in the
/// upstream and read through the cache in order, so that the first is the least recently used.
/// A fill that takes the cache past its high water mark runs a pass.
async fn filled_from(rig: &Rig, range: std::ops::Range<usize>, size: usize) -> Vec<String> {
    let mut digests = Vec::new();
    for n in range {
        let mut body = pattern(size);
        body[0] = n as u8;
        let hex = digest(&body);
        let key = format!("cas/l/{hex}");
        rig.put(&key, &body).await;
        assert_eq!(rig.get(&key).await.unwrap().len(), size);
        digests.push(hex);
    }
    digests
}

async fn filled(rig: &Rig, count: usize, size: usize) -> Vec<String> {
    filled_from(rig, 0..count, size).await
}

/// A cache of a thousand bytes whose pass runs above 900 and evicts down to 750, and that may pin `limit`.
fn small(name: &str, limit: u64) -> Rig {
    let rig = Rig::with(name, |config| {
        config.budget = 1000;
        config.high_water = 90;
        config.low_water = 75;
        config.critical = 100;
        config.free_floor = 0;
        config.pin_limit = limit;
    });
    rig.disk.set_space(1000, 1000);
    rig
}

fn has(rig: &Rig, hex: &str) -> bool {
    rig.has_file(&format!("cas/l/{hex}"))
}

fn one(hex: &str) -> Vec<String> {
    vec![hex.to_owned()]
}

/// Asserts that an entry a tree pins survives the pass that a fill past the high water mark runs
/// (the pass that would have taken it, the oldest), the next oldest going in its place; that it is
/// counted in `pin_skips` and not in `pinned_skips`; that it stays charged to the budget; and that
/// once the tree is unpinned the next pass takes it.
#[tokio::test]
async fn a_pinned_entry_survives_an_eviction_pass_over_budget() {
    let rig = small("tscache-pin-survive", 1000);
    let mut blobs = filled(&rig, 3, 250).await;
    let _ = pin(&rig.cache, "tree-a", &one(&blobs[0])).unwrap();
    blobs.extend(filled_from(&rig, 3..4, 250).await);
    assert!(has(&rig, &blobs[0]));
    assert!(!has(&rig, &blobs[1]));
    assert!(has(&rig, &blobs[2]) && has(&rig, &blobs[3]));
    // Still charged to the budget.
    assert_eq!(rig.cache.held(), (750, 3));
    let counters = rig.cache.counters();
    assert_eq!(read(&counters.pin_skips), 1);
    assert_eq!(read(&counters.pinned_skips), 0);
    let text = rig.cache.metrics();
    assert!(text.contains("tierstore_cache_pin_skips_total 1\n"));
    assert!(text.contains("tierstore_cache_pinned_skips_total 0\n"));
    assert_eq!(rig.cache.pinned_bytes(), 250);

    assert_eq!(unpin(&rig.cache, "tree-a"), 1);
    assert_eq!(rig.cache.pinned_bytes(), 0);
    let _ = filled_from(&rig, 4..5, 250).await;
    assert!(!has(&rig, &blobs[0]));
    assert_eq!(read(&rig.cache.counters().pin_skips), 1);
    assert_eq!(rig.cache.evict(), super::evict::Pass::default());
}

/// Asserts that a pin that would take the pinned bytes past `pin_limit` is answered as refused,
/// that the refused blob is counted as used (the pass that follows takes the unpinned one that
/// is older, not it: without the touch it is the second oldest and goes), and that the pinned
/// bytes are the one blob's.
#[tokio::test]
async fn a_pin_past_pin_limit_is_refused_and_the_blob_is_kept_by_recency() {
    let rig = small("tscache-pin-limit", 300);
    let blobs = filled(&rig, 3, 250).await;
    let first = pin(&rig.cache, "tree-a", &one(&blobs[0])).unwrap();
    assert_eq!(
        first,
        PinAnswer {
            pinned: 1,
            refused: 0,
            absent: 0
        }
    );
    let second = pin(&rig.cache, "tree-b", &one(&blobs[1])).unwrap();
    assert_eq!(
        second,
        PinAnswer {
            pinned: 0,
            refused: 1,
            absent: 0
        }
    );
    // A blob a tree pins already is shared with another tree at no cost.
    let shared = pin(&rig.cache, "tree-b", &one(&blobs[0])).unwrap();
    assert_eq!(
        shared,
        PinAnswer {
            pinned: 1,
            refused: 0,
            absent: 0
        }
    );
    assert_eq!(rig.cache.pinned_bytes(), 250);

    let _ = filled_from(&rig, 3..4, 250).await;
    assert!(has(&rig, &blobs[0]) && has(&rig, &blobs[1]));
    assert!(!has(&rig, &blobs[2]));
}

/// Asserts that a limit of zero refuses every pin and that a blob the cache does not hold is
/// answered as absent and not pinned.
#[tokio::test]
async fn a_zero_limit_refuses_and_a_blob_the_cache_lacks_is_absent() {
    let rig = small("tscache-pin-zero", 0);
    let blobs = filled(&rig, 1, 100).await;
    let missing = digest(b"never read");
    let both = vec![blobs[0].clone(), missing];
    let answer = pin(&rig.cache, "t", &both).unwrap();
    assert_eq!(
        answer,
        PinAnswer {
            pinned: 0,
            refused: 1,
            absent: 1
        }
    );
    assert_eq!(rig.cache.pinned_bytes(), 0);
}

/// Asserts that a scrub that finds bad bytes removes a pinned entry and its pins.
#[tokio::test]
async fn a_scrub_removes_a_pinned_entry_with_bad_bytes() {
    let rig = small("tscache-pin-scrub", 1000);
    let blobs = filled(&rig, 1, 100).await;
    assert_eq!(pin(&rig.cache, "t", &blobs).unwrap().pinned, 1);
    let path = rig.file(&format!("cas/l/{}", blobs[0]));
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 0xff;
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
    std::fs::write(&path, bytes).unwrap();

    let mut state = super::Scrubber::new(1 << 20);
    assert_eq!(rig.cache.scrub_once(&mut state).dropped, 1);
    assert!(!has(&rig, &blobs[0]));
    assert_eq!(rig.cache.held(), (0, 0));
    assert_eq!(rig.cache.pinned_bytes(), 0);
    assert_eq!(unpin(&rig.cache, "t"), 0);
}

/// Asserts that a revalidation that finds the object gone, and a write-through delete, remove a
/// pinned entry and its pins, and that the blob read again is not pinned.
#[tokio::test]
async fn a_revalidation_and_a_write_through_delete_remove_a_pinned_entry() {
    let rig = Rig::with("tscache-pin-remove", |config| {
        config.write_through = true;
        config.revalidate_after = Some(Duration::from_millis(1000));
    });
    let blobs = filled(&rig, 2, 100).await;
    let key = |n: usize| format!("cas/l/{}", blobs[n]);
    assert_eq!(pin(&rig.cache, "t", &blobs).unwrap().pinned, 2);
    assert_eq!(rig.cache.pinned_bytes(), 200);

    rig.tamper.delete(&key(0)).await.unwrap();
    rig.clock.advance(1001);
    assert!(matches!(rig.get(&key(0)).await, Err(Error::NotFound(_))));
    assert!(!has(&rig, &blobs[0]));
    assert_eq!(rig.cache.pinned_bytes(), 100);

    assert_eq!(rig.cache.delete(&key(1)).await, Ok(()));
    assert!(!has(&rig, &blobs[1]));
    assert_eq!(rig.cache.pinned_bytes(), 0);
    rig.put(&key(1), &{
        let mut body = pattern(100);
        body[0] = 1;
        body
    })
    .await;
    assert_eq!(rig.get(&key(1)).await.unwrap().len(), 100);
    assert_eq!(rig.cache.pinned_bytes(), 0);
}

/// Asserts that a pin made after the pass chose the object but before it removed it holds: the
/// object stays, with its files, and is counted as skipped for the pin.
#[tokio::test]
async fn a_pin_made_while_the_pass_removes_the_object_holds() {
    let rig = small("tscache-pin-race", 1000);
    let blobs = filled(&rig, 3, 250).await;
    let cache = rig.cache.clone();
    let target = blobs[0].clone();
    rig.cache.inner.set_trace(Trace {
        between_delete_steps: Some(Arc::new(move || {
            let _ = pin(&cache, "late", &one(&target)).unwrap();
        })),
        ..Trace::default()
    });
    let _ = filled_from(&rig, 3..4, 250).await;
    assert!(has(&rig, &blobs[0]));
    assert!(!has(&rig, &blobs[1]));
    assert_eq!(read(&rig.cache.counters().pin_skips), 1);
    assert_eq!(rig.cache.held(), (750, 3));
}

/// Asserts the refusals: a name that is not a digest pins nothing of the request, and a cache that
/// does not hold the lock answers `ReadOnly` and keeps no pin.
#[tokio::test]
async fn a_bad_digest_pins_nothing_and_a_read_only_cache_refuses() {
    let rig = small("tscache-pin-refuse", 1000);
    let blobs = filled(&rig, 1, 100).await;
    let bad = vec![blobs[0].clone(), "ABC".to_owned()];
    let error = pin(&rig.cache, "t", &bad).unwrap_err();
    assert_eq!(error, PinError::NotADigest("ABC".to_owned()));
    assert_eq!(
        error.to_string(),
        "\"ABC\" is not the lower-case hex of a SHA-256"
    );
    assert_eq!(rig.cache.pinned_bytes(), 0);

    let holder = rig.locked();
    let waiting = rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    let refused = pin(&waiting, "t", &blobs).unwrap_err();
    assert_eq!(refused, PinError::ReadOnly);
    assert_eq!(
        refused.to_string(),
        "this cache does not hold the lock of its directory"
    );
    assert_eq!(waiting.pinned_bytes(), 0);
    assert_eq!(pin(&holder, "t", &blobs).unwrap().pinned, 1);
}

/// Asserts that a put that replaces an object a tree pins keeps the pin on the object that takes
/// its place: the pinned bytes follow the new object's size, and the tree still owns the pin.
#[tokio::test]
async fn a_plain_put_over_a_pinned_object_keeps_the_pin() {
    let key = "cas/b/pinned";
    let rig = Rig::with("tscache-pin-put", |config| {
        config.write_through = true;
        config.pin_limit = 1 << 20;
    });
    rig.put(key, b"old").await;
    assert_eq!(rig.get(key).await.unwrap(), "old");
    let hex = layout::name_of(key).hex;
    let answer = pin(&rig.cache, "tree-a", std::slice::from_ref(&hex)).unwrap();
    assert_eq!((answer.pinned, answer.absent), (1, 0));
    assert_eq!(rig.cache.pinned_bytes(), 3);

    let body = stream::once(async { Ok(Bytes::from_static(b"newer!!")) }).boxed();
    let claim = PutClaim::default();
    let put = rig
        .cache
        .put_stream_replacing(key, Some(7), body, &claim)
        .await;
    assert!(put.is_ok(), "{put:?}");
    wait_until("the copy replaced the entry", || rig.cache.held() == (7, 1)).await;
    assert_eq!(rig.cache.pinned_bytes(), 7);
    assert_eq!(unpin(&rig.cache, "tree-a"), 1);
    assert_eq!(rig.cache.pinned_bytes(), 0);
}

/// Asserts that a pins file an earlier release left in the directory (a valid one, one that is not
/// JSON and one with keys that release does not know) is not read and not written: the scan finds
/// the same objects and discards nothing for it, no cache that opens over it has a pin from it, and
/// the file is where it was, byte for byte, after a tick and after the loop that holds the lock
/// ends; and that with no such file the pins of the trees make none.
#[tokio::test]
async fn a_pins_file_of_an_earlier_release_is_ignored_and_left_in_place() {
    let rig = small("tscache-pin-old-release", 1000);
    let blobs = filled(&rig, 2, 100).await;
    let root = rig.config.path.clone();
    let written = serde_json::json!({"trees": [{
        "mount": "boot-1", "tree": "t", "blobs": blobs,
    }]})
    .to_string()
    .into_bytes();
    let halted = || {
        let halt = Arc::new(Notify::new());
        halt.notify_one();
        halt
    };
    for text in [
        written,
        b"not json".to_vec(),
        br#"{"trees":[],"future":1}"#.to_vec(),
    ] {
        std::fs::write(root.join("pins"), &text).unwrap();
        let scanned = layout::scan(&root).unwrap();
        assert_eq!((scanned.found.len(), scanned.discarded), (2, 0));
        assert_eq!(layout::read_only_scan(&root).found.len(), 2);
        assert_eq!(layout::clear_stage(&root).unwrap(), 0);

        assert_eq!(rig.reopen().pinned_bytes(), 0);
        let holder = rig.locked();
        assert_eq!(holder.pinned_bytes(), 0);
        assert_eq!(pin(&holder, "u", &blobs).unwrap().pinned, 2);
        assert_eq!(holder.tick().unwrap(), Tick::Held);
        holder.hold(Duration::from_secs(1), halted()).await;
        drop(holder);
        assert_eq!(std::fs::read(root.join("pins")).unwrap(), text);
        assert!(!root.join("pins.new").exists());
        assert_eq!(rig.locked().pinned_bytes(), 0);
    }

    std::fs::remove_file(root.join("pins")).unwrap();
    let holder = rig.locked();
    assert_eq!(pin(&holder, "u", &blobs).unwrap().pinned, 2);
    assert_eq!(holder.tick().unwrap(), Tick::Held);
    holder.hold(Duration::from_secs(1), halted()).await;
    assert!(!root.join("pins").exists());
    assert!(!root.join("pins.new").exists());
}
