//! The pins of the opens of a core that calls the cache in process: the opens of different blobs
//! are each inside their pin at once, an open of a blob pinned already waits for none of them, and
//! none of it writes to the runtime directory. A pin waits for the cache to be read-write, so a
//! cache that has lost the write role holds the pins in flight until it takes it back.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::super::live::announce;
use super::{blob_of, fill_blob};
use crate::server::local_cache::testing::{FakeDisk, never_expires};
use crate::server::local_cache::{CacheConfig, LocalCache, Mode, Tick};
use crate::server::treefs::core::Core;
use crate::server::treefs::in_process::InProcess;
use crate::server::treefs::ino;
use crate::server::treefs::table::TreeTable;
use crate::server::treefs::testing::{Rig, open_cached, sample, until};
use crate::tree_manifest::TreeDigest;
use crate::{Backend, TestClock};

/// A rig over the sample tree whose cache directory holds the blobs of `lens` bytes, filled by the
/// node's cache, and a core with the tree attached that calls a cache of its own over that directory,
/// which holds the lock of it: its runtime directory, and the cache.
fn locked_core(name: &str, lens: &[usize]) -> (Rig, Arc<Core>, PathBuf, LocalCache) {
    let (rig, core, runtime, cache) = started_core(name, lens);
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = core.attach(&root, "run-1").unwrap();
    (rig, core, runtime, cache)
}

/// [`locked_core`] with nothing attached: a core and a cache that start over a cache directory
/// that an earlier process filled, as after a restart of both.
fn started_core(name: &str, lens: &[usize]) -> (Rig, Arc<Core>, PathBuf, LocalCache) {
    started_core_with(name, lens, |_| {})
}

/// Settings of a cache past its high water mark whatever it holds (the mark at 0 percent), whose
/// passes are due to take every object they may (down to 0 percent), and with room for every fill
/// below its critical mark (a budget of 1 GiB), so that the tree's manifests are filled while the
/// eviction is deferred.
fn past_its_high_water(config: &mut CacheConfig) {
    config.high_water = 0;
    config.low_water = 0;
    config.pin_limit = 1 << 30;
}

/// [`started_core`] with the settings of its cache changed by `settings`.
fn started_core_with(
    name: &str,
    lens: &[usize],
    settings: impl FnOnce(&mut CacheConfig),
) -> (Rig, Arc<Core>, PathBuf, LocalCache) {
    let rig = Rig::new(name, sample());
    for len in lens {
        fill_blob(&rig, &blob_of(&rig, *len));
    }
    let mut config = CacheConfig::new(rig.cache.clone(), 1 << 30, vec![("cas/".to_owned(), true)]);
    never_expires(&mut config);
    settings(&mut config);
    let backend: Arc<dyn Backend> = rig.upstream.clone();
    let handle = rig.work.handle();
    let cache = {
        let _entered = handle.enter();
        LocalCache::open_locked(
            config,
            backend,
            Arc::new(FakeDisk::new()),
            Arc::new(TestClock::new()),
        )
        .unwrap()
    };
    assert_eq!(cache.mode(), Mode::ReadWrite);
    let runtime = rig.dir.path().join("run-locked");
    std::fs::create_dir_all(&runtime).unwrap();
    let asks = Arc::new(InProcess::new(
        (cache.clone(), None),
        handle,
        Duration::from_secs(30),
        Arc::new(|_| {}),
    ));
    let core = Arc::new(Core::new(
        rig.core.settings().clone(),
        asks,
        TreeTable::create(&runtime).unwrap(),
        &runtime,
    ));
    (rig, core, runtime, cache)
}

/// Takes the write role from `cache`: the lock file of its directory is removed and its tick finds
/// it lost. Its requests that wait for the write role then wait until [`take_the_write_role`].
fn lose_the_write_role(rig: &Rig, cache: &LocalCache) {
    std::fs::remove_file(rig.cache.join(".lock")).unwrap();
    assert_eq!(cache.tick().unwrap(), Tick::Lost);
    assert_eq!(cache.mode(), Mode::ReadOnly);
}

/// Gives `cache` the write role again.
fn take_the_write_role(cache: &LocalCache) {
    assert_eq!(cache.tick().unwrap(), Tick::Took);
    assert_eq!(cache.mode(), Mode::ReadWrite);
}

/// Every name in `runtime` with its inode and modification time, and the directory's own
/// modification time: a file written, or replaced by a rename, changes it.
fn runtime_state(runtime: &Path) -> (Vec<(String, u64, SystemTime)>, SystemTime) {
    let mut names: Vec<_> = std::fs::read_dir(runtime)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, meta.ino(), meta.modified().unwrap())
        })
        .collect();
    names.sort();
    let dir = std::fs::metadata(runtime).unwrap().modified().unwrap();
    (names, dir)
}

/// Asserts that the first opens of two blobs of an attached tree have their pins in flight in the
/// cache at once (both wait for its write role), and that a later open of a pinned blob asks
/// nothing while those pins are unanswered: it is answered with no pin asked, and is no wait of the
/// others. Once the cache takes the role back, both pins are made, and the pin made before the
/// role was lost is still held, in the cache's memory: no file of pins was written. Catches pins that hold one lock
/// of the core across their round trip, which makes every open of the mount wait for each other
/// open's pin in turn.
#[test]
fn the_pins_of_two_opens_are_asked_at_once_and_an_open_of_a_pinned_blob_waits_for_neither() {
    let (rig, core, _, cache) = locked_core("tfs-core-pins-at-once", &[3000, 10, 6]);
    let pinned = open_cached(&core, ino::of(1, 3), false).unwrap();
    assert_eq!(cache.pinned_bytes(), 3000);
    assert_eq!(core.pins.pins_asked(), 1);
    // The pins are in the cache's memory, with no file: a cache that takes the role back in the
    // same process keeps the pin it made before it lost the role.
    lose_the_write_role(&rig, &cache);
    assert!(!rig.cache.join("pins").exists());
    let watching = cache.mode_watchers();
    let (again, handles) = std::thread::scope(|scope| {
        let opening: Vec<_> = [4, 7]
            .into_iter()
            .map(|index| {
                let core = Arc::clone(&core);
                scope.spawn(move || open_cached(&core, ino::of(1, index), false).unwrap())
            })
            .collect();
        until(|| cache.mode_watchers() == watching + 2);
        let again = open_cached(&core, ino::of(1, 3), false).unwrap();
        assert_eq!(core.pins.pins_asked(), 3);
        assert_eq!(cache.mode_watchers(), watching + 2);
        assert_eq!(cache.pinned_bytes(), 3000);
        take_the_write_role(&cache);
        let handles: Vec<u64> = opening
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        (again, handles)
    });
    assert_eq!(cache.pinned_bytes(), 3016);
    for fh in handles.into_iter().chain([pinned, again]) {
        core.release(fh);
    }
}

/// Asserts that the first opens of four different blobs, from four threads, are all inside their
/// pin at once, past their fill, with none finished (a lock shared by the opens and held to their
/// end would let one through at a time); and that those opens and their last releases, also from
/// four threads, write nothing to the runtime directory: no table of opens is rewritten at a first
/// open or a last release under a lock every open shares.
#[test]
fn first_opens_and_last_releases_of_different_blobs_run_at_once_and_write_nothing() {
    let (rig, core, runtime, cache) =
        locked_core("tfs-core-opens-at-once", &[300_000, 3000, 10, 6]);
    let before = runtime_state(&runtime);
    lose_the_write_role(&rig, &cache);
    let watching = cache.mode_watchers();
    let blobs = [1, 3, 4, 7];
    let handles: Vec<u64> = std::thread::scope(|scope| {
        let opening: Vec<_> = blobs
            .into_iter()
            .map(|index| {
                let core = Arc::clone(&core);
                scope.spawn(move || open_cached(&core, ino::of(1, index), false).unwrap())
            })
            .collect();
        until(|| cache.mode_watchers() == watching + blobs.len());
        assert_eq!(core.open_files(), 0);
        take_the_write_role(&cache);
        opening
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    });
    assert_eq!(core.open_files(), blobs.len());
    assert_eq!(cache.pinned_bytes(), 303_016);
    let releasing: Vec<_> = handles
        .into_iter()
        .map(|fh| {
            let core = Arc::clone(&core);
            std::thread::spawn(move || core.release(fh))
        })
        .collect();
    for thread in releasing {
        thread.join().unwrap();
    }
    assert_eq!(core.open_files(), 0);
    assert_eq!(runtime_state(&runtime), before);
    assert!(!runtime.join("backing").exists());
}

/// Asserts the start of a core and a cache over a cache directory that an earlier process filled,
/// as after a restart of both: the attachments file names the sample tree, no file of pins is there,
/// and nothing is opened. Once the start's announcement is told the cache pins, for the tree, every
/// blob of it that the cache holds (the 3,000 bytes of `bin/cc` and the 10 of `bin/tool`), not the
/// one it lacks (the 300,000 bytes of `big.bin`) and not the empty file. Catches pins that a restart
/// loses until each blob is opened again.
#[test]
fn a_start_pins_again_the_held_blobs_of_its_restored_trees_with_no_file_and_no_open() {
    let (rig, core, _, cache) = started_core("tfs-core-pins-restart", &[3000, 10]);
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let saved = vec![(TreeDigest::from_hex(&root).unwrap(), "run-1".to_owned())];
    core.restore(saved, 1);
    assert_eq!(core.attachments().len(), 1);
    assert_eq!(cache.pinned_bytes(), 0);
    core.tell_live_later().unwrap();
    until(|| cache.pinned_bytes() == 3010);
    assert!(!rig.cache.join("pins").exists());
}

/// Asserts that a start defers the cache's eviction until it has pinned its restored trees again.
/// The cache restarts over a directory that holds the 3,010 bytes of the tree's blobs, past its
/// high water mark (`past_its_high_water`), and the start makes the tree's attachment again; a
/// pass then, before the announcement is told and with nothing pinned, evicts nothing. Once the
/// start has pinned the tree's blobs, the passes run again and skip both as pinned. Catches a pass
/// in the window between the cache's take of the lock and the start's pins, which takes the blobs
/// a running job reads.
#[test]
fn a_start_defers_the_eviction_until_its_restored_trees_are_pinned_again() {
    let (rig, core, _, cache) =
        started_core_with("tfs-core-pins-defer", &[3000, 10], past_its_high_water);
    core.defer_eviction();
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let saved = vec![(TreeDigest::from_hex(&root).unwrap(), "run-1".to_owned())];
    core.restore(saved, 1);
    let held = cache.held();
    assert!(held.0 >= 3010, "the cache holds the tree's blobs: {held:?}");
    assert_eq!(cache.pinned_bytes(), 0);
    let pass = cache.evict();
    assert_eq!((pass.evicted, pass.freed), (0, 0));
    assert_eq!(cache.held(), held);

    core.tell_live_later().unwrap();
    until(|| cache.pinned_bytes() == 3010);
    until(|| cache.evict().pin_skips == 2);
    assert_eq!(cache.pinned_bytes(), 3010);
    assert!(cache.held().0 >= 3010);
}

/// Asserts that a successor taking over keeps the eviction deferred, and that the pins are asked
/// again once its hold is let go. The thread of the announcement runs with the core held: its pins
/// of the tree ask nothing, and a pass over the high water mark (`past_its_high_water`) evicts
/// nothing of the tree's 3,010 bytes. Once the hold is let go (a hand-over that did not complete),
/// the thread pins the tree's blobs and ends, and the passes run again and skip both as pinned.
/// Catches a deferral ended by a hold that is then let go, which leaves the blobs a running job
/// reads unpinned with the passes running.
#[test]
fn a_hold_let_go_keeps_the_eviction_deferred_until_the_pins_are_asked_again() {
    let (rig, core, _, cache) =
        started_core_with("tfs-core-pins-held", &[3000, 10], past_its_high_water);
    core.defer_eviction();
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = core.attach(&root, "run-1").unwrap();
    core.hold(true);
    let asked = core.pins.pins_asked();
    let thread = {
        let core = Arc::downgrade(&core);
        std::thread::spawn(move || announce(&core))
    };
    until(|| core.pins.pins_asked() > asked);
    let held = cache.held();
    assert!(held.0 >= 3010, "the cache holds the tree's blobs: {held:?}");
    let pass = cache.evict();
    assert_eq!((pass.evicted, pass.freed), (0, 0));
    assert_eq!(cache.pinned_bytes(), 0);

    core.hold(false);
    thread.join().unwrap();
    assert_eq!(cache.pinned_bytes(), 3010);
    until(|| cache.evict().pin_skips == 2);
    assert!(cache.held().0 >= 3010);
}

/// Asserts what a start's pins of its attached trees ask, called directly: with nothing attached
/// they ask for no tree; while a successor takes over (the core is held) they ask nothing; once the
/// tree is attached they ask for it and the cache pins the 3,010 bytes it holds of it, in one batch
/// beside the blob an open of this process pinned already; after the run detaches, the tree is
/// unpinned and they ask for no tree and pin nothing. Catches pins of a tree no longer attached,
/// which nothing would take away, and pins asked of a process whose successor is taking over.
#[test]
fn a_start_pins_only_the_trees_attached_and_not_what_an_open_pinned() {
    let (rig, core, _, cache) = started_core("tfs-core-pins-attached", &[3000, 10]);
    assert_eq!(core.pin_attached(), Some(0));
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = core.attach(&root, "run-1").unwrap();
    core.hold(true);
    assert_eq!(core.pin_attached(), None);
    assert_eq!(cache.pinned_bytes(), 0);
    core.hold(false);
    let opened = open_cached(&core, ino::of(1, 3), false).unwrap();
    assert_eq!(cache.pinned_bytes(), 3000);
    let asked = core.pins.pins_asked();
    assert_eq!(core.pin_attached(), Some(1));
    assert_eq!(cache.pinned_bytes(), 3010);
    // One batch: the lock of the tree's pins was asked once more.
    assert_eq!(core.pins.pins_asked(), asked + 1);
    core.release(opened);

    assert!(core.detach("run-1").is_some());
    assert_eq!(cache.pinned_bytes(), 0);
    assert_eq!(core.pin_attached(), Some(0));
    assert_eq!(cache.pinned_bytes(), 0);
}
