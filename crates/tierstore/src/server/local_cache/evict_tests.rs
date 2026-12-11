//! The eviction pass: what it removes, in what order, and why.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use super::LocalCache;
use super::evict::{Pass, joined};
use super::layout::name_of;
use super::metrics::{Evicted, read};
use super::testing::{Quirk, Rig, pattern, until};
use super::{Disk, SystemDisk, locked};
use crate::Backend;

/// A cache of a thousand bytes with the marks at 90, 50 and 100 percent and the free-space
/// floor at `floor` percent, on a file system that reports itself empty, in which `count`
/// objects of `size` bytes named `cas/b/k0`, `cas/b/k1` and so on were read in that order.
async fn filled(name: &str, floor: u8, count: usize, size: usize) -> Rig {
    let rig = Rig::with(name, |config| {
        config.budget = 1000;
        config.high_water = 90;
        config.low_water = 50;
        config.critical = 100;
        config.free_floor = floor;
    });
    rig.disk.set_space(1000, 1000);
    for n in 0..count {
        let key = format!("cas/b/k{n}");
        rig.put(&key, &pattern(size)).await;
        assert_eq!(rig.get(&key).await.unwrap().len(), size);
    }
    rig
}

/// The names of the objects in the order of their use, the oldest first.
fn order(cache: &LocalCache) -> Vec<String> {
    let index = locked(&cache.inner.index);
    index
        .oldest_first()
        .into_iter()
        .map(|(hex, _)| hex)
        .collect()
}

/// Asserts that a fill that takes the cache past its high water mark evicts, down to the low
/// water mark, the objects used longest ago first, and that an object read again counts as
/// used: `k0` was read again before `k9` was filled, so `k1` to `k5` go and `k0` stays. A
/// defect that evicted in the order of the fills would take `k0`.
#[tokio::test]
async fn a_fill_past_high_water_evicts_the_oldest_down_to_low_water() {
    let rig = filled("tscache-evict-budget", 0, 9, 100).await;
    assert_eq!(rig.cache.held(), (900, 9));
    assert_eq!(rig.cache.evict(), Pass::default());
    let _ = rig.get("cas/b/k0").await.unwrap();

    rig.put("cas/b/k9", &pattern(100)).await;
    let _ = rig.get("cas/b/k9").await.unwrap();
    assert_eq!(rig.cache.held(), (500, 5));
    for gone in 1..=5 {
        assert!(!rig.has_file(&format!("cas/b/k{gone}")), "k{gone}");
    }
    for kept in [0, 6, 7, 8, 9] {
        assert!(rig.has_file(&format!("cas/b/k{kept}")), "k{kept}");
    }
    let counters = rig.cache.counters();
    assert_eq!(counters.evictions(Evicted::Budget), 5);
    assert_eq!(counters.evictions(Evicted::Floor), 0);
}

/// Asserts that a free-space floor evicts when the cache is under its budget, by what brings the
/// free space back to the floor (the free space is injected), and counts it as the floor's.
#[tokio::test]
async fn a_free_space_floor_evicts_below_the_budget() {
    let rig = filled("tscache-evict-floor", 10, 4, 40).await;
    // A hundred and fifty free of a thousand is over the floor of a hundred: nothing to do.
    rig.disk.set_space(1000, 150);
    assert_eq!(rig.cache.evict(), Pass::default());
    // Fifty free: fifty bytes are due, and two objects of forty are the least that frees them.
    rig.disk.set_space(1000, 50);
    let pass = rig.cache.evict();
    assert_eq!(
        pass,
        Pass {
            evicted: 2,
            freed: 80,
            pinned: 0,
            pin_skips: 0
        }
    );
    assert_eq!(rig.cache.held(), (80, 2));
    let counters = rig.cache.counters();
    assert_eq!(counters.evictions(Evicted::Floor), 2);
    assert_eq!(counters.evictions(Evicted::Budget), 0);
}

/// Asserts that a fill refused for the free-space floor alone has the next pass free its room past
/// the floor, so that the fill asked for again is kept. With a floor of a hundred and a hundred
/// bytes free (the floor exactly, as another writer of the file system leaves it), a pass frees
/// nothing; an object of forty asked for is served and not kept; the pass after it frees forty
/// bytes, counted as the floor's; with those bytes free (the fake file system is told), the object
/// is kept; and the pass after that, with nothing refused since, frees nothing. A pass that frees
/// only back to the floor frees nothing here, and every fill is refused for as long as the other
/// writer keeps the file system at its floor.
#[tokio::test]
async fn a_fill_refused_for_the_floor_has_the_next_pass_free_its_room() {
    let rig = filled("tscache-evict-floor-room", 10, 4, 40).await;
    rig.put("cas/b/wanted", &pattern(40)).await;
    rig.disk.set_space(1000, 100);
    assert_eq!(rig.cache.evict(), Pass::default());
    assert_eq!(rig.get("cas/b/wanted").await.unwrap(), pattern(40));
    assert!(!rig.has_file("cas/b/wanted"));
    assert_eq!(rig.cache.held(), (160, 4));

    let pass = rig.cache.evict();
    assert_eq!(
        pass,
        Pass {
            evicted: 1,
            freed: 40,
            pinned: 0,
            pin_skips: 0
        }
    );
    let counters = rig.cache.counters();
    assert_eq!(counters.evictions(Evicted::Floor), 1);
    assert_eq!(counters.evictions(Evicted::Budget), 0);

    rig.disk.set_space(1000, 140);
    assert_eq!(rig.get("cas/b/wanted").await.unwrap(), pattern(40));
    assert!(rig.has_file("cas/b/wanted"));
    assert_eq!(rig.cache.held(), (160, 4));
    assert_eq!(rig.cache.evict(), Pass::default());
}

/// Asserts that when both are due the first bytes freed are the budget's and the rest the
/// floor's: with 800 bytes held, 300 over the low water mark, and 500 due for the floor, five
/// objects go, three counted for the budget and two for the floor.
#[tokio::test]
async fn the_bytes_freed_are_charged_to_the_budget_first_and_then_to_the_floor() {
    let rig = Rig::with("tscache-evict-both", |config| {
        config.budget = 1000;
        config.high_water = 100;
        config.low_water = 99;
        config.critical = 100;
        config.free_floor = 0;
    });
    rig.disk.set_space(2000, 2000);
    for n in 0..8 {
        let key = format!("cas/b/k{n}");
        rig.put(&key, &pattern(100)).await;
        let _ = rig.get(&key).await.unwrap();
    }
    let strict = rig.reopen_with(|config| {
        config.high_water = 60;
        config.low_water = 50;
        config.free_floor = 30;
    });
    assert_eq!(strict.held(), (800, 8));
    // The floor is 30 percent of 2000, 600 bytes; 100 are free.
    rig.disk.set_space(2000, 100);
    let pass = strict.evict();
    assert_eq!(pass.evicted, 5);
    assert_eq!(pass.freed, 500);
    assert_eq!(strict.counters().evictions(Evicted::Budget), 3);
    assert_eq!(strict.counters().evictions(Evicted::Floor), 2);
    assert_eq!(strict.held(), (300, 3));
}

/// Asserts that an object with another name for its file (a link count over one) is skipped and
/// counted, that the next oldest goes in its place, and that it stays in the cache and in its
/// budget; the other name still reads.
#[tokio::test]
async fn an_object_with_another_link_is_skipped_and_counted() {
    let rig = filled("tscache-evict-pinned", 0, 9, 100).await;
    let elsewhere = rig.dir.path().join("a-job-tree-file");
    std::fs::hard_link(rig.file("cas/b/k0"), &elsewhere).unwrap();
    rig.put("cas/b/k9", &pattern(100)).await;
    let _ = rig.get("cas/b/k9").await.unwrap();
    // 500 bytes were due: the oldest, k0, is linked, so k1 to k5 went.
    assert!(rig.has_file("cas/b/k0"));
    assert!(!rig.has_file("cas/b/k5"));
    assert!(rig.has_file("cas/b/k6"));
    assert_eq!(rig.cache.held(), (500, 5));
    let counters = rig.cache.counters();
    assert_eq!(read(&counters.pinned_skips), 1);
    assert_eq!(counters.evictions(Evicted::Budget), 5);
    assert_eq!(std::fs::read(&elsewhere).unwrap(), pattern(100));
}

/// Asserts that an entry whose file is gone is forgotten by a pass without counting an eviction,
/// and that a pass does nothing while another is running.
#[tokio::test]
async fn a_pass_forgets_a_vanished_file_and_does_not_run_twice() {
    let rig = filled("tscache-evict-vanished", 0, 9, 100).await;
    std::fs::remove_file(rig.file("cas/b/k0")).unwrap();
    rig.put("cas/b/k9", &pattern(100)).await;
    let running = &rig.cache.inner.evicting;
    running.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(rig.cache.evict(), Pass::default());
    running.store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = rig.get("cas/b/k9").await.unwrap();
    // 500 bytes were due: k0 was found gone and forgotten, which frees nothing, then k1 to k5.
    assert_eq!(rig.cache.counters().evictions(Evicted::Budget), 5);
    assert_eq!(rig.cache.held(), (400, 4));
    assert!(!running.load(std::sync::atomic::Ordering::SeqCst));
}

/// Asserts that a use is written to the file once per pass however often the object was used,
/// with the time of the last use, and not again by the next pass.
#[tokio::test]
async fn uses_are_written_back_once_per_object_per_pass() {
    let rig = filled("tscache-evict-touch", 0, 2, 10).await;
    // The reads that filled them are uses too; write those back first.
    let _ = rig.cache.evict();
    rig.disk.touched.lock().unwrap().clear();
    for time in [5_000, 6_000, 7_000] {
        rig.clock.set(time);
        let _ = rig.get("cas/b/k0").await.unwrap();
    }
    let _ = rig.cache.evict();
    let touched = rig.disk.touched.lock().unwrap().clone();
    assert_eq!(touched, vec![(rig.file("cas/b/k0"), 7_000)]);
    let _ = rig.cache.evict();
    assert_eq!(rig.disk.touched.lock().unwrap().len(), 1);
    let modified = std::fs::metadata(rig.file("cas/b/k0"))
        .unwrap()
        .modified()
        .unwrap();
    let since = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(since, Duration::from_millis(7_000));
}

/// Asserts that the order of use survives a restart: the times of the files are the seed, and a
/// use that a pass wrote back moves an object to the end of the order.
#[tokio::test]
async fn the_order_of_use_is_rebuilt_from_the_files_at_start() {
    let rig = filled("tscache-evict-restart", 0, 3, 10).await;
    let names: Vec<String> = (0..3)
        .map(|n| name_of(&format!("cas/b/k{n}")).hex)
        .collect();
    for (n, time) in [(0, 1_000), (1, 2_000), (2, 3_000)] {
        SystemDisk
            .touch(&rig.file(&format!("cas/b/k{n}")), time)
            .unwrap();
    }
    let again = rig.reopen();
    assert_eq!(order(&again), names);

    rig.clock.set(5_000);
    let _ = again.get("cas/b/k0", None).await.unwrap();
    let _ = again.evict();
    let third = rig.reopen();
    let expected = vec![names[1].clone(), names[2].clone(), names[0].clone()];
    assert_eq!(order(&third), expected);
}

/// Asserts that the loop runs a pass when its interval has passed and stops when it is halted,
/// writing the record of use before it returns. The runtime's clock is paused and moved by the
/// test, and the shortage of free space is injected, so no real time is waited for or asserted.
#[tokio::test(start_paused = true)]
async fn the_loop_runs_passes_until_it_is_halted_and_then_writes_the_uses() {
    let rig = filled("tscache-evict-loop", 10, 4, 40).await;
    rig.disk.set_space(1000, 50);
    let halt = Arc::new(Notify::new());
    let cache = rig.cache.clone();
    let stop = Arc::clone(&halt);
    let looping = tokio::spawn(async move { cache.maintain(Duration::from_secs(10), stop).await });
    tokio::task::yield_now().await;
    // No pass ran at start: the first one waits for the interval.
    assert_eq!(rig.cache.counters().evictions(Evicted::Floor), 0);
    tokio::time::advance(Duration::from_secs(10)).await;
    while rig.cache.counters().evictions(Evicted::Floor) < 2 {
        tokio::task::yield_now().await;
    }
    // The use is recorded in memory only, after the pass that has run: the one write of it to
    // the file is the loop's, when it is halted (the halt arm is tried before the interval).
    let hex = name_of("cas/b/k3").hex;
    assert!(locked(&rig.cache.inner.index).used(&hex, 9_000).is_some());
    halt.notify_one();
    looping.await.unwrap();
    let touched = rig.disk.touched.lock().unwrap().clone();
    assert!(touched.contains(&(rig.file("cas/b/k3"), 9_000)));
}

/// Asserts that the result of a blocking task that finished gives its value, and that one that
/// panicked, and one that the runtime cancelled, give nothing, so the loops that run a pass or a
/// tick go on to the next instead of stopping or panicking with it.
#[tokio::test]
async fn a_task_that_panicked_or_was_cancelled_gives_nothing() {
    let fine = tokio::task::spawn_blocking(|| 7);
    assert_eq!(joined(fine.await, "a pass"), Some(7));
    let panicking = tokio::task::spawn_blocking(|| -> u8 { panic!("a pass that panics") });
    assert_eq!(joined(panicking.await, "a pass"), None);
    let waiting = tokio::spawn(std::future::pending::<u8>());
    waiting.abort();
    assert_eq!(joined(waiting.await, "a pass"), None);
}

/// Asserts that a pass for room evicts past the floor until the free space asked for is there,
/// counted as the floor's, and through the cache's [`LocalCache::room`] the same: with 150 bytes
/// free of a thousand (over the floor of a hundred), room for 250 takes the three oldest objects
/// of forty (the least that frees the hundred due). Room for no more than is free evicts nothing,
/// and a file system that does not say its free space asks for nothing.
#[tokio::test]
async fn a_pass_for_room_evicts_past_the_floor_until_the_room_asked_is_free() {
    let rig = filled("tscache-room", 10, 5, 40).await;
    rig.disk.set_space(1000, 150);
    assert_eq!(rig.cache.evict(), Pass::default());
    assert_eq!(rig.cache.make_room(150), Pass::default());
    (rig.cache.room())(250);
    assert_eq!(rig.cache.held(), (80, 2));
    for gone in 0..3 {
        assert!(!rig.has_file(&format!("cas/b/k{gone}")), "k{gone}");
    }
    assert_eq!(rig.cache.counters().evictions(Evicted::Floor), 3);
    let pass = rig.cache.make_room(190);
    assert_eq!((pass.evicted, pass.freed), (1, 40));
    rig.disk.set(Quirk::SpaceFails);
    assert_eq!(rig.cache.make_room(1000), Pass::default());
    assert_eq!(rig.cache.held(), (40, 1));
}

/// Asserts that a pass for room that comes while a pass of the loop runs waits for it and then
/// runs its own, from the free space it reads then, instead of returning at once as a second
/// pass of the loop does: the loop's pass is held inside its look at the free space, and the
/// room asked for 250 bytes is evicted once it is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_for_room_waits_for_the_pass_that_runs() {
    let rig = filled("tscache-room-wait", 10, 5, 40).await;
    rig.disk.set_space(1000, 150);
    let gate = rig.disk.hold_space();
    let looping = {
        let cache = rig.cache.clone();
        std::thread::spawn(move || cache.evict())
    };
    until("the loop's pass looks at the free space", || {
        rig.disk.space_waiting() >= 1
    })
    .await;
    assert_eq!(
        rig.cache.evict(),
        Pass::default(),
        "a second pass of the loop"
    );
    let room = {
        let cache = rig.cache.clone();
        std::thread::spawn(move || cache.make_room(250))
    };
    gate.open();
    assert_eq!(
        looping.join().unwrap(),
        Pass::default(),
        "the floor was free"
    );
    assert_eq!(room.join().unwrap().evicted, 3);
    assert_eq!(rig.cache.held(), (80, 2));
}

/// Asserts that the room of the read path is asked, with the free space the writer needs, only
/// while the file system still has less free after the cache's own pass, and not when it does
/// not say its free space; and that it is attached once only. The free space is injected and does
/// not change with what the pass removes, so after the pass for 250 the file system is still
/// short.
#[tokio::test]
async fn the_room_of_the_read_path_is_asked_only_while_the_file_system_is_still_short() {
    let rig = filled("tscache-room-beside", 10, 5, 40).await;
    let asked = Arc::new(Mutex::new(Vec::<u64>::new()));
    let beside = {
        let asked = asked.clone();
        Arc::new(move |free: u64| asked.lock().unwrap().push(free))
    };
    assert!(rig.cache.share_room(beside.clone()));
    assert!(!rig.cache.share_room(beside), "attached once only");
    rig.disk.set_space(1000, 150);
    let _ = rig.cache.make_room(150);
    assert!(
        asked.lock().unwrap().is_empty(),
        "the file system has it free"
    );
    let _ = rig.cache.make_room(250);
    assert_eq!(*asked.lock().unwrap(), vec![250]);
    rig.disk.set(Quirk::SpaceFails);
    let _ = rig.cache.make_room(250);
    assert_eq!(*asked.lock().unwrap(), vec![250], "no free space was said");
}

/// Asserts that a pass that panicked does not stop the passes after it: the lock that keeps one
/// pass at a time is taken again though a panic left it poisoned, by the loop's pass and by a
/// pass for room.
#[tokio::test]
async fn a_pass_that_panicked_leaves_the_passes_after_it_running() {
    let rig = filled("tscache-room-poisoned", 10, 5, 40).await;
    let inner = rig.cache.inner.clone();
    let panicked = std::thread::spawn(move || {
        let _one = inner.passes.lock().unwrap();
        panic!("a pass that panics");
    });
    assert!(panicked.join().is_err());
    assert!(rig.cache.inner.passes.is_poisoned());
    rig.disk.set_space(1000, 60);
    assert_eq!(rig.cache.evict().evicted, 1);
    assert_eq!(rig.cache.make_room(130).evicted, 2);
    assert_eq!(rig.cache.held(), (80, 2));
}

/// Asserts that no pass evicts while a start of a mount defers the eviction: with the free space
/// down to nothing under a floor of 10 percent, neither the loop's pass nor a pass for room takes
/// an object while two deferrals live, nor while one of them still does; once both are dropped
/// the pass frees the floor. Catches a pass that runs before a start has pinned its trees again.
#[tokio::test]
async fn no_pass_evicts_while_a_start_defers_the_eviction() {
    let rig = filled("evict-deferred", 10, 8, 100).await;
    assert_eq!(rig.cache.held(), (800, 8));
    rig.disk.set_space(1000, 0);
    let (first, second) = (rig.cache.defer_eviction(), rig.cache.defer_eviction());
    assert_eq!(format!("{first:?}"), "Repinning");
    assert_eq!(rig.cache.evict(), Pass::default());
    assert_eq!(rig.cache.make_room(500), Pass::default());
    drop(first);
    assert_eq!(rig.cache.evict(), Pass::default());
    assert_eq!(rig.cache.held(), (800, 8));
    drop(second);
    assert!(rig.cache.evict().evicted > 0);
}

/// Asserts that a start that defers the eviction while a pass runs stops that pass before the next
/// object it would take: the loop's pass is held inside its look at the free space, past its first
/// look at the deferrals, with the free space down to nothing under a floor of 10 percent; the
/// start defers; once the pass is let go it evicts nothing. Catches a pass that began before the
/// start and goes on taking objects nothing has pinned yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_that_runs_when_a_start_defers_stops_before_its_next_object() {
    let rig = filled("evict-deferred-running", 10, 5, 40).await;
    rig.disk.set_space(1000, 0);
    let gate = rig.disk.hold_space();
    let looping = {
        let cache = rig.cache.clone();
        std::thread::spawn(move || cache.evict())
    };
    until("the loop's pass looks at the free space", || {
        rig.disk.space_waiting() >= 1
    })
    .await;
    let deferred = rig.cache.defer_eviction();
    gate.open();
    assert_eq!(looping.join().unwrap(), Pass::default());
    assert_eq!(rig.cache.held(), (200, 5));
    drop(deferred);
    assert!(rig.cache.evict().evicted > 0);
}
