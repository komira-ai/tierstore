//! The pins of the cache: what eviction does with a pinned object, the limit, what still removes
//! a pinned object, that the pins are in memory only (no file is written, an earlier release's
//! file is not read, the next holder of the lock starts with none), and the answers a cache that
//! is not the holder gives. Time is the rig's clock, moved by hand.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use super::hold::Trace;
use super::layout;
use super::metrics::read;
use super::pin_set::PinSet;
use super::testing::{Rig, digest, pattern};
use super::{Mode, PinAnswer, PinError, Tick, locked};
use crate::{Backend as _, Error};

const MOUNT: &str = "boot-1";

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

/// A pins file as an earlier release wrote it, naming `blobs` for one tree of [`MOUNT`].
fn earlier_file(blobs: &[String]) -> Vec<u8> {
    serde_json::json!({"trees": [{"mount": MOUNT, "tree": "t", "blobs": blobs}]})
        .to_string()
        .into_bytes()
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
    let _ = rig.cache.pin(MOUNT, "tree-a", &one(&blobs[0])).unwrap();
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

    assert_eq!(rig.cache.unpin(MOUNT, "tree-a"), Ok(1));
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
    let first = rig.cache.pin(MOUNT, "tree-a", &one(&blobs[0])).unwrap();
    assert_eq!(
        first,
        PinAnswer {
            pinned: 1,
            refused: 0,
            absent: 0
        }
    );
    let second = rig.cache.pin(MOUNT, "tree-b", &one(&blobs[1])).unwrap();
    assert_eq!(
        second,
        PinAnswer {
            pinned: 0,
            refused: 1,
            absent: 0
        }
    );
    // A blob a tree pins already is shared with another tree at no cost.
    let shared = rig.cache.pin(MOUNT, "tree-b", &one(&blobs[0])).unwrap();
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
    let answer = rig.cache.pin(MOUNT, "t", &both).unwrap();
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
    assert_eq!(rig.cache.pin(MOUNT, "t", &blobs).unwrap().pinned, 1);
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
    assert_eq!(rig.cache.unpin(MOUNT, "t"), Ok(0));
}

/// Asserts that a revalidation that finds an ordinary object gone removes its pinned entry and its
/// pins, that a pinned blob named by its hash is never revalidated (it stays served and pinned
/// after it is deleted upstream), that a write-through delete removes a pinned entry and its pins,
/// and that the blob read again is not pinned.
#[tokio::test]
async fn a_revalidation_and_a_write_through_delete_remove_a_pinned_entry() {
    let rig = Rig::with("tscache-pin-remove", |config| {
        config.write_through = true;
        config.revalidate_after = Some(Duration::from_millis(1000));
    });
    let blobs = filled(&rig, 2, 100).await;
    let key = |n: usize| format!("cas/l/{}", blobs[n]);
    rig.put("cas/b/obj", &pattern(50)).await;
    assert_eq!(rig.get("cas/b/obj").await.unwrap().len(), 50);
    let ordinary = layout::name_of("cas/b/obj").hex;
    let mut pinned = blobs.clone();
    pinned.push(ordinary.clone());
    assert_eq!(rig.cache.pin(MOUNT, "t", &pinned).unwrap().pinned, 3);
    assert_eq!(rig.cache.pinned_bytes(), 250);

    rig.tamper.delete("cas/b/obj").await.unwrap();
    rig.tamper.delete(&key(0)).await.unwrap();
    rig.clock.advance(1001);
    assert!(matches!(
        rig.get("cas/b/obj").await,
        Err(Error::NotFound(_))
    ));
    assert!(!rig.has_file("cas/b/obj"));
    assert_eq!(rig.get(&key(0)).await.unwrap().len(), 100);
    assert!(has(&rig, &blobs[0]));
    assert_eq!(rig.cache.pinned_bytes(), 200);
    assert_eq!(rig.cache.delete(&key(0)).await, Ok(()));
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
            let _ = cache.pin(MOUNT, "late", &one(&target)).unwrap();
        })),
        ..Trace::default()
    });
    let _ = filled_from(&rig, 3..4, 250).await;
    assert!(has(&rig, &blobs[0]));
    assert!(!has(&rig, &blobs[1]));
    assert_eq!(read(&rig.cache.counters().pin_skips), 1);
    assert_eq!(rig.cache.held(), (750, 3));
}

/// Asserts that a start of a mount that defers the eviction after the pass chose an object, but
/// before the pass removed it, keeps it: the object stays, counted as skipped, and the pass takes
/// nothing after it. Catches a pass already running that takes one more object once the start
/// has deferred.
#[tokio::test]
async fn a_deferral_taken_while_the_pass_removes_the_object_keeps_it() {
    let rig = small("tscache-defer-race", 1000);
    let blobs = filled(&rig, 3, 250).await;
    let (cache, deferred) = (rig.cache.clone(), Arc::new(std::sync::Mutex::new(None)));
    let taken = Arc::clone(&deferred);
    rig.cache.inner.set_trace(Trace {
        between_delete_steps: Some(Arc::new(move || {
            let _ = locked(&taken).get_or_insert_with(|| cache.defer_eviction());
        })),
        ..Trace::default()
    });
    let _ = filled_from(&rig, 3..4, 250).await;
    assert!(locked(&deferred).is_some());
    assert!(has(&rig, &blobs[0]) && has(&rig, &blobs[1]));
    assert_eq!(read(&rig.cache.counters().pin_skips), 1);
    assert_eq!(rig.cache.held(), (1000, 4));
}

/// Asserts that trees share a blob and that `unpin` and `pins_live` take away exactly what they
/// name: a second tree's pin stays when the first is unpinned, and `pins_live` drops the trees
/// that are not listed and the pins of another mount.
#[tokio::test]
async fn unpin_and_pins_live_take_away_what_they_name() {
    let rig = small("tscache-pin-live", 1000);
    let blobs = filled(&rig, 3, 100).await;
    let _ = rig.cache.pin(MOUNT, "a", &blobs[..2]).unwrap();
    let _ = rig.cache.pin(MOUNT, "b", &blobs[1..]).unwrap();
    let _ = rig.cache.pin("boot-0", "a", &blobs[..1]).unwrap();
    assert_eq!(rig.cache.pinned_bytes(), 300);
    // The first blob is still pinned by the other mount's tree.
    assert_eq!(rig.cache.unpin(MOUNT, "a"), Ok(2));
    assert_eq!(rig.cache.pinned_bytes(), 300);
    assert_eq!(rig.cache.unpin(MOUNT, "a"), Ok(0));
    let live = vec!["b".to_owned(), "gone".to_owned()];
    assert_eq!(rig.cache.pins_live(MOUNT, &live), Ok(1));
    assert_eq!(rig.cache.pinned_bytes(), 200);
    assert_eq!(rig.cache.pins_live(MOUNT, &[]), Ok(1));
    assert_eq!(rig.cache.pinned_bytes(), 0);
}

/// Asserts the refusals: a name that is not a digest pins nothing of the request, and a cache that
/// does not hold the lock answers every operation with `ReadOnly`.
#[tokio::test]
async fn a_bad_digest_pins_nothing_and_a_read_only_cache_refuses() {
    let rig = small("tscache-pin-refuse", 1000);
    let blobs = filled(&rig, 1, 100).await;
    let bad = vec![blobs[0].clone(), "ABC".to_owned()];
    let error = rig.cache.pin(MOUNT, "t", &bad).unwrap_err();
    assert_eq!(error, PinError::NotADigest("ABC".to_owned()));
    assert_eq!(
        error.to_string(),
        "\"ABC\" is not the lower-case hex of a SHA-256"
    );
    assert_eq!(rig.cache.pinned_bytes(), 0);

    let holder = rig.locked();
    let waiting = rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    assert_eq!(waiting.pin(MOUNT, "t", &blobs), Err(PinError::ReadOnly));
    assert_eq!(waiting.unpin(MOUNT, "t"), Err(PinError::ReadOnly));
    assert_eq!(waiting.pins_live(MOUNT, &[]), Err(PinError::ReadOnly));
    assert_eq!(waiting.pinned_bytes(), 0);
    assert_eq!(holder.pin(MOUNT, "t", &blobs).unwrap().pinned, 1);
}

/// Asserts that the scan of a directory reads `obj/` and `.stage/` only: a release that has no
/// pins starts over a cache directory that has a pins file an earlier release left (also one it
/// cannot parse, and one with keys it does not know), finds the same objects, discards nothing for
/// it and leaves the file to the take of the lock.
#[tokio::test]
async fn a_release_without_pins_starts_on_a_cache_with_a_pins_file() {
    let rig = small("tscache-pin-old-release", 1000);
    let blobs = filled(&rig, 2, 100).await;
    let root = &rig.config.path;
    for text in [
        earlier_file(&blobs),
        b"not json".to_vec(),
        br#"{"trees":[],"future":1}"#.to_vec(),
    ] {
        std::fs::write(root.join("pins"), &text).unwrap();
        let scanned = layout::scan(root, &crate::ContentAddressed::default()).unwrap();
        assert_eq!((scanned.found.len(), scanned.discarded), (2, 0));
        assert_eq!(layout::read_only_scan(root).found.len(), 2);
        assert_eq!(layout::clear_stage(root).unwrap(), 0);
        assert_eq!(std::fs::read(root.join("pins")).unwrap(), text);
    }
}

/// Asserts that the pins are in memory only: a cache that holds the lock, with pins held, writes
/// no file of pins at a tick, at a tick a second or more later, at the step of a hand-over's
/// `ready` or when its loop ends (the cache giving up the lock); and that a pinned blob survives
/// the pass a fill past the high water mark runs while its tree pins it, and goes at the next
/// pass once the tree is unpinned. Catches a cache that still saves its pins to `<cache>/pins`.
#[tokio::test]
async fn no_pins_file_is_written_and_a_pinned_blob_goes_only_after_its_tree_ends() {
    let rig = small("tscache-pin-no-file", 1000);
    // Filled through the cache that holds the lock, in order, so that its index has them oldest
    // first (a scan at its open would order files of the same time by name).
    let cache = rig.locked();
    let body = |n: u8| {
        let mut body = pattern(250);
        body[0] = n;
        body
    };
    let mut blobs = Vec::new();
    for n in 0..3 {
        let bytes = body(n);
        let key = format!("cas/l/{}", digest(&bytes));
        rig.put(&key, &bytes).await;
        assert_eq!(cache.get(&key, None).await.unwrap().len(), 250);
        blobs.push(digest(&bytes));
    }
    let root = rig.config.path.clone();
    let no_file = || {
        assert!(!root.join("pins").exists());
        assert!(!root.join("pins.new").exists());
    };
    assert_eq!(cache.tick().unwrap(), Tick::Held);
    assert_eq!(cache.pin(MOUNT, "a", &one(&blobs[0])).unwrap().pinned, 1);
    assert_eq!(cache.tick().unwrap(), Tick::Held);
    no_file();
    rig.clock.advance(1000);
    assert_eq!(cache.tick().unwrap(), Tick::Held);
    no_file();

    // A fill past the high water mark: the pass takes the oldest unpinned blob, not the pinned one.
    let third = body(3);
    rig.put(&format!("cas/l/{}", digest(&third)), &third).await;
    assert_eq!(
        cache
            .get(&format!("cas/l/{}", digest(&third)), None)
            .await
            .unwrap()
            .len(),
        250
    );
    assert!(has(&rig, &blobs[0]));
    assert!(!has(&rig, &blobs[1]));
    assert_eq!(cache.pinned_bytes(), 250);

    assert_eq!(cache.unpin(MOUNT, "a"), Ok(1));
    let fourth = body(4);
    rig.put(&format!("cas/l/{}", digest(&fourth)), &fourth)
        .await;
    assert_eq!(
        cache
            .get(&format!("cas/l/{}", digest(&fourth)), None)
            .await
            .unwrap()
            .len(),
        250
    );
    assert!(!has(&rig, &blobs[0]));
    assert_eq!(cache.pin(MOUNT, "b", &one(&blobs[2])).unwrap().pinned, 1);

    cache.hand_writes();
    no_file();
    let halt = Arc::new(Notify::new());
    halt.notify_one();
    cache.hold(Duration::from_secs(1), halt).await;
    no_file();
}

/// Asserts that the next holder of the lock does not have the pins of the one before it: they
/// ended with their holder, and the next process's clients pin again what they hold. The holder
/// pins two blobs and gives up the lock; the next takes it with no pin, and writes no file.
#[tokio::test]
async fn the_next_holder_of_the_lock_starts_with_no_pins() {
    let rig = small("tscache-pin-handover", 1000);
    let blobs = filled(&rig, 2, 100).await;
    let first = rig.locked();
    let second = rig.locked();
    assert_eq!(second.mode(), Mode::ReadOnly);
    assert_eq!(first.pin(MOUNT, "a", &blobs).unwrap().pinned, 2);
    let halt = Arc::new(Notify::new());
    halt.notify_one();
    first.hold(Duration::from_secs(1), halt).await;
    drop(first);

    assert_eq!(second.tick().unwrap(), Tick::Took);
    assert_eq!(second.pinned_bytes(), 0);
    assert_eq!(second.unpin(MOUNT, "a"), Ok(0));
    assert!(!rig.config.path.join("pins").exists());
}

/// Asserts that a cache that loses the lock and takes it again in the same process keeps the pins
/// it held, in memory, with no file between: the pinned bytes are the same after the take, and
/// the pinned blob survives the next pass. Catches pins kept only by a file read at the take.
#[tokio::test]
async fn the_pins_stay_in_memory_when_the_lock_is_lost_and_taken_again() {
    let rig = small("tscache-pin-retake", 1000);
    let blobs = filled(&rig, 3, 250).await;
    let cache = rig.locked();
    assert_eq!(cache.pin(MOUNT, "a", &one(&blobs[0])).unwrap().pinned, 1);
    std::fs::remove_file(rig.config.path.join(".lock")).unwrap();
    assert_eq!(cache.tick().unwrap(), Tick::Lost);
    assert_eq!(cache.mode(), Mode::ReadOnly);
    assert_eq!(cache.tick().unwrap(), Tick::Took);
    assert_eq!(cache.mode(), Mode::ReadWrite);
    assert_eq!(cache.pinned_bytes(), 250);
    assert!(!rig.config.path.join("pins").exists());
    assert_eq!(cache.unpin(MOUNT, "a"), Ok(1));
}

/// Asserts that a pins file an earlier release left (one that names held blobs, one that does
/// not parse) is not read, by a cache that opens with the lock or by one that takes it later, and
/// is removed by either: the cache starts with no pins, and a later release rolled back over the
/// directory finds no stale file. A directory where the file was is left and the cache starts.
#[tokio::test]
async fn a_pins_file_an_earlier_release_left_is_not_read_and_is_removed() {
    let rig = small("tscache-pin-earlier-file", 1000);
    let blobs = filled(&rig, 2, 100).await;
    let file = rig.config.path.join("pins");
    for text in [earlier_file(&blobs), b"{".to_vec()] {
        std::fs::write(&file, &text).unwrap();
        std::fs::write(rig.config.path.join("pins.new"), &text).unwrap();
        assert_eq!(rig.locked().pinned_bytes(), 0);
        assert!(!file.exists());
        assert!(!rig.config.path.join("pins.new").exists());
    }

    std::fs::write(&file, earlier_file(&blobs)).unwrap();
    let holder = rig.locked();
    std::fs::write(&file, earlier_file(&blobs)).unwrap();
    let waiting = rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    assert!(file.exists());
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    assert_eq!(waiting.pinned_bytes(), 0);
    assert!(!file.exists());

    std::fs::create_dir(&file).unwrap();
    drop(waiting);
    let started = rig.locked();
    assert_eq!(started.mode(), Mode::ReadWrite);
    assert_eq!(started.pinned_bytes(), 0);
    assert!(file.is_dir());
}

/// Asserts that a blob a fill for a tree kept (`fill_blob`, under `_tiering/fill/<sha256>`) is
/// pinned by the SHA-256 of its bytes, which is the name a tree's manifest gives it: a pin by that
/// name is answered as pinned and not as absent, and the blob survives the pass that would have
/// taken it. A name that is neither a blob nor an object stays absent.
#[tokio::test]
async fn a_blob_a_fill_kept_is_pinned_by_the_sha256_of_its_bytes() {
    use super::pack_testing::Pack;
    let rig = small("tscache-pin-blob", 1000);
    let pack = Pack::put(&rig, "packs/pins", &[250, 250, 250]).await;
    for i in 0..3 {
        rig.cache.fill_blob(&pack.blob(i)).await.unwrap();
    }
    let (first, missing) = (pack.blobs[0].0.clone(), digest(b"held by nobody"));
    let answer = rig
        .cache
        .pin(MOUNT, "tree-a", &[first.clone(), missing])
        .unwrap();
    assert_eq!(
        answer,
        PinAnswer {
            pinned: 1,
            refused: 0,
            absent: 1
        }
    );
    assert_eq!(rig.cache.pinned_bytes(), 250);
    // A fill past the high water mark runs the pass, which takes the oldest blob it may: not the
    // pinned one.
    let _ = filled_from(&rig, 0..1, 250).await;
    assert!(super::blob_path(&rig.config.path, &first).exists());
    assert!(!super::blob_path(&rig.config.path, &pack.blobs[1].0).exists());
    assert_eq!(rig.cache.unpin(MOUNT, "tree-a"), Ok(1));
}

/// Asserts that a second tree that pins the blobs a first tree pins is pinned for them, not
/// refused, and the gauge of the edges counts both: three blobs, two trees, 6 edges; when the first
/// tree unpins, the blobs stay pinned by the second and the gauge reads 3; the edges are far under
/// their bound, which the gauge of the limit shows, and nothing is refused.
#[tokio::test]
async fn a_second_tree_pins_the_blobs_of_the_first_and_keeps_them_when_the_first_unpins() {
    let rig = small("tpins-edges", 1000);
    let blobs = filled(&rig, 3, 10).await;
    let all = PinAnswer {
        pinned: 3,
        refused: 0,
        absent: 0,
    };
    assert_eq!(rig.cache.pin(MOUNT, "t1", &blobs).unwrap(), all);
    assert_eq!(rig.cache.pin(MOUNT, "t2", &blobs).unwrap(), all);
    let text = rig.cache.metrics();
    assert!(text.contains("tierstore_cache_pin_edges 6\n"));
    assert!(text.contains("tierstore_cache_pin_edges_limit 4194304\n"));
    assert!(text.contains("tierstore_cache_pin_edges_refused_total 0\n"));

    assert_eq!(rig.cache.unpin(MOUNT, "t1"), Ok(3));
    assert!(
        rig.cache
            .metrics()
            .contains("tierstore_cache_pin_edges 3\n")
    );
    assert_eq!(rig.cache.pin(MOUNT, "t2", &blobs).unwrap(), all);
}

/// Asserts what a caller sees of the bound of the edges, lowered to 2: a tree that pins three
/// blobs has two pinned and one answered refused, as a pin past `pin_limit` is, and the refused
/// blob is still in the cache; asked again, the two held are pinned again and the third refused
/// again; the gauges say 2 edges, the limit 2 and 2 refusals; a tree that unpins frees its room, and
/// another tree takes the third blob.
#[tokio::test]
async fn a_pin_of_a_new_edge_past_the_bound_is_answered_refused_and_counted() {
    let rig = small("tpins-edge-bound", 1000);
    let blobs = filled(&rig, 3, 10).await;
    locked(&rig.cache.inner.index).pins = PinSet::with_max_edges(2);
    let answer = |pinned, refused| PinAnswer {
        pinned,
        refused,
        absent: 0,
    };
    assert_eq!(rig.cache.pin(MOUNT, "t1", &blobs).unwrap(), answer(2, 1));
    assert!(has(&rig, &blobs[2]));
    assert_eq!(rig.cache.pinned_bytes(), 20);
    assert_eq!(rig.cache.pin(MOUNT, "t1", &blobs).unwrap(), answer(2, 1));
    let text = rig.cache.metrics();
    assert!(text.contains("tierstore_cache_pin_edges 2\n"), "{text}");
    assert!(
        text.contains("tierstore_cache_pin_edges_limit 2\n"),
        "{text}"
    );
    assert!(
        text.contains("tierstore_cache_pin_edges_refused_total 2\n"),
        "{text}"
    );

    assert_eq!(rig.cache.unpin(MOUNT, "t1"), Ok(2));
    assert_eq!(
        rig.cache.pin(MOUNT, "t2", &blobs[2..]).unwrap(),
        answer(1, 0)
    );
    assert!(
        rig.cache
            .metrics()
            .contains("tierstore_cache_pin_edges 1\n")
    );
}
