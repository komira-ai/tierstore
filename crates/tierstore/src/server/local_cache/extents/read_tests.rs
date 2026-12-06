//! What a cache with entries by extents answers: pins, ordinary reads, eviction, the start-up
//! read and the layout beside `digest-v1`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::hold::Trace;
use super::super::layout::{self, name_of};
use super::super::metrics::read;
use super::super::pack_testing::Pack;
use super::super::pin_set::{Owner, Pinned};
use super::super::testing::{Quirk, Rig, digest, pattern};
use super::super::{Disk, LocalCache, SystemDisk, Tick, locked};
use super::error::RangeError;
use super::files::{data_of, meta_of};
use crate::{Backend, ByteRange, Error, Op};

/// The pack `cas/pack/one` of three blobs (1000, 2000 and 3000 bytes) in the upstream of `rig`.
async fn pack_in(rig: &Rig) -> Pack {
    Pack::put(rig, "cas/pack/one", &[1000, 2000, 3000]).await
}

/// Makes the entry of `pack` in `cache` hold `[from, to)` of it, as a fill of the range leaves it.
async fn fill_of(cache: &LocalCache, pack: &Pack, from: u64, to: u64) {
    let tag = digest(pack.bytes());
    cache
        .put_partial(&pack.key, (pack.bytes(), &tag), &[(from, to)])
        .await;
}

/// [`fill_of`] in the cache of `rig`.
async fn fill(rig: &Rig, pack: &Pack, from: u64, to: u64) {
    fill_of(&rig.cache, pack, from, to).await;
}

/// The data file of the entry of `pack` by extents.
fn data(rig: &Rig, pack: &Pack) -> std::path::PathBuf {
    data_of(&rig.config.path, &name_of(&pack.key).hex)
}

/// Moves the entry of `pack`, which is filled whole, into `obj/`, as the end of its last fill does.
async fn promote(rig: &Rig, pack: &Pack) {
    promote_key(&rig.cache, &pack.key).await;
}

/// Moves the entry of `key`, which is filled whole, into `obj/`.
async fn promote_key(cache: &LocalCache, key: &str) {
    let inner = &cache.inner;
    let name = inner.cacheable(key).expect("the key is kept");
    let (object, serial) = {
        let index = locked(&inner.index);
        let entry = index.partials.get(&name.hex).expect("the entry");
        (entry.object.clone(), entry.serial)
    };
    inner
        .move_whole(&name, (&object, serial), inner.generation())
        .await;
}

/// The owner `tree` of the mount `m`.
fn owner(tree: &str) -> Owner {
    Owner {
        mount: "m".to_owned(),
        tree: tree.to_owned(),
    }
}

/// Pins the object or entry of `pack` for `tree`, as far as `pin_limit` allows.
fn pin(cache: &LocalCache, tree: &str, pack: &Pack) -> Pinned {
    let hex = name_of(&pack.key).hex;
    let mut index = locked(&cache.inner.index);
    let size = index.held_size(&hex);
    let limit = cache.inner.config.pin_limit;
    index.pins.pin(&owner(tree), &hex, size, limit)
}

/// Takes the pins of `tree` away; the blobs it pinned.
fn unpin(cache: &LocalCache, tree: &str) -> usize {
    locked(&cache.inner.index).pins.unpin(&owner(tree))
}

/// Asserts that the pins of the index count an entry's bytes once however many owners pin it: an
/// entry the cache holds nothing of is absent; two owners pin an entry for the bytes it has
/// filled; the pin grows once as the entry fills; one owner letting go leaves the pins of the
/// other; the pin stays on the object when the entry fills whole and moves into `obj/`.
#[tokio::test]
async fn an_entry_is_pinned_once_for_every_owner_and_the_pin_follows_its_bytes() {
    let rig = Rig::new("tsext-pins");
    let pack = pack_in(&rig).await;
    assert_eq!(pin(&rig.cache, "t1", &pack), Pinned::Absent);
    fill(&rig, &pack, 0, 1000).await;
    assert_eq!(pin(&rig.cache, "t1", &pack), Pinned::Yes);
    assert_eq!(pin(&rig.cache, "t2", &pack), Pinned::Yes);
    assert_eq!(rig.cache.pinned_bytes(), 1000);
    fill(&rig, &pack, 1000, 3000).await;
    assert_eq!(rig.cache.pinned_bytes(), 3000);
    assert_eq!(unpin(&rig.cache, "t1"), 1);
    assert_eq!(rig.cache.pinned_bytes(), 3000);
    fill(&rig, &pack, 3000, 6000).await;
    promote(&rig, &pack).await;
    assert!(rig.has_file(&pack.key));
    assert_eq!(rig.cache.pinned_bytes(), 6000);
    assert_eq!(unpin(&rig.cache, "t2"), 1);
    assert_eq!(rig.cache.pinned_bytes(), 0);
}

/// Asserts that a pin that would take the pinned bytes over `pin_limit` is refused for an entry as
/// for an object, and pins nothing.
#[tokio::test]
async fn an_entry_over_the_pin_limit_is_not_pinned() {
    let rig = Rig::with("tsext-pin-limit", |config| config.pin_limit = 500);
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 1000).await;
    assert_eq!(pin(&rig.cache, "t", &pack), Pinned::Refused);
    assert_eq!(rig.cache.pinned_bytes(), 0);
}

/// Asserts that an ordinary ranged read of the pack's key is served from the entry when the range
/// is held, with no call to the upstream and counted as a hit; and that a read of a range it does not
/// hold, or of the whole pack, is a miss that gives the true bytes (never a hole): the pack is filled
/// whole, the entry is removed with its files, and the pin it had stays on the pack.
#[tokio::test]
async fn an_ordinary_read_never_serves_a_hole() {
    let rig = Rig::new("tsext-read");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    assert_eq!(pin(&rig.cache, "t", &pack), Pinned::Yes);
    let gets = rig.calls(Op::Get);
    let held = rig
        .cache
        .get(&pack.key, Some(ByteRange::new(1200, 300)))
        .await
        .unwrap();
    assert_eq!(held, pack.bytes()[1200..1500]);
    assert_eq!(rig.calls(Op::Get), gets);
    assert_eq!(read(&rig.cache.counters().hits), 1);
    assert_eq!(read(&rig.cache.counters().misses), 0);

    let hole = rig
        .cache
        .get(&pack.key, Some(ByteRange::new(0, 100)))
        .await
        .unwrap();
    assert_eq!(hole, pack.bytes()[..100]);
    assert!(rig.has_file(&pack.key));
    assert_eq!(std::fs::read(rig.file(&pack.key)).unwrap(), pack.bytes());
    assert_eq!(rig.cache.extents_held(), (0, 0));
    assert!(!data(&rig, &pack).exists());
    assert!(!meta_of(&rig.config.path, &name_of(&pack.key).hex).exists());
    assert_eq!(rig.cache.pinned_bytes(), 6000);

    let whole = Rig::new("tsext-read-whole");
    let pack = pack_in(&whole).await;
    fill(&whole, &pack, 1000, 3000).await;
    assert_eq!(whole.get(&pack.key).await.unwrap(), pack.bytes());
    assert_eq!(whole.cache.extents_held(), (0, 0));
}

/// Asserts that a range read the entry does not hold, of a pack larger than `whole_limit`, passes
/// through to the upstream and keeps nothing and leaves the entry as it was; that a read past the end
/// is the error of the upstream; and that with `revalidate_after` set an entry is not read at all,
/// since it has no age to check.
#[tokio::test]
async fn reads_the_entry_does_not_serve_go_to_the_upstream() {
    let rig = Rig::with("tsext-read-pass", |config| config.whole_limit = 100);
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    let passed = rig
        .cache
        .get(&pack.key, Some(ByteRange::new(0, 100)))
        .await
        .unwrap();
    assert_eq!(passed, pack.bytes()[..100]);
    assert!(!rig.has_file(&pack.key));
    assert_eq!(rig.cache.extents_held(), (1, 2000));
    assert!(
        rig.cache
            .get(&pack.key, Some(ByteRange::new(7000, 10)))
            .await
            .is_err()
    );

    let aged = Rig::with("tsext-read-aged", |config| {
        config.revalidate_after = Some(Duration::from_secs(3600));
    });
    let pack = pack_in(&aged).await;
    fill(&aged, &pack, 1000, 3000).await;
    let gets = aged.calls(Op::Get);
    let got = aged
        .cache
        .get(&pack.key, Some(ByteRange::new(1200, 300)))
        .await
        .unwrap();
    assert_eq!(got, pack.bytes()[1200..1500]);
    assert!(aged.calls(Op::Get) > gets);
    assert_eq!(read(&aged.cache.counters().hits), 0);
}

/// Asserts that whether an entry by extents serves a range of its pack is the pack key's own
/// setting: with `0s` on another policy's prefix only, a range the entry holds is a hit with no
/// GET upstream, and with `0s` on the pack's policy it is not (the entry has no age to check).
#[tokio::test]
async fn an_entry_serves_a_range_unless_the_pack_key_itself_is_checked() {
    for (checked, prefix) in [(false, "tools/"), (true, "cas/")] {
        let rig = Rig::with(&format!("tsext-read-policy-{checked}"), |config| {
            config.policies.push(("tools/".to_owned(), true));
            config.revalidate_prefixes = vec![(prefix.to_owned(), Duration::ZERO)];
        });
        let pack = pack_in(&rig).await;
        fill(&rig, &pack, 1000, 3000).await;
        let gets = rig.calls(Op::Get);
        let range = Some(ByteRange::new(1200, 300));
        let got = rig.cache.get(&pack.key, range).await.unwrap();
        assert_eq!(got, pack.bytes()[1200..1500], "{prefix}");
        assert_eq!(rig.calls(Op::Get) > gets, checked, "{prefix}");
        let hits = read(&rig.cache.counters().hits);
        assert_eq!(hits, u64::from(!checked), "{prefix}");
    }
}

/// Asserts that an entry whose file was removed from under the cache is dropped by the read that
/// finds it, which is then a miss that gives the true bytes.
#[tokio::test]
async fn a_read_that_finds_the_file_gone_drops_the_entry() {
    let rig = Rig::new("tsext-read-gone");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    std::fs::remove_file(data(&rig, &pack)).unwrap();
    let got = rig
        .cache
        .get(&pack.key, Some(ByteRange::new(1200, 300)))
        .await
        .unwrap();
    assert_eq!(got, pack.bytes()[1200..1500]);
    assert_eq!(rig.cache.extents_held(), (0, 0));
    assert!(rig.has_file(&pack.key));
}

/// Asserts that a read that finds the file of an entry gone does not drop an entry of the same
/// name made since (a new serial), as a fill that made it again between the read of the window
/// and the open does: the read is a miss, and the new entry stays. It fails on a drop by name.
#[tokio::test]
async fn a_read_that_finds_the_file_gone_keeps_an_entry_made_again_meanwhile() {
    let rig = Rig::new("tsext-read-remade");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    std::fs::remove_file(data(&rig, &pack)).unwrap();
    let name = name_of(&pack.key);
    let (inner, hex) = (Arc::clone(&rig.cache.inner), name.hex.clone());
    rig.cache.inner.set_trace(Trace {
        before_lost_drop: Some(Arc::new(move || {
            let mut index = locked(&inner.index);
            let old = index.extent_drop(&hex).expect("the entry");
            index.extent_found(&hex, old.object, old.map);
        })),
        ..Trace::default()
    });
    let range = Some(ByteRange::new(1200, 300));
    let opened = rig
        .cache
        .inner
        .open_kept(&pack.key, &name, range, true)
        .await;
    assert!(opened.unwrap().is_none());
    rig.cache.inner.set_trace(Trace::default());
    assert_eq!(rig.cache.extents_held(), (1, 2000));
}

/// Asserts that a file of the entry that is no regular file (a directory in its place) is not
/// served and the entry is not dropped by the read that finds it (a reason that does not say the
/// file is gone): the read is a miss that gives the true bytes, and the entry stays until the
/// whole pack that the miss fills replaces it.
#[tokio::test]
async fn a_file_that_cannot_be_opened_is_a_miss_that_does_not_drop_the_entry() {
    let rig = Rig::new("tsext-read-bad");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    std::fs::remove_file(data(&rig, &pack)).unwrap();
    std::fs::create_dir(data(&rig, &pack)).unwrap();
    let got = rig
        .cache
        .get(&pack.key, Some(ByteRange::new(1200, 300)))
        .await
        .unwrap();
    assert_eq!(got, pack.bytes()[1200..1500]);
    assert!(rig.has_file(&pack.key));
    assert_eq!(rig.cache.extents_held(), (0, 0));
}

/// Asserts that a delete through the cache removes the entry with its files and its pins: what it
/// kept is of a version that is gone.
#[tokio::test]
async fn a_delete_through_the_cache_removes_the_entry() {
    let rig = Rig::writing("tsext-delete");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    assert_eq!(pin(&rig.cache, "t", &pack), Pinned::Yes);
    rig.cache.delete(&pack.key).await.unwrap();
    assert_eq!(rig.cache.extents_held(), (0, 0));
    assert!(!data(&rig, &pack).exists());
    assert_eq!(rig.cache.pinned_bytes(), 0);
}

/// Asserts that the entries survive a restart: the next cache reads the sidecar and finds the same
/// ranges and bytes without the upstream (a range it holds is a window of the entry, a range read
/// is a hit), and that an entry whose file is not the size its sidecar says (a file cut short) is
/// removed at start and counted.
#[tokio::test]
async fn extents_survive_restart() {
    let rig = Rig::new("tsext-restart");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    fill(&rig, &pack, 4000, 4500).await;
    let gets = rig.calls(Op::Get);
    let again = rig.reopen();
    assert_eq!(again.extents_held(), (1, 2500));
    assert_eq!(again.held(), (2500, 0));
    let name = name_of(&pack.key);
    let window = |from, len| {
        again
            .inner
            .extent_window(&pack.key, &name, Some(ByteRange::new(from, len)))
    };
    assert!(window(4100, 100).is_some());
    assert!(window(3000, 100).is_none());
    let got = again
        .get(&pack.key, Some(ByteRange::new(1200, 300)))
        .await
        .unwrap();
    assert_eq!(got, pack.bytes()[1200..1500]);
    assert_eq!(rig.calls(Op::Get), gets);
    assert_eq!(again.counters().discarded_at_start(), 0);
    drop(again);

    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(data(&rig, &pack))
        .unwrap();
    file.set_len(5999).unwrap();
    let cut = rig.reopen();
    assert_eq!(cut.extents_held(), (0, 0));
    assert!(!data(&rig, &pack).exists());
    assert!(cut.counters().discarded_at_start() >= 1);
}

/// Asserts that the entries of a restart are in the order of use with the objects: the entry
/// written between two objects is evicted between them, not before all of them or after.
#[tokio::test]
async fn a_restart_keeps_the_entries_in_the_order_of_use() {
    let rig = Rig::new("tsext-order");
    rig.put("cas/b/k0", &pattern(100)).await;
    rig.put("cas/b/k1", &pattern(100)).await;
    let pack = pack_in(&rig).await;
    rig.get("cas/b/k0").await.unwrap();
    fill(&rig, &pack, 0, 100).await;
    rig.get("cas/b/k1").await.unwrap();
    let stamp = |key: &str, seconds: u64| {
        let path = if key == "pack" {
            data(&rig, &pack)
        } else {
            rig.file(key)
        };
        SystemDisk.touch(&path, seconds * 1000).unwrap();
    };
    stamp("cas/b/k0", 1000);
    stamp("pack", 2000);
    stamp("cas/b/k1", 3000);
    let again = rig.reopen();
    let order: Vec<(String, u64, bool)> = locked(&again.inner.index).oldest_all();
    let names = [
        name_of("cas/b/k0").hex,
        name_of(&pack.key).hex,
        name_of("cas/b/k1").hex,
    ];
    let got: Vec<&str> = order.iter().map(|(hex, _, _)| hex.as_str()).collect();
    assert_eq!(got, names.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(
        order.iter().map(|o| o.2).collect::<Vec<_>>(),
        [false, true, false]
    );
}

/// Asserts that the eviction pass counts an entry's filled bytes in the cache and removes it in
/// its place in the order of use among the objects: objects and the entry are removed oldest first
/// until the cache is under the low mark, the entry's files go with it, and it is counted as an
/// eviction of entries.
#[tokio::test]
async fn the_eviction_pass_removes_entries_with_the_objects_by_age() {
    let rig = Rig::with("tsext-evict", |config| {
        config.budget = 5000;
        config.high_water = 50;
        config.low_water = 20;
        config.critical = 100;
    });
    rig.disk.set_space(1_000_000, 1_000_000);
    for n in 0..2 {
        rig.put(&format!("cas/b/k{n}"), &pattern(1000)).await;
    }
    let pack = pack_in(&rig).await;
    rig.get("cas/b/k0").await.unwrap();
    fill(&rig, &pack, 1000, 2000).await;
    rig.get("cas/b/k1").await.unwrap();
    // The fill of the last object took the cache over the high mark: the pass that fill runs
    // has removed the two oldest, the object read first and the entry after it.
    assert_eq!(rig.cache.held(), (1000, 1));
    assert!(!rig.has_file("cas/b/k0"));
    assert!(rig.has_file("cas/b/k1"));
    assert_eq!(rig.cache.extents_held(), (0, 0));
    assert!(!data(&rig, &pack).exists());
    assert!(!meta_of(&rig.config.path, &name_of(&pack.key).hex).exists());
    assert_eq!(read(&rig.cache.inner.extents.counters.evictions), 1);
}

/// Asserts that an entry a tree pins is skipped by the eviction pass and counted in `pin_skips`,
/// and an entry that a fill is writing to is skipped too; both are evicted once let go.
#[tokio::test]
async fn a_pinned_entry_or_one_being_filled_is_not_evicted() {
    let rig = Rig::with("tsext-evict-pinned", |config| {
        config.budget = 5000;
        config.high_water = 10;
        config.low_water = 0;
        config.critical = 100;
    });
    rig.disk.set_space(1_000_000, 1_000_000);
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 1000).await;
    assert_eq!(pin(&rig.cache, "t", &pack), Pinned::Yes);
    let pass = rig.cache.evict();
    assert_eq!((pass.evicted, pass.pin_skips), (0, 1));
    assert_eq!(rig.cache.extents_held(), (1, 1000));

    assert_eq!(unpin(&rig.cache, "t"), 1);
    let hex = name_of(&pack.key).hex;
    let object = locked(&rig.cache.inner.index)
        .partials
        .get(&hex)
        .map(|entry| entry.object.clone())
        .unwrap();
    let serial = locked(&rig.cache.inner.index).extent_hold(&hex, &object);
    assert!(serial.is_some());
    assert_eq!(rig.cache.evict().evicted, 0);
    assert!(!rig.cache.inner.evict_partial(&hex));
    let empty = locked(&rig.cache.inner.index).extent_release(&hex, serial.unwrap());
    assert!(!empty);
    assert!(!locked(&rig.cache.inner.index).extent_release(&hex, 9999));
    assert!(!locked(&rig.cache.inner.index).extent_release("0000", 1));
    assert_eq!(rig.cache.evict().evicted, 1);
}

/// Asserts that the bytes of entries count against the critical mark with the objects: the room a
/// fill asks for is refused when it would take the cache past the mark, and granted when it would
/// not.
#[tokio::test]
async fn entries_count_against_the_critical_mark() {
    let rig = Rig::with("tsext-critical", |config| {
        config.budget = 4000;
        config.critical = 50;
    });
    rig.disk.set_space(1_000_000, 1_000_000);
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 1500).await;
    assert!(rig.cache.inner.reserve(600).is_none());
    assert!(rig.cache.inner.reserve(500).is_some());
    assert_eq!(rig.cache.extents_held(), (1, 1500));
}

/// Asserts that a cache that takes the lock after the one that held it reads the entries the holder
/// made, and one that does not hold it reads none; and that the entry of a name that was deleted
/// or replaced while this cache was read-only (the names it noted) is removed with its files rather
/// than read.
#[tokio::test]
async fn a_cache_that_takes_the_lock_reads_the_entries_and_leaves_out_the_forgotten() {
    let rig = Rig::new("tsext-takeover");
    let pack = pack_in(&rig).await;
    let other = Pack::put(&rig, "cas/pack/two", &[500, 500]).await;
    let holder = rig.locked();
    for pack in [&pack, &other] {
        fill_of(&holder, pack, 0, 100).await;
    }
    let waiting = rig.locked();
    assert_eq!(waiting.extents_held(), (0, 0));
    waiting.inner.forget(&other.key);
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    assert_eq!(waiting.extents_held(), (1, 100));
    let window =
        (waiting.inner).extent_window(&pack.key, &name_of(&pack.key), Some(ByteRange::new(0, 100)));
    assert!(window.is_some());
    assert!(!data(&rig, &other).exists());
}

/// Asserts that the directory `extents-v1` is not made until a range is filled, that a release that
/// reads `obj/` alone (the scan `digest-v1` has always had) sees only whole objects of the cache
/// after entries by extents were made, and removes nothing of the entries; and that the entry
/// is where `digest-v1` has none.
#[tokio::test]
async fn digest_v1_holds_only_whole_objects_beside_extents_v1() {
    let rig = Rig::new("tsext-layout");
    let pack = pack_in(&rig).await;
    rig.put("cas/b/k0", &pattern(100)).await;
    rig.get("cas/b/k0").await.unwrap();
    assert!(!rig.config.path.join("extents-v1").exists());
    fill(&rig, &pack, 1000, 3000).await;
    assert!(rig.config.path.join("extents-v1").is_dir());
    let old = layout::scan(&rig.config.path).unwrap();
    assert_eq!(old.discarded, 0);
    let names: Vec<&str> = old.found.iter().map(|f| f.hex.as_str()).collect();
    assert_eq!(names, [name_of("cas/b/k0").hex.as_str()]);
    assert!(data(&rig, &pack).is_file());
    let read_only = layout::read_only_scan(&rig.config.path);
    assert_eq!(read_only.found.len(), 1);
    assert!(!rig.has_file(&pack.key));
    assert!(
        data_of(&rig.config.path, &name_of(&pack.key).hex)
            .starts_with(rig.config.path.join("extents-v1"))
    );
}

/// Asserts that the entries show in `/metricz`: the gauges of entries and filled bytes, the
/// counters of fills and bytes, and the failures by reason, each family with one `# TYPE` line;
/// and that the counters of the fills of the pack API (joins, held, refused flights) and the gauge
/// of fills waiting for a socket are not there.
#[tokio::test]
async fn the_entries_show_in_the_metrics() {
    let rig = Rig::new("tsext-metrics");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 100).await;
    let counters = &rig.cache.inner.extents.counters;
    let _ = counters.fills.fetch_add(1, Ordering::Relaxed);
    let _ = counters.fill_bytes.fetch_add(100, Ordering::Relaxed);
    counters.failed(&RangeError::Changed);
    let text = rig.cache.metrics();
    for line in [
        "# TYPE tierstore_cache_extent_entries gauge\ntierstore_cache_extent_entries 1\n",
        "# TYPE tierstore_cache_extent_bytes gauge\ntierstore_cache_extent_bytes 100\n",
        "tierstore_cache_extent_fills_total 1\n",
        "tierstore_cache_extent_fill_bytes_total 100\n",
        "tierstore_cache_extent_promotions_total 0\n",
        "tierstore_cache_extent_evictions_total 0\n",
        "# TYPE tierstore_cache_extent_fill_failures_total counter\n",
        "tierstore_cache_extent_fill_failures_total{reason=\"changed\"} 1\n",
        "tierstore_cache_extent_fill_failures_total{reason=\"upstream\"} 0\n",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    assert_eq!(
        text.matches("# TYPE tierstore_cache_extent_bytes ").count(),
        1
    );
    for gone in [
        "tierstore_cache_extent_joins_total",
        "tierstore_cache_extent_held_total",
        "tierstore_cache_extent_flights_refused_total",
        "tierstore_cache_fill_socket_waiting",
        "reason=\"mismatch\"",
    ] {
        assert!(!text.contains(gone), "{gone}\n{text}");
    }
}

/// Asserts that the record of use is written back to the file of an entry (the file of the entry
/// by extents, not a name in `obj/`): a ranged read of an entry and then a pass of the eviction
/// set the time of the entry's file to the time of the read, which a restart reads back.
#[tokio::test]
async fn the_use_of_an_entry_is_written_back_to_its_file() {
    let rig = Rig::new("tsext-touch");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    rig.clock.set(777_000);
    rig.cache
        .get(&pack.key, Some(ByteRange::new(1200, 10)))
        .await
        .unwrap();
    let _ = rig.cache.evict();
    let touched = rig.disk.touched.lock().unwrap().clone();
    assert_eq!(touched, [(data(&rig, &pack), 777_000)]);
}

/// Asserts that a cache that takes the lock after more names were forgotten than it remembers
/// removes every entry by extents with the objects it empties, and that a cache that stays
/// within the limit keeps the entries of the names that were not forgotten.
#[tokio::test]
async fn more_forgotten_names_than_the_cache_remembers_remove_the_entries() {
    let rig = Rig::writing("tsext-overflow");
    let pack = pack_in(&rig).await;
    for key in ["cas/b/a", "cas/b/b"] {
        rig.put(key, &pattern(30)).await;
    }
    let holder = rig.locked();
    fill_of(&holder, &pack, 0, 100).await;
    let reader = rig.locked_with(|config| config.forget_limit = 1);
    for key in ["cas/b/a", "cas/b/b"] {
        reader.delete(key).await.unwrap();
    }
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert_eq!(reader.extents_held(), (0, 0));
    assert!(!data(&rig, &pack).exists());
}

/// Asserts that a cache that does not hold the lock reads none of the entries by extents that the
/// directory has (the holder owns them), counts nothing as discarded and removes no file, while
/// the same directory read by a cache that holds the lock gives the entry.
#[tokio::test]
async fn a_cache_without_the_lock_reads_no_entry_by_extents() {
    let rig = Rig::new("tsext-scan-not-writable");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 1000, 3000).await;
    let counters = rig.cache.counters();
    assert_eq!(super::read::scan(&rig.config, counters, &[], true).len(), 1);
    assert!(super::read::scan(&rig.config, counters, &[], false).is_empty());
    assert_eq!(counters.discarded_at_start(), 0);
    assert!(data(&rig, &pack).is_file());
}

/// Asserts that a whole entry that cannot be linked into `obj/` stays where it is, whole, and
/// serves its ranges (the link is refused for want of permission); and that one that meets an
/// object linked at its name meanwhile is taken out with its files, the object kept.
#[tokio::test]
async fn a_whole_entry_that_cannot_move_stays_or_gives_way_to_the_object_there() {
    let rig = Rig::new("tsext-move-link");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 6000).await;
    rig.disk
        .set(Quirk::LinkFails(std::io::ErrorKind::PermissionDenied));
    promote(&rig, &pack).await;
    assert_eq!(rig.cache.extents_held(), (1, 6000));
    assert!(!rig.has_file(&pack.key));
    assert!(data(&rig, &pack).is_file());

    let rig = Rig::new("tsext-existed");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 6000).await;
    rig.disk
        .set(Quirk::LinkFails(std::io::ErrorKind::AlreadyExists));
    promote(&rig, &pack).await;
    assert_eq!(rig.cache.extents_held(), (0, 0));
    assert!(!data(&rig, &pack).exists());
    assert!(!meta_of(&rig.config.path, &name_of(&pack.key).hex).exists());
}

/// Asserts that a whole entry of a key named by its content, whose bytes do not hash to its name,
/// is removed instead of moved: no entry, no object, nothing held.
#[tokio::test]
async fn a_whole_entry_whose_bytes_do_not_hash_to_the_name_of_its_key_is_removed() {
    let rig = Rig::new("tsext-content");
    let wrong = format!("cas/l/{}", digest(b"not the bytes"));
    let bytes = [7u8; 300];
    rig.cache
        .put_partial(&wrong, (&bytes, &digest(&bytes)), &[(0, 300)])
        .await;
    assert_eq!(rig.cache.extents_held(), (1, 300));
    promote_key(&rig.cache, &wrong).await;
    assert_eq!(rig.cache.extents_held(), (0, 0));
    assert_eq!(rig.cache.held(), (0, 0));
    assert!(!rig.has_file(&wrong));
}

/// Asserts that a whole entry that a delete through the cache overtook between the link and the
/// index (the hook runs between them) leaves nothing, in `obj/` or in `extents-v1/`.
#[tokio::test]
async fn a_delete_during_the_move_leaves_no_object() {
    let rig = Rig::new("tsext-move-forget");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 6000).await;
    let inner = Arc::clone(&rig.cache.inner);
    let key = pack.key.clone();
    *locked(&rig.cache.inner.before_insert) = Some(Box::new(move || inner.forget(&key)));
    promote(&rig, &pack).await;
    *locked(&rig.cache.inner.before_insert) = None;
    assert!(!rig.has_file(&pack.key));
    assert_eq!(rig.cache.held(), (0, 0));
    assert_eq!(rig.cache.extents_held(), (0, 0));
}

/// Asserts that a whole entry whose file is gone when the move starts stays as it is: the hash of
/// a file that is not there is no reason to remove or link anything.
#[tokio::test]
async fn a_whole_entry_whose_file_is_gone_is_left_alone() {
    let rig = Rig::new("tsext-move-gone");
    let pack = pack_in(&rig).await;
    fill(&rig, &pack, 0, 6000).await;
    std::fs::remove_file(data(&rig, &pack)).unwrap();
    promote(&rig, &pack).await;
    assert!(!rig.has_file(&pack.key));
    assert_eq!(rig.cache.extents_held(), (1, 6000));
}

/// Asserts the words each way a fill of the cells of an entry can end is counted with, and that
/// an error of the upstream is `upstream` and one of the disk is `io`.
#[test]
fn each_way_a_fill_of_cells_can_end_has_its_words() {
    let words = [
        (RangeError::Upstream, "upstream"),
        (RangeError::Short, "short"),
        (RangeError::NoSpace, "no space"),
        (RangeError::Busy, "busy"),
        (RangeError::ReadOnly, "read-only"),
        (RangeError::Io, "io"),
        (RangeError::Changed, "changed"),
        (RangeError::Aborted, "aborted"),
    ];
    for (error, text) in words {
        assert_eq!(error.to_string(), text);
    }
    assert_eq!(
        RangeError::from(Error::NotFound("k".to_owned())),
        RangeError::Upstream
    );
    assert_eq!(
        RangeError::from(std::io::Error::other("disk")),
        RangeError::Io
    );
}
