//! The open of a cache whose holder was killed (komira-ai/tierstore#893): a fill ran after the
//! holder's last write of the saved index, so `.stage/` no longer has the stamp the file says and
//! the file is not loaded read-write. With `defer_take`, the open takes the lock, loads the file
//! read-only and returns without a read of any object's files; the first tick reads the directory
//! and makes the cache read-write. Without it, the open reads the directory before it returns.
//!
//! The open is watched at a gate: the manifest of one object the file holds is a FIFO, whose
//! read waits for a writer. The writer says when it got a reader, and the opener says when the
//! open returned, both on one channel: an open that reads the manifests is seen at the gate
//! before it returns; one that reads none returns while the writer still waits.
//!
//! The lock loop (`LocalCache::hold`) runs on tokio's paused clock, which moves only when every
//! task waits for a timer: the time of the clock at the end of the loop's first tick says how
//! long the loop waited before it, exactly.

use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustix::fs::{CWD, FileType, Mode as FileMode, OFlags};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::hold::Trace;
use super::layout::{meta_path, name_of};
use super::metrics::read;
use super::saved_index::{self, Loaded, stage_stamp};
use super::testing::{Rig, pattern, tree};
use super::{Disk, LocalCache, Mode, Tick};
use crate::server::lock::{Received, try_take};
use crate::{Backend, Clock, Op};

/// The objects the saved index holds.
const SAVED: usize = 64;

/// The key of the object `n`.
fn key(n: usize) -> String {
    format!("cas/o{n}")
}

/// The rig of a cache (`Rig::cache`, which takes no lock) that filled [`SAVED`] objects, wrote
/// its saved index, filled one more (the object `SAVED`), and was not stopped: the file does not
/// hold the last object, and `.stage/` has another stamp than the file says.
async fn crashed(name: &str) -> Rig {
    let rig = Rig::new(name);
    for n in 0..=SAVED {
        if n == SAVED {
            rig.cache.inner.save_index(true);
        }
        rig.put(&key(n), &pattern(30)).await;
        assert_eq!(rig.cache.get(&key(n), None).await.unwrap(), pattern(30));
    }
    let root = &rig.config.path;
    let Loaded::Read(file) = saved_index::read(root) else {
        panic!("no saved index");
    };
    assert_eq!(file.entries.len(), SAVED);
    assert_ne!(
        file.stage,
        stage_stamp(root),
        "the last fill changed .stage/"
    );
    assert!(saved_index::behind(root));
    rig
}

/// What the two threads of the gate say, in the order they say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// A reader opened the gated manifest.
    Gate,
    /// The open returned.
    Opened,
}

/// Opens the rig's directory with [`LocalCache::open_locked`], `defer_take` as given, with the
/// manifest of the object `0` a FIFO, and gives what was seen first: [`Seen::Gate`] if the open
/// read that manifest before it returned. The manifest is put back as it was before this returns.
async fn open_gated(rig: &Rig, defer_take: bool) -> (Seen, LocalCache) {
    let meta = meta_path(&rig.config.path, &name_of(&key(0)).hex);
    let manifest = std::fs::read(&meta).unwrap();
    std::fs::remove_file(&meta).unwrap();
    let mode = FileMode::RUSR | FileMode::WUSR;
    rustix::fs::mknodat(CWD, &meta, FileType::Fifo, mode, 0).unwrap();
    let (said, seen) = channel();
    let writer = {
        let (meta, said, manifest) = (meta.clone(), said.clone(), manifest.clone());
        std::thread::spawn(move || {
            // Waits for a reader: an open that reads the manifests, or the release below.
            let mut fifo = std::fs::File::options().write(true).open(&meta).unwrap();
            let _ = said.send(Seen::Gate);
            let _ = fifo.write_all(&manifest);
        })
    };
    let mut config = rig.config.clone();
    config.defer_take = defer_take;
    let upstream: Arc<dyn Backend> = rig.upstream.clone();
    let clock: Arc<dyn Clock> = rig.clock.clone();
    let disk: Arc<dyn Disk> = rig.disk.clone();
    let opener = tokio::task::spawn_blocking(move || {
        let cache = LocalCache::open_locked(config, upstream, disk, clock).unwrap();
        let _ = said.send(Seen::Opened);
        cache
    });
    let first = seen.recv().unwrap();
    if first == Seen::Opened {
        // Nothing read the manifest: a reader that takes nothing lets the writer go.
        let release = rustix::fs::open(&meta, OFlags::RDONLY | OFlags::NONBLOCK, FileMode::empty());
        writer.join().unwrap();
        drop(release);
    } else {
        writer.join().unwrap();
    }
    let cache = opener.await.unwrap();
    std::fs::remove_file(&meta).unwrap();
    std::fs::write(&meta, &manifest).unwrap();
    (first, cache)
}

/// Asserts that the open of a cache whose holder was killed after a fill it did not write into
/// its saved index, with `defer_take`, reads no object's manifest: it returns while the gated
/// manifest waits, read-only, holding the lock and every object of the file. Meanwhile a read of
/// an object of the file is a hit, and one of the object of the last fill, which the file does not
/// hold though its files are on the disk, is read from the upstream and changes nothing in the
/// directory. The first tick takes the write role: the cache is read-write, finds the object of
/// the last fill, and a read of it is then a hit.
/// Catches a start after a crash that reads every object of the cache before it serves (the start
/// of komira-ai/tierstore#893, whose cache of 20,000 objects took seconds to open), and one that
/// writes into the directory before it has read it.
#[tokio::test]
async fn a_start_after_a_crash_serves_the_saved_index_before_it_reads_the_directory() {
    let rig = crashed("tscache-crash-open").await;
    let (first, cache) = open_gated(&rig, true).await;
    assert_eq!(
        first,
        Seen::Opened,
        "the open read the manifest of an object"
    );
    assert_eq!(cache.mode(), Mode::ReadOnly);
    assert!(cache.holds_deferred());
    assert_eq!(cache.held(), (30 * SAVED as u64, SAVED));
    let before = tree(&rig.config.path);
    let gets = rig.upstream.calls(Op::Get);
    assert_eq!(cache.get(&key(1), None).await.unwrap(), pattern(30));
    assert_eq!(rig.upstream.calls(Op::Get), gets);
    assert_eq!(cache.get(&key(SAVED), None).await.unwrap(), pattern(30));
    assert_eq!(rig.upstream.calls(Op::Get), gets + 1);
    assert_eq!(tree(&rig.config.path), before);

    assert_eq!(cache.tick().unwrap(), Tick::Took);
    assert_eq!(cache.mode(), Mode::ReadWrite);
    assert!(!cache.holds_deferred());
    assert_eq!(cache.held(), (30 * (SAVED as u64 + 1), SAVED + 1));
    assert_eq!(cache.counters().discarded_at_start(), 0);
    let hits = read(&cache.counters().hits);
    for n in [0, SAVED] {
        assert_eq!(cache.get(&key(n), None).await.unwrap(), pattern(30));
    }
    assert_eq!(read(&cache.counters().hits), hits + 2);
    assert_eq!(rig.upstream.calls(Op::Get), gets + 1);
}

/// Asserts that while a cache waits for its first tick with the lock it took at the open, no
/// other cache takes the directory: a second open is read-only and its tick waits. Catches a
/// deferred take that lets the lock go, so that another process could take the directory.
#[tokio::test]
async fn a_cache_that_left_its_take_for_the_first_tick_keeps_the_lock() {
    let rig = crashed("tscache-crash-open-kept").await;
    let (_, cache) = open_gated(&rig, true).await;
    let other = rig.locked();
    assert_eq!(other.mode(), Mode::ReadOnly);
    assert!(!other.holds_deferred());
    assert_eq!(other.tick().unwrap(), Tick::Waiting);
    assert_eq!(cache.tick().unwrap(), Tick::Took);
    assert_eq!(other.tick().unwrap(), Tick::Waiting);
}

/// Asserts that a cache that left its take for the first tick offers that lock to a successor
/// and keeps it, disarmed, at `ready`: it never takes the write role after, and the successor
/// takes it with the lock handed over, reading the directory then. Catches a deferred lock that a
/// hand-over neither offers nor gives up, so that the successor stays read-only until this
/// process exits.
#[tokio::test]
async fn a_cache_that_left_its_take_for_the_first_tick_hands_the_lock_over() {
    let rig = crashed("tscache-crash-open-handed").await;
    let (_, cache) = open_gated(&rig, true).await;
    let successor = rig.locked();
    assert_eq!(successor.mode(), Mode::ReadOnly);
    let (path, fd) = cache.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    cache.hand_writes();
    assert!(!cache.holds_deferred());
    assert_eq!(cache.tick().unwrap(), Tick::Waiting);
    assert_eq!(cache.mode(), Mode::ReadOnly);
    drop(cache);
    assert!(
        try_take(&path).unwrap().is_none(),
        "the handed copy holds it"
    );
    assert_eq!(successor.take_handed(received).unwrap(), Tick::Took);
    assert_eq!(successor.mode(), Mode::ReadWrite);
    assert_eq!(successor.held(), (30 * (SAVED as u64 + 1), SAVED + 1));
}

/// Asserts that a cache whose lock file was replaced before its first tick does not take the
/// write role with the lock it took at the open, but takes the lock at its path as any tick does.
/// Catches a first tick that trusts a lock whose file is no longer the directory's.
#[tokio::test]
async fn a_first_tick_whose_lock_file_was_replaced_takes_the_lock_again() {
    let rig = crashed("tscache-crash-open-replaced").await;
    let (_, cache) = open_gated(&rig, true).await;
    let lock = rig.config.path.join(super::hold::LOCK);
    std::fs::remove_file(&lock).unwrap();
    let other = rig.locked();
    assert_eq!(other.mode(), Mode::ReadWrite);
    assert_eq!(cache.tick().unwrap(), Tick::Waiting);
    assert_eq!(cache.mode(), Mode::ReadOnly);
    assert!(!cache.holds_deferred());
    drop(other);
    assert_eq!(cache.tick().unwrap(), Tick::Took);
    assert_eq!(cache.held(), (30 * (SAVED as u64 + 1), SAVED + 1));
}

/// Asserts that without `defer_take` (a caller that runs no `hold`) the open of the same cache
/// reads the directory before it returns: it is seen at the gated manifest first, and returns
/// read-write with every object, the one of the last fill too. Catches a deferred take where
/// no tick would ever take the write role.
#[tokio::test]
async fn a_start_without_defer_take_reads_the_directory_before_it_returns() {
    let rig = crashed("tscache-crash-open-scan").await;
    let (first, cache) = open_gated(&rig, false).await;
    assert_eq!(first, Seen::Gate, "the open read no manifest");
    assert_eq!(cache.mode(), Mode::ReadWrite);
    assert!(!cache.holds_deferred());
    assert_eq!(cache.held(), (30 * (SAVED as u64 + 1), SAVED + 1));
}

/// Asserts that a cache stopped with its last write of the saved index (`.stage/` unchanged
/// since) is opened read-write on the file with `defer_take`: there is nothing to defer. Catches
/// a start that defers the take after every stop, not only after a crash.
#[tokio::test]
async fn a_start_after_a_stop_loads_the_saved_index_read_write() {
    let rig = crashed("tscache-crash-open-stopped").await;
    rig.cache.inner.save_index(true);
    assert!(!saved_index::behind(&rig.config.path));
    let (first, cache) = open_gated(&rig, true).await;
    assert_eq!(first, Seen::Opened);
    assert_eq!(cache.mode(), Mode::ReadWrite);
    assert!(!cache.holds_deferred());
    assert_eq!(cache.held(), (30 * (SAVED as u64 + 1), SAVED + 1));
}

/// The lock interval of the loops the tests run on the paused clock.
const INTERVAL: Duration = Duration::from_secs(1);

/// Runs the lock loop of `cache` with [`INTERVAL`] on the paused clock until its first tick has
/// ended, halts it, and gives how far the clock had moved from the start of the loop to the end
/// of that tick.
async fn first_tick_of_the_loop(cache: &LocalCache) -> Duration {
    let ticked = Arc::new(Notify::new());
    let at = Arc::new(Mutex::new(Vec::new()));
    let (on_tick, ends) = (Arc::clone(&ticked), Arc::clone(&at));
    cache.inner.set_trace(Trace {
        after_tick: Some(Arc::new(move || {
            ends.lock().unwrap().push(Instant::now());
            on_tick.notify_one();
        })),
        ..Trace::default()
    });
    let halt = Arc::new(Notify::new());
    let start = Instant::now();
    let looping = {
        let (cache, halt) = (cache.clone(), Arc::clone(&halt));
        tokio::spawn(async move { cache.hold(INTERVAL, halt).await })
    };
    ticked.notified().await;
    halt.notify_one();
    looping.await.unwrap();
    let ends = at.lock().unwrap();
    assert_eq!(ends.len(), 1, "one tick before the halt");
    ends[0] - start
}

/// Asserts that the lock loop of a cache that left its take for the first tick (a start after a
/// crash) runs that tick at once: the paused clock has not moved when the tick ends, and the tick
/// took the write role, reading the directory (the object of the last fill is held). Catches a
/// first tick that comes one lock interval after the start, the time calls that need the write
/// role waited after a crash in komira-ai/tierstore#893.
#[tokio::test(start_paused = true)]
async fn the_first_tick_after_a_crash_takes_the_write_role_without_waiting_a_lock_interval() {
    let rig = crashed("tscache-crash-open-first-tick").await;
    let (_, cache) = open_gated(&rig, true).await;
    assert!(cache.holds_deferred());
    assert_eq!(
        first_tick_of_the_loop(&cache).await,
        Duration::ZERO,
        "the first tick waited"
    );
    assert_eq!(cache.mode(), Mode::ReadWrite);
    assert!(!cache.holds_deferred());
    assert_eq!(cache.held(), (30 * (SAVED as u64 + 1), SAVED + 1));
}

/// Asserts that the lock loop of a cache that waits for another holder's lock (no lock kept at
/// its open) first tries it one lock interval after the loop starts, as before, and stays
/// read-only. Catches a loop that runs every first tick at once, so that each read-only start
/// tries the lock it was just refused.
#[tokio::test(start_paused = true)]
async fn the_first_tick_of_a_cache_waiting_for_another_holder_comes_after_a_lock_interval() {
    let rig = crashed("tscache-crash-open-first-tick-waiting").await;
    let holder = rig.locked();
    assert_eq!(holder.mode(), Mode::ReadWrite);
    let waiter = rig.locked();
    assert_eq!(waiter.mode(), Mode::ReadOnly);
    assert!(!waiter.holds_deferred());
    assert_eq!(first_tick_of_the_loop(&waiter).await, INTERVAL);
    assert_eq!(waiter.mode(), Mode::ReadOnly);
}

/// Asserts that a lock loop halted before it starts ends without a tick, even for a cache that
/// left its take for the first tick: the cache stays read-only, keeps the lock, and nothing in
/// the directory changed. Catches a first tick at once that skips the halt and reads the
/// directory of a process that is stopping.
#[tokio::test(start_paused = true)]
async fn a_loop_halted_before_its_first_tick_after_a_crash_takes_nothing() {
    let rig = crashed("tscache-crash-open-first-tick-halted").await;
    let (_, cache) = open_gated(&rig, true).await;
    let before = tree(&rig.config.path);
    let ticks = Arc::new(AtomicUsize::new(0));
    let counting = Arc::clone(&ticks);
    cache.inner.set_trace(Trace {
        after_tick: Some(Arc::new(move || {
            let _ = counting.fetch_add(1, Ordering::SeqCst);
        })),
        ..Trace::default()
    });
    let halt = Arc::new(Notify::new());
    halt.notify_one();
    cache.hold(INTERVAL, halt).await;
    assert_eq!(ticks.load(Ordering::SeqCst), 0);
    assert_eq!(cache.mode(), Mode::ReadOnly);
    assert!(cache.holds_deferred());
    assert_eq!(tree(&rig.config.path), before);
}
