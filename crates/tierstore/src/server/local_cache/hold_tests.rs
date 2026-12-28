//! The lock of the cache directory: who holds it, how a cache that does not hold it takes it,
//! and what a cache does when the file it holds is replaced.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::hold::{Trace, remove_if_there};
use super::saved_index::{self, Loaded};
use super::testing::{Rig, pattern, settled, until, wait_advancing, wait_until};
use super::{LocalCache, Mode, Tick, layout, locked};
use crate::Backend as _;

/// Asserts that a cache holds the lock when it opens with the lock free, and that a second cache
/// over the directory while the first is open is read-only, finds the lock held at every try,
/// and takes it, becoming read-write, at the first try after the first cache is gone and not
/// before: it would catch two caches that both write to one directory.
#[tokio::test]
async fn a_second_cache_over_a_held_directory_is_read_only_until_the_first_is_gone() {
    let rig = Rig::new("tscache-hold-second");
    let first = rig.locked();
    assert_eq!(first.mode(), Mode::ReadWrite);
    let second = rig.locked();
    assert_eq!(second.mode(), Mode::ReadOnly);
    assert_eq!(first.tick().unwrap(), Tick::Held);
    for _ in 0..3 {
        assert_eq!(second.tick().unwrap(), Tick::Waiting);
        assert_eq!(second.mode(), Mode::ReadOnly);
    }
    drop(first);
    // The lock is free, and nothing has told the second cache.
    assert_eq!(second.mode(), Mode::ReadOnly);
    assert_eq!(second.tick().unwrap(), Tick::Took);
    assert_eq!(second.mode(), Mode::ReadWrite);
    assert_eq!(second.tick().unwrap(), Tick::Held);
    // A third is read-only beside the second, which holds it now.
    assert_eq!(rig.locked().mode(), Mode::ReadOnly);
}

/// Asserts that a cache that is alone opens read-write with a lock file of its own in the
/// directory, mode 0600, and that a cache opened without the lock (`open`) has none to try: it
/// is read-write at every tick and makes no lock file. It would catch a cache that is read-write
/// without holding anything.
#[tokio::test]
async fn a_lone_cache_holds_the_lock_at_open_and_a_lockless_one_never_tries() {
    let rig = Rig::new("tscache-hold-lone");
    let lock = rig.config.path.join(".lock");
    assert!(!lock.exists());
    assert_eq!(rig.cache.mode(), Mode::ReadWrite);
    assert_eq!(rig.cache.tick().unwrap(), Tick::Held);
    assert!(!lock.exists());
    let cache = rig.locked();
    assert!(lock.is_file());
    let mode = std::fs::metadata(&lock).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(cache.mode(), Mode::ReadWrite);
}

/// Asserts that a cache whose lock file was replaced lets the lock go at its next tick and is
/// read-only from then on, though no other cache holds the file it had locked; that it finds the
/// new file held by the cache that made it; and that it takes the new file when that cache is
/// gone. It would catch a holder that goes on writing under a lock that nothing else looks at,
/// beside a second cache that holds the new file.
#[tokio::test]
async fn a_replaced_lock_file_is_let_go_and_the_new_one_is_taken_when_it_is_free() {
    let rig = Rig::new("tscache-hold-replaced");
    let first = rig.locked();
    assert_eq!(first.tick().unwrap(), Tick::Held);
    std::fs::remove_file(rig.config.path.join(".lock")).unwrap();
    // A process that starts now makes a new lock file and holds it: two caches that both think
    // they hold the lock.
    let second = rig.locked();
    assert_eq!(second.mode(), Mode::ReadWrite);
    assert_eq!(first.tick().unwrap(), Tick::Lost);
    assert_eq!(first.mode(), Mode::ReadOnly);
    assert_eq!(first.tick().unwrap(), Tick::Waiting);
    assert_eq!(first.mode(), Mode::ReadOnly);
    drop(second);
    assert_eq!(first.tick().unwrap(), Tick::Took);
    assert_eq!(first.mode(), Mode::ReadWrite);
}

/// Asserts that a lock file that is gone from its path with nobody to replace it is lost as well,
/// and is made again and taken at the next tick, and that a lock file that is a link is an error
/// of the open and of the tick, not a lock: the open follows no link.
#[tokio::test]
async fn a_removed_lock_file_is_made_again_and_a_link_is_an_error() {
    let rig = Rig::new("tscache-hold-removed");
    let cache = rig.locked();
    let lock = rig.config.path.join(".lock");
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(cache.tick().unwrap(), Tick::Lost);
    assert_eq!(cache.tick().unwrap(), Tick::Took);
    assert!(lock.is_file());
    assert_eq!(cache.mode(), Mode::ReadWrite);

    let elsewhere = rig.dir.path().join("elsewhere");
    std::fs::write(&elsewhere, b"").unwrap();
    std::fs::remove_file(&lock).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &lock).unwrap();
    assert!(rig.try_locked().is_err());
    assert_eq!(cache.tick().unwrap(), Tick::Lost);
    assert!(cache.tick().is_err());
    assert_eq!(cache.mode(), Mode::ReadOnly);
}

/// Asserts that a tick says what it changed and nothing else: the lock taken, the lock file
/// replaced, and an error, each with the directory; and nothing for a tick that found the lock
/// held, by this cache or another.
#[tokio::test]
async fn a_tick_says_what_it_changed_and_nothing_else() {
    let rig = Rig::new("tscache-hold-says");
    let cache = rig.locked();
    let path = rig.config.path.display().to_string();
    let said = |outcome: io::Result<Tick>| cache.inner.describe(&outcome);
    let took = said(Ok(Tick::Took)).unwrap();
    assert!(took.contains("took the lock"), "{took}");
    assert!(took.contains(&path), "{took}");
    let lost = said(Ok(Tick::Lost)).unwrap();
    assert!(lost.contains("replaced"), "{lost}");
    assert!(lost.contains(&path), "{lost}");
    let failed = said(Err(io::Error::other("no space"))).unwrap();
    assert!(failed.contains("no space"), "{failed}");
    assert!(failed.contains(&path), "{failed}");
    assert_eq!(said(Ok(Tick::Held)), None);
    assert_eq!(said(Ok(Tick::Waiting)), None);
    assert_eq!(Mode::ReadWrite.as_str(), "read-write");
    assert_eq!(Mode::ReadOnly.as_str(), "read-only");
}

/// Asserts that the gauge is 1 for the mode the cache is in and 0 for the other, in a cache that
/// holds the lock, in one that does not, and in the second one after it took the lock.
#[tokio::test]
async fn the_mode_gauge_is_one_for_the_mode_the_cache_is_in() {
    let rig = Rig::new("tscache-hold-gauge");
    let first = rig.locked();
    let second = rig.locked();
    let gauge = |cache: &super::LocalCache, only: u8, write: u8| {
        let text = cache.metrics();
        let only = format!("tierstore_cache_mode{{mode=\"read_only\"}} {only}\n");
        let write = format!("tierstore_cache_mode{{mode=\"read_write\"}} {write}\n");
        assert!(text.contains(&only), "{only} in {text}");
        assert!(text.contains(&write), "{write} in {text}");
    };
    gauge(&first, 0, 1);
    gauge(&second, 1, 0);
    drop(first);
    assert_eq!(second.tick().unwrap(), Tick::Took);
    gauge(&second, 0, 1);
}

/// Asserts that the loop tries the lock at the interval, takes it at a tick after it is free, and
/// ends when it is halted. The runtime's clock is paused and moved by the test, and the test
/// looks at the mode and at nothing of time: it would catch a loop that never tries again, or
/// one that does not stop.
#[tokio::test(start_paused = true)]
async fn the_loop_takes_the_lock_at_a_tick_after_it_is_free_and_ends_when_halted() {
    let rig = Rig::new("tscache-hold-loop");
    let first = rig.locked();
    let second = rig.locked();
    assert_eq!(second.mode(), Mode::ReadOnly);
    let halt = Arc::new(Notify::new());
    let cache = second.clone();
    let stop = Arc::clone(&halt);
    let ticks = Arc::new(AtomicUsize::new(0));
    let counting = Arc::clone(&ticks);
    second.inner.set_trace(Trace {
        after_tick: Some(Arc::new(move || {
            let _ = counting.fetch_add(1, Ordering::SeqCst);
        })),
        ..Trace::default()
    });
    let looping = tokio::spawn(async move { cache.hold(Duration::from_secs(1), stop).await });
    // Two ticks find the lock held and change nothing: the loop says nothing of them.
    wait_advancing(
        "two ticks found the lock held",
        Duration::from_secs(1),
        || ticks.load(Ordering::SeqCst) >= 2,
    )
    .await;
    assert_eq!(second.mode(), Mode::ReadOnly);
    drop(first);
    // A try may be running when the clock moves, and the loop then waits for the next interval
    // from a later time: the clock moves once for each turn of the wait.
    wait_advancing("the loop took the lock", Duration::from_secs(1), || {
        second.mode() == Mode::ReadWrite
    })
    .await;
    assert_eq!(second.mode(), Mode::ReadWrite);
    halt.notify_one();
    looping.await.unwrap();
}

/// Asserts that a call the cache was given with `before_read_write` is made at each take of the
/// lock, after the cache can write to its directory and before its mode says read-write to whoever
/// watches it, and that a call that answers false is not made again: it would catch a take that
/// says read-write before what reads the directory beside the cache (the tree store) has read it.
#[tokio::test]
async fn a_call_before_read_write_is_made_at_each_take_before_the_mode_says_so() {
    let rig = Rig::new("tscache-hold-readying");
    let holder = rig.locked();
    let waiting = rig.locked();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    for (name, again) in [("kept", true), ("once", false)] {
        let seen = Arc::clone(&seen);
        let modes = waiting.watch_mode();
        // Not the cache itself, which would then hold itself.
        let inner = Arc::downgrade(&waiting.inner);
        waiting.before_read_write(Box::new(move || {
            let writes = inner.upgrade().is_some_and(|inner| inner.read_write());
            let mode = (writes, *modes.borrow());
            seen.lock().unwrap().push((name, mode));
            again
        }));
    }
    let made = || std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(waiting.tick().unwrap(), Tick::Waiting);
    assert!(
        made().is_empty(),
        "no call while the lock is held elsewhere"
    );
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    let before = (true, Mode::ReadOnly);
    assert_eq!(made(), vec![("kept", before), ("once", before)]);
    assert_eq!(*waiting.watch_mode().borrow(), Mode::ReadWrite);
    assert_eq!(waiting.tick().unwrap(), Tick::Held);
    assert!(made().is_empty(), "no call while the cache holds the lock");
    // Lost, and taken again: the call that asked to be kept is made again, alone.
    std::fs::remove_file(rig.config.path.join(".lock")).unwrap();
    assert_eq!(waiting.tick().unwrap(), Tick::Lost);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    assert_eq!(made(), vec![("kept", before)]);
}

/// Asserts that a call given with `before_read_write` that panics does not stop the take: the
/// cache holds the lock, is read-write and says so on its mode, and the call is made again at the
/// next take. It would catch a take that a panicking call leaves with the flag of the write role
/// set and the lock dropped, writing beside the next holder.
#[tokio::test]
async fn a_call_before_read_write_that_panics_leaves_the_take_done() {
    let rig = Rig::new("tscache-hold-readying-panics");
    let holder = rig.locked();
    let waiting = rig.locked();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    waiting.before_read_write(Box::new(move || {
        let _ = counted.fetch_add(1, Ordering::SeqCst);
        panic!("a call that panics");
    }));
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(waiting.mode(), Mode::ReadWrite);
    assert_eq!(*waiting.watch_mode().borrow(), Mode::ReadWrite);
    assert_eq!(waiting.tick().unwrap(), Tick::Held);
    std::fs::remove_file(rig.config.path.join(".lock")).unwrap();
    assert_eq!(waiting.tick().unwrap(), Tick::Lost);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// Asserts what the take of the lock does with the files of an object a read-only cache saw
/// deleted: a file that is there is removed, one that is not there already is no error, and one
/// that cannot be removed (a directory in its place) is the error the system gave, with the
/// directory left.
#[test]
fn a_file_is_removed_a_missing_one_is_no_error_and_one_that_cannot_be_is() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "tscache-remove-there");
    let file = dir.path().join("data");
    std::fs::write(&file, b"bytes").unwrap();
    remove_if_there(&file).unwrap();
    assert!(!file.exists());
    remove_if_there(&file).unwrap();
    let directory = dir.path().join("in-place");
    std::fs::create_dir(&directory).unwrap();
    assert!(remove_if_there(&directory).is_err());
    assert!(directory.is_dir());
}

/// Asserts that clearing every object under the root (what a take does after an overflow of the
/// names it noted) removes the files of a name that has only its sidecar, of one that has only
/// its data file, and of one that has both, with no error for the file each of the first two
/// lacks, and leaves a file whose name is not a digest. Catches a clear that stops at the missing
/// file of a half-made object and leaves the other objects' files, and so their entries, behind.
#[test]
fn clearing_the_objects_removes_a_name_that_has_only_one_of_its_two_files() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "tscache-clear-half");
    let root = dir.path();
    let (meta_only, data_only, both) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    for hex in [&meta_only, &data_only, &both] {
        std::fs::create_dir_all(layout::object_dir(root, hex)).unwrap();
    }
    let other = layout::object_dir(root, &both).join("not-a-digest");
    std::fs::write(&other, b"left").unwrap();
    std::fs::write(layout::meta_path(root, &meta_only), b"meta").unwrap();
    std::fs::write(layout::data_path(root, &data_only), b"data").unwrap();
    std::fs::write(layout::meta_path(root, &both), b"meta").unwrap();
    std::fs::write(layout::data_path(root, &both), b"data").unwrap();

    layout::clear_objects(root).unwrap();

    for hex in [&meta_only, &data_only, &both] {
        assert!(!layout::data_path(root, hex).exists(), "{hex}");
        assert!(!layout::meta_path(root, hex).exists(), "{hex}");
    }
    assert_eq!(std::fs::read(&other).unwrap(), b"left");
}

/// Runs the lock loop of `cache` with a lock interval no test reaches, halts it, calls `release`
/// once the loop has seen the halt, and gives the loop's task. The tests run on one thread: from
/// its halt the loop runs on until it waits for something, before `release` is called.
async fn halt_then(cache: &LocalCache, release: impl FnOnce()) -> JoinHandle<()> {
    let halted = Arc::new(Notify::new());
    let on_halt = Arc::clone(&halted);
    cache.inner.set_trace(Trace {
        at_halt: Some(Arc::new(move || on_halt.notify_one())),
        ..Trace::default()
    });
    let halt = Arc::new(Notify::new());
    let looping = {
        let (cache, halt) = (cache.clone(), Arc::clone(&halt));
        tokio::spawn(async move { cache.hold(Duration::from_secs(3600), halt).await })
    };
    halt.notify_one();
    halted.notified().await;
    release();
    looping
}

/// Asserts that a cache that holds the lock and is halted while a fill is in flight writes its
/// saved index after that fill has published its object: the file then has the stamp `.stage/`
/// has (`saved_index::behind` is false, so the next start over the directory loads it read-write
/// and answers read-write from its first request) and holds the object. Catches a stop that writes
/// the file at the halt, before the fills it started end, which leaves a file behind `.stage/`
/// after a clean stop: the next start then defers its take of the lock to its first tick and
/// answers read-only until it.
#[tokio::test]
async fn a_loop_halted_with_a_fill_in_flight_writes_the_saved_index_after_the_fill() {
    let rig = Rig::new("tscache-hold-halt-fill");
    let cache = rig.locked();
    assert_eq!(cache.mode(), Mode::ReadWrite);
    rig.put("cas/held", &pattern(30)).await;
    let gate = rig.tamper.hold_key("cas/held");
    let reading = tokio::spawn({
        let cache = cache.clone();
        async move { cache.get("cas/held", None).await }
    });
    let inner = Arc::clone(&cache.inner);
    wait_until("the fill is in the table", || {
        !locked(&inner.flights).is_empty()
    })
    .await;
    let looping = halt_then(&cache, || gate.add_permits(1)).await;
    assert_eq!(reading.await.unwrap().unwrap().to_vec(), pattern(30));
    looping.await.unwrap();
    settled(&cache).await;
    let root = &rig.config.path;
    assert!(rig.has_file("cas/held"), "the fill published the object");
    assert!(
        !saved_index::behind(root),
        "the saved index was written before the fill changed .stage/"
    );
    let Loaded::Read(file) = saved_index::read(root) else {
        panic!("no saved index");
    };
    assert_eq!(file.entries.len(), 1, "the saved index holds the object");
}

/// Asserts that a cache that holds the lock and is halted during a pass of the eviction ends its
/// loop, and writes its saved index, only once the pass has ended: the loop is still running
/// after the halt while the pass is, and ends once it is over. Catches a stop that waits for the
/// fills alone, and not for the other writes to the directory.
#[tokio::test]
async fn a_loop_halted_during_an_eviction_pass_ends_after_the_pass() {
    let rig = Rig::new("tscache-hold-halt-evict");
    let cache = rig.locked();
    cache.inner.evicting.store(true, Ordering::SeqCst);
    let looping = halt_then(&cache, || {}).await;
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert!(!looping.is_finished(), "the pass is in flight");
    assert!(matches!(
        saved_index::read(&rig.config.path),
        Loaded::Absent
    ));
    cache.inner.evicting.store(false, Ordering::SeqCst);
    looping.await.unwrap();
    assert!(matches!(
        saved_index::read(&rig.config.path),
        Loaded::Read(_)
    ));
}

/// Asserts that a cache that waits for another holder's lock, halted while it counts a write in
/// flight, ends its loop without waiting for it and writes no saved index: only the holder of the
/// lock writes the file, and a read-only instance has no write of its own to wait for. Catches a
/// stop of a read-only instance that waits on what it counts, or writes the file of a directory
/// another process holds.
#[tokio::test]
async fn a_read_only_loop_halted_with_a_write_counted_ends_without_waiting_and_writes_nothing() {
    let rig = Rig::new("tscache-hold-halt-read-only");
    let holder = rig.locked();
    let waiter = rig.locked();
    assert_eq!(waiter.mode(), Mode::ReadOnly);
    waiter.inner.evicting.store(true, Ordering::SeqCst);
    let looping = halt_then(&waiter, || {}).await;
    until("the read-only loop ended", || looping.is_finished()).await;
    looping.await.unwrap();
    assert!(matches!(
        saved_index::read(&rig.config.path),
        Loaded::Absent
    ));
    assert_eq!(holder.mode(), Mode::ReadWrite);
}
