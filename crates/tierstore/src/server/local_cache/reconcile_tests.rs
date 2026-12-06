//! The check of the directory behind the serving after a load of the saved index, and the loads of
//! the saved index at a start, at the take of the write role and at a hand-over.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::Notify;

use super::super::layout::{Origin, Sidecar, Whole, data_path, meta_path, name_of};
use super::super::saved_index::INDEX;
use super::super::testing::{Rig, digest, pattern, until, wait_advancing};
use super::super::{LocalCache, Mode, Tick, locked};
use super::Reconciled;
use crate::server::lock::Received;
use crate::{Backend as _, ByteRange, Op};

/// Waits until the fills of `cache` have left nothing in the stage of `rig`, then has `cache` write
/// its saved index (the first tick after a start that read the directory writes it).
async fn save(rig: &Rig, cache: &LocalCache) {
    until("the stage is empty", || rig.staged_files() == 0).await;
    cache.tick().unwrap();
    assert!(rig.config.path.join(INDEX).is_file());
}

/// Puts `body` in the upstream at `key` and has `cache` keep it.
async fn keep(rig: &Rig, cache: &LocalCache, key: &str, body: &[u8]) {
    rig.put(key, body).await;
    let _ = cache.get(key, None).await.unwrap();
}

/// Writes the files of an object of `key` with `body` into the directory as a publish does, with
/// no file in `.stage/`: what a crash between the publish and the index leaves.
fn write_files(rig: &Rig, key: &str, body: &[u8]) {
    write_files_of(rig, key, body, Origin::Object);
}

/// [`write_files`] of an entry whose manifest says `origin`.
fn write_files_of(rig: &Rig, key: &str, body: &[u8], origin: Origin) {
    let hex = name_of(key).hex;
    let root = &rig.config.path;
    std::fs::create_dir_all(data_path(root, &hex).parent().unwrap()).unwrap();
    let sidecar = Sidecar {
        key: key.to_owned(),
        size: body.len() as u64,
        sha256: digest(body),
        tag: "\"t2\"".to_owned(),
        modified: 3,
        origin,
    };
    std::fs::write(meta_path(root, &hex), serde_json::to_vec(&sidecar).unwrap()).unwrap();
    std::fs::write(data_path(root, &hex), body).unwrap();
}

/// The bytes the entries by extents of `cache` have filled.
fn held_by_extents(cache: &LocalCache) -> u64 {
    locked(&cache.inner.index).partials.bytes()
}

/// Whether `cache`'s index has `key` whole.
fn indexed(cache: &LocalCache, key: &str) -> bool {
    locked(&cache.inner.index).get(&name_of(key).hex).is_some()
}

/// Asserts that a start that loads the saved index leaves out an object whose files are in the
/// directory but not in the file, and that the check puts it in the index, as the scan reads it,
/// after which it is a hit; that the loaded entries are checked; and that a second check finds
/// nothing to do.
#[tokio::test]
async fn the_check_adds_an_object_the_saved_index_does_not_hold() {
    let rig = Rig::new("tscache-reconcile-add");
    keep(&rig, &rig.cache, "cas/b/one", &pattern(30)).await;
    save(&rig, &rig.cache).await;
    write_files(&rig, "cas/b/two", &pattern(20));
    rig.put("cas/b/two", &pattern(20)).await;
    let again = rig.reopen();
    assert!(!indexed(&again, "cas/b/two"));
    assert!(again.inner.reconcile_due.load(Ordering::SeqCst));
    let done = again.inner.reconcile();
    assert_eq!(
        done,
        Reconciled {
            added: 1,
            checked: 1,
            ..Reconciled::default()
        }
    );
    assert!(indexed(&again, "cas/b/two"));
    let gets = rig.calls(Op::Get);
    assert_eq!(again.get("cas/b/two", None).await.unwrap(), pattern(20));
    assert_eq!(rig.calls(Op::Get), gets);
    assert_eq!(again.inner.reconcile(), Reconciled::default());
}

/// Asserts (T13) that the check deletes no file: a data file with no manifest, a manifest with no
/// data file and a file that is not an object are left where they are, and none is indexed; and
/// that a loaded entry whose files are gone is dropped by the check, counted.
#[tokio::test]
async fn the_check_deletes_no_file_and_drops_a_loaded_entry_that_is_gone() {
    let rig = Rig::new("tscache-reconcile-strays");
    keep(&rig, &rig.cache, "cas/b/one", &pattern(30)).await;
    keep(&rig, &rig.cache, "cas/b/two", &pattern(31)).await;
    save(&rig, &rig.cache).await;
    let root = rig.config.path.clone();
    std::fs::remove_file(rig.file("cas/b/two")).unwrap();
    let lone = name_of("cas/b/lone").hex;
    std::fs::create_dir_all(data_path(&root, &lone).parent().unwrap()).unwrap();
    std::fs::write(data_path(&root, &lone), b"no manifest").unwrap();
    let orphan = name_of("cas/b/orphan").hex;
    std::fs::create_dir_all(meta_path(&root, &orphan).parent().unwrap()).unwrap();
    std::fs::write(meta_path(&root, &orphan), b"{}").unwrap();
    let again = rig.reopen();
    let done = again.inner.reconcile();
    assert_eq!((done.added, done.checked, done.dropped), (0, 1, 1));
    assert!(data_path(&root, &lone).exists());
    assert!(meta_path(&root, &orphan).exists());
    assert!(!indexed(&again, "cas/b/two"));
    assert!(!indexed(&again, "cas/b/lone"));
    assert!(indexed(&again, "cas/b/one"));
}

/// Asserts that an entry the release before this one made of a pack's bytes (a manifest of origin
/// `span`) is not put in the index by the check, as the scan does not keep it, and that the check
/// deletes no file of it.
#[tokio::test]
async fn the_check_does_not_add_an_entry_of_origin_span() {
    let rig = Rig::new("tscache-reconcile-span");
    save(&rig, &rig.cache).await;
    write_files_of(&rig, "cas/b/span", &pattern(20), Origin::Span);
    let root = rig.config.path.clone();
    let again = rig.reopen();
    assert_eq!(again.inner.reconcile(), Reconciled::default());
    assert!(!indexed(&again, "cas/b/span"));
    assert!(data_path(&root, &name_of("cas/b/span").hex).exists());
    assert!(meta_path(&root, &name_of("cas/b/span").hex).exists());
}

/// Asserts that an entry by extents a range fill made after the last write of the saved index (a
/// range fill does not pass through `.stage/`, so the file is loaded) is put in the index by the
/// check, with its ranges, and serves a range it holds after it with no call upstream; that a data
/// file of an entry with no manifest is passed over and left; and that a second check adds
/// nothing.
#[tokio::test]
async fn the_check_adds_an_entry_by_extents_the_saved_index_does_not_hold() {
    let rig = Rig::new("tscache-reconcile-extents");
    save(&rig, &rig.cache).await;
    let key = "cas/b/ranged";
    let bytes = pattern(3000);
    rig.put(key, &bytes).await;
    let tag = rig.upstream.head(key).await.unwrap().tag;
    rig.cache
        .put_partial(key, (&bytes, &tag), &[(0, 1000)])
        .await;
    // A data file of an entry by extents with no manifest is not one: it is passed over.
    let stray =
        super::super::extents::files::data_of(&rig.config.path, &name_of("cas/b/stray").hex);
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    std::fs::write(&stray, b"no manifest").unwrap();
    let again = rig.reopen();
    assert_eq!(held_by_extents(&again), 0);
    assert_eq!(again.inner.reconcile().added_extents, 1);
    assert_eq!(held_by_extents(&again), 1000);
    let gets = rig.calls(Op::Get);
    let range = again.get(key, Some(ByteRange::new(0, 500))).await.unwrap();
    assert_eq!(&range[..], &bytes[..500]);
    assert_eq!(rig.calls(Op::Get), gets);
    // A second check finds it in the index and adds nothing.
    assert_eq!(again.inner.reconcile(), Reconciled::default());
    assert!(stray.exists());
}

/// Asserts (T13) that the check puts back nothing removed since it began, even a name the index
/// did not hold, nor what the index holds now; and that it stops at the first name once the cache
/// no longer owns the directory, and when it is read-only checks nothing.
#[tokio::test]
async fn the_check_puts_back_nothing_removed_and_stops_when_the_directory_is_lost() {
    let rig = Rig::new("tscache-reconcile-removed");
    save(&rig, &rig.cache).await;
    write_files(&rig, "cas/b/two", &pattern(20));
    let again = rig.reopen();
    let found = Whole {
        hex: name_of("cas/b/two").hex,
        size: 20,
        tag: "t".to_owned(),
        modified: 0,
        used: 0,
    };
    locked(&again.inner.index).removed_since = Some(HashSet::new());
    // A delete of a name the index does not hold is noted all the same.
    drop(locked(&again.inner.index).remove(&found.hex));
    assert!(!again.inner.add_found(found.clone()));
    locked(&again.inner.index).removed_since = Some(HashSet::new());
    assert!(again.inner.add_found(found.clone()));
    assert!(!again.inner.add_found(found.clone()));
    // Neither kind is put over an entry of the other kind of the same name.
    let key = "cas/b/ranged";
    let bytes = pattern(1000);
    rig.put(key, &bytes).await;
    let tag = rig.upstream.head(key).await.unwrap().tag;
    again.put_partial(key, (&bytes, &tag), &[(0, 500)]).await;
    let hex = name_of(key).hex;
    let as_whole = Whole {
        hex: hex.clone(),
        ..found
    };
    assert!(!again.inner.add_found(as_whole));
    let entry = super::super::extents::files::found_at(&rig.config.path, &hex).unwrap();
    assert!(!again.inner.add_extents(entry));
    let entry = super::super::extents::files::found_at(&rig.config.path, &hex).unwrap();
    locked(&again.inner.index).removed_since = Some([hex.clone()].into());
    drop(locked(&again.inner.index).extent_drop(&hex));
    assert!(!again.inner.add_extents(entry));
    locked(&again.inner.index).removed_since = None;

    let calls = Cell::new(0);
    write_files(&rig, "cas/b/three", &pattern(21));
    let stopped = again.inner.reconcile_while(&|| {
        calls.set(calls.get() + 1);
        false
    });
    assert!(stopped.stopped);
    assert_eq!(calls.get(), 1);
    assert!(!indexed(&again, "cas/b/three"));
    assert!(locked(&again.inner.index).removed_since.is_none());
    let once = Cell::new(0);
    let late = again.inner.reconcile_while(&|| {
        once.set(once.get() + 1);
        once.get() <= 1
    });
    assert!(late.stopped);

    let holder = rig.locked();
    let reader = rig.locked();
    assert_eq!(reader.mode(), Mode::ReadOnly);
    assert_eq!(reader.inner.reconcile(), Reconciled::default());
    drop(holder);
}

/// Asserts that a start after a fill that the saved index does not hold reads the directory (the
/// fill changed `.stage/`), and that a start with no fill since loads it: the first finds every
/// object checked, the second finds them loaded and unchecked, with the check due.
#[tokio::test]
async fn a_start_after_a_fill_since_the_write_reads_the_directory() {
    let rig = Rig::new("tscache-reconcile-stale");
    keep(&rig, &rig.cache, "cas/b/one", &pattern(30)).await;
    until("the stage is empty", || rig.staged_files() == 0).await;
    // `.stage/` is given a time long past before the file is written with its stamp: the fill
    // below gives it another, however coarse the system's times.
    let stage = std::fs::File::open(rig.config.path.join(".stage")).unwrap();
    stage
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    save(&rig, &rig.cache).await;
    keep(&rig, &rig.cache, "cas/b/two", &pattern(30)).await;
    until("the stage is empty", || rig.staged_files() == 0).await;
    let scanned = rig.reopen();
    assert_eq!(scanned.held().1, 2);
    assert!(locked(&scanned.inner.index).unverified_names().is_empty());
    assert!(!scanned.inner.reconcile_due.load(Ordering::SeqCst));
    scanned.tick().unwrap();
    let loaded = rig.reopen();
    assert_eq!(locked(&loaded.inner.index).unverified_names().len(), 2);
    assert!(loaded.inner.reconcile_due.load(Ordering::SeqCst));
}

/// Asserts that the hold of the lock writes the saved index when it halts, as the cache gives the
/// directory up, and that a hold after a load runs the check behind the ticks.
#[tokio::test]
async fn the_hold_writes_the_index_at_its_end_and_runs_the_check_after_a_load() {
    let rig = Rig::new("tscache-reconcile-hold");
    keep(&rig, &rig.cache, "cas/b/one", &pattern(30)).await;
    until("the stage is empty", || rig.staged_files() == 0).await;
    // The runtime's clock is moved by the test from here: the waits of the hold pass at once.
    tokio::time::pause();
    let halt = Arc::new(Notify::new());
    halt.notify_one();
    rig.cache.hold(Duration::from_secs(1), halt).await;
    assert!(rig.config.path.join(INDEX).is_file());
    write_files(&rig, "cas/b/two", &pattern(20));
    let again = rig.reopen();
    let halt = Arc::new(Notify::new());
    let holding = {
        let (again, halt) = (again.clone(), halt.clone());
        tokio::spawn(async move { again.hold(Duration::from_secs(1), halt).await })
    };
    // The paused clock is moved at each turn: the hold's first tick is after its interval.
    wait_advancing("the check ran", Duration::from_millis(100), || {
        indexed(&again, "cas/b/two")
    })
    .await;
    assert!(!again.inner.reconcile_due.load(Ordering::SeqCst));
    halt.notify_one();
    holding.await.unwrap();
}

/// Asserts that a successor that waited for the lock loads the saved index its predecessor wrote
/// at the end of its writes in the hand-over, and serves its objects as hits once checked; and
/// that the predecessor writes the file once only, not at the second wait for its writes.
#[tokio::test]
async fn a_take_of_the_write_role_loads_the_index_the_holder_wrote() {
    let rig = Rig::new("tscache-reconcile-take");
    let holder = rig.locked();
    let successor = rig.locked();
    assert_eq!(successor.mode(), Mode::ReadOnly);
    keep(&rig, &holder, "cas/b/one", &pattern(30)).await;
    until("the stage is empty", || rig.staged_files() == 0).await;
    let (path, fd) = holder.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    holder.hand_writes();
    holder.writes_ended().await;
    let index = rig.config.path.join(INDEX);
    let written = std::fs::read(&index).unwrap();
    // The writes are waited for again when the successor is gone: the file is not written again,
    // as the directory may be the successor's by then.
    std::fs::remove_file(&index).unwrap();
    holder.writes_ended().await;
    assert!(!index.exists());
    std::fs::write(&index, written).unwrap();
    drop(holder);
    assert_eq!(successor.take_handed(received).unwrap(), Tick::Took);
    assert_eq!(locked(&successor.inner.index).unverified_names().len(), 1);
    assert!(successor.inner.reconcile_due.load(Ordering::SeqCst));
    assert!(successor.last_take().is_none());
    let gets = rig.calls(Op::Get);
    assert_eq!(successor.get("cas/b/one", None).await.unwrap(), pattern(30));
    assert_eq!(rig.calls(Op::Get), gets);
}

/// Asserts (T13) that a take that loads the saved index removes the files of the names a delete
/// through the read-only cache noted, and leaves them out; and that a take of more noted names
/// than the cache remembers removes every object and the saved index itself.
#[tokio::test]
async fn a_take_that_loads_the_index_removes_the_names_deleted_meanwhile() {
    let rig = Rig::writing("tscache-reconcile-forget");
    keep(&rig, &rig.cache, "cas/b/one", &pattern(30)).await;
    keep(&rig, &rig.cache, "cas/b/two", &pattern(31)).await;
    save(&rig, &rig.cache).await;
    let holder = rig.locked();
    let reader = rig.locked();
    reader.delete("cas/b/one").await.unwrap();
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert!(!indexed(&reader, "cas/b/one"));
    assert!(!rig.has_file("cas/b/one"));
    assert!(indexed(&reader, "cas/b/two"));
    drop(reader);

    let rig = Rig::with("tscache-reconcile-overflow", |config| {
        config.write_through = true;
        config.forget_limit = 1;
    });
    keep(&rig, &rig.cache, "cas/b/one", &pattern(30)).await;
    keep(&rig, &rig.cache, "cas/b/two", &pattern(31)).await;
    keep(&rig, &rig.cache, "cas/b/three", &pattern(32)).await;
    save(&rig, &rig.cache).await;
    let holder = rig.locked();
    let reader = rig.locked();
    reader.delete("cas/b/one").await.unwrap();
    reader.delete("cas/b/two").await.unwrap();
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert_eq!(reader.held().1, 0);
    assert!(!rig.has_file("cas/b/three"));
    assert!(!rig.config.path.join(INDEX).exists());
}
