//! The directory backend syncs the directory it changed before a call that changes it returns.
//! The syncing is replaced by a recorder that looks at the directory at the moment it is asked
//! to sync, so the tests see what the directory held then and whether the call had returned: no
//! power is lost and no time is measured.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{StreamExt, stream};
use tierstore_testkit::dir::TestDir;

use crate::{Backend, DirBackend, Error, PartBody, PutClaim};

use super::{SyncDir, TAG_LEN};

/// What the directory held when it was synced.
struct Seen {
    dir: PathBuf,
    names: Vec<String>,
    /// The bytes of the watched file, if it existed.
    watched: Option<Vec<u8>>,
}

/// Records each sync with what the directory held at that moment, fails them while `fails` is
/// set, and makes the directory `lock` read-only when it is asked to sync it, if there is one.
struct Recorder {
    seen: Arc<Mutex<Vec<Seen>>>,
    watch: Option<PathBuf>,
    fails: Arc<AtomicBool>,
    lock: Option<PathBuf>,
}

impl SyncDir for Recorder {
    fn sync_dir(&self, dir: &Path) -> std::io::Result<()> {
        let mut names: Vec<String> = std::fs::read_dir(dir)?
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let watched = self
            .watch
            .as_ref()
            .and_then(|path| std::fs::read(path).ok());
        let dir = dir.to_owned();
        self.seen.lock().unwrap().push(Seen {
            dir,
            names,
            watched,
        });
        if let Some(lock) = &self.lock {
            std::fs::set_permissions(lock, Permissions::from_mode(0o500))?;
        }
        if self.fails.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("the disk refused the sync"));
        }
        Ok(())
    }
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// A backend over a new directory that syncs with a recorder, which also reads the file `watch`
/// (a name in the directory) at each sync.
fn recorded(watch: Option<&str>, fails: bool) -> (TestDir, DirBackend, Log) {
    let (dir, backend, seen, _) = switched(watch, fails, false);
    (dir, backend, seen)
}

/// The same, with the switch that sets whether the syncs fail, and with the directory made
/// read-only at its first sync if `lock`.
fn switched(
    watch: Option<&str>,
    fails: bool,
    lock: bool,
) -> (TestDir, DirBackend, Log, Arc<AtomicBool>) {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-dirsync");
    let seen = Log::default();
    let switch = Arc::new(AtomicBool::new(fails));
    let recorder = Recorder {
        seen: Arc::clone(&seen),
        watch: watch.map(|name| dir.path().join(name)),
        fails: Arc::clone(&switch),
        lock: lock.then(|| dir.path().to_owned()),
    };
    let backend = DirBackend::open_with(dir.path().to_owned(), Arc::new(recorder)).unwrap();
    (dir, backend, seen, switch)
}

fn body(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

fn part(text: &'static str) -> PartBody<'static> {
    stream::iter(vec![Ok(body(text))]).boxed()
}

fn count(seen: &Log) -> usize {
    seen.lock().unwrap().len()
}

/// Asserts that a create-only put syncs the directory once, after the name is linked and the
/// temporary file is gone, and that a put refused because the name is taken syncs nothing.
/// It would catch a put that acks with the directory unsynced, and one that syncs the directory
/// before it links (the sync would then see no name).
#[tokio::test]
async fn a_put_syncs_the_directory_after_the_name_is_linked() {
    let (dir, backend, seen) = recorded(None, false);
    backend.put("k", body("one")).await.unwrap();
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].dir, dir.path());
        assert_eq!(seen[0].names, [".uploads".to_owned(), "k".to_owned()]);
    }
    let again = backend.put("k", body("two")).await;
    assert!(matches!(again, Err(Error::AlreadyExists(_))));
    assert_eq!(count(&seen), 1);
}

/// Asserts that a replacement with a matching tag syncs the directory after the new body is
/// renamed over the name, and that one with a stale tag syncs nothing. It would catch a
/// replacement that acks with the rename unsynced, and one that syncs before the rename (the
/// recorder would read the old body).
#[tokio::test]
async fn a_replacement_syncs_the_directory_after_the_new_body_is_in_place() {
    let (dir, backend, seen) = recorded(Some("k"), false);
    backend.put("k", body("old")).await.unwrap();
    let tag = backend.head("k").await.unwrap().tag;
    backend.put_if_match("k", body("new"), &tag).await.unwrap();
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].dir, dir.path());
        let watched = seen[1].watched.as_ref().unwrap();
        assert_eq!(watched.len(), TAG_LEN + 3);
        assert!(watched.ends_with(b"new"));
    }
    let stale = backend.put_if_match("k", body("newer"), &tag).await;
    assert!(matches!(stale, Err(Error::PreconditionFailed(_))));
    assert_eq!(count(&seen), 2);
}

/// Asserts that a plain put of a key that exists syncs the directory after the new body is renamed
/// over the name, so that the sync sees the new body in the file and no temporary file; and that
/// one whose sync fails is an error with the new body in place (the old one is gone and cannot be
/// put back), which a read then gives.
#[tokio::test]
async fn a_plain_put_syncs_the_directory_after_the_new_body_is_in_place() {
    let (dir, backend, seen, switch) = switched(Some("k"), false, false);
    backend.put("k", body("old")).await.unwrap();
    let claim = PutClaim::default();
    let put = backend.put_stream_replacing("k", None, part("new"), &claim);
    put.await.unwrap();
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].dir, dir.path());
        assert_eq!(seen[1].names, [".uploads".to_owned(), "k".to_owned()]);
        let watched = seen[1].watched.as_ref().unwrap();
        assert_eq!(watched.len(), TAG_LEN + 3);
        assert!(watched.ends_with(b"new"));
    }
    switch.store(true, Ordering::SeqCst);
    let unsynced = backend.put_stream_replacing("k", None, part("last"), &claim);
    assert!(matches!(unsynced.await, Err(Error::Other(_))));
    assert_eq!(count(&seen), 3);
    assert_eq!(backend.get("k", None).await, Ok(body("last")));
}

/// Asserts that a delete syncs the directory after the name is gone, and that deleting a key
/// that is absent syncs nothing. It would catch a delete that acks with the removal unsynced
/// (the object could come back after a power loss), and one that syncs before it removes.
#[tokio::test]
async fn a_delete_syncs_the_directory_after_the_name_is_removed() {
    let (dir, backend, seen) = recorded(None, false);
    backend.put("k", body("one")).await.unwrap();
    backend.delete("k").await.unwrap();
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].dir, dir.path());
        assert_eq!(seen[1].names, [".uploads".to_owned()]);
    }
    backend.delete("k").await.unwrap();
    assert_eq!(count(&seen), 2);
}

/// Asserts that a conditional delete syncs the directory after the name is gone, and that one
/// refused for its tag, or for an absent key, syncs nothing.
#[tokio::test]
async fn a_conditional_delete_syncs_the_directory_after_the_name_is_removed() {
    let (dir, backend, seen) = recorded(None, false);
    backend.put("k", body("one")).await.unwrap();
    let tag = backend.head("k").await.unwrap().tag;
    let wrong = backend.delete_if_match("k", "not-the-tag").await;
    assert!(matches!(wrong, Err(Error::PreconditionFailed(_))));
    let absent = backend.delete_if_match("other", &tag).await;
    assert!(matches!(absent, Err(Error::NotFound(_))));
    assert_eq!(count(&seen), 1);
    backend.delete_if_match("k", &tag).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].dir, dir.path());
    assert_eq!(seen[1].names, [".uploads".to_owned()]);
}

/// Asserts that a conditional delete whose directory sync fails is an error, and that the object
/// is gone all the same (the removal cannot be undone), so a retry reads `NotFound`.
#[tokio::test]
async fn a_conditional_delete_whose_sync_fails_is_an_error_and_the_object_is_gone() {
    let (_dir, backend, _seen, switch) = switched(None, false, false);
    backend.put("k", body("one")).await.unwrap();
    let tag = backend.head("k").await.unwrap().tag;
    switch.store(true, Ordering::SeqCst);
    let deleted = backend.delete_if_match("k", &tag).await;
    assert!(matches!(deleted, Err(Error::Other(_))));
    assert!(matches!(backend.head("k").await, Err(Error::NotFound(_))));
    let again = backend.delete_if_match("k", &tag).await;
    assert!(matches!(again, Err(Error::NotFound(_))));
}

/// Asserts that placing a part syncs the upload's directory after the part has its name, and that
/// the completion syncs the bucket's directory after the object is linked. It would catch a part
/// or a completion that acks with its name unsynced.
#[tokio::test]
async fn a_part_and_a_completion_sync_the_directory_they_changed() {
    let (dir, backend, seen) = recorded(None, false);
    let id = backend.create_upload("k").await.unwrap();
    let tag = backend.upload_part("k", &id, 1, part("abc")).await.unwrap();
    let upload = dir.path().join(".uploads").join(&id);
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].dir, upload);
        assert!(seen[0].names.contains(&format!("00001-{tag}")));
    }
    backend
        .complete_upload("k", &id, &[(1, tag)])
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].dir, dir.path());
    assert!(seen[1].names.contains(&"k".to_owned()));
}

/// Asserts that when the directory cannot be synced no call that changes the directory returns
/// success: the put, the replacement, the delete and the part each fail. It would catch a sync
/// whose error is dropped, which acks a change the disk did not take. A replacement or a delete
/// cannot be undone, so their change stays visible.
#[tokio::test]
async fn a_directory_that_cannot_be_synced_fails_the_call() {
    let (_dir, backend, _seen, switch) = switched(None, false, false);
    backend.put("k", body("one")).await.unwrap();
    let tag = backend.head("k").await.unwrap().tag;
    switch.store(true, Ordering::SeqCst);
    let replaced = backend.put_if_match("k", body("two"), &tag).await;
    assert!(matches!(replaced, Err(Error::Other(_))));
    assert_eq!(backend.get("k", None).await.unwrap(), body("two"));
    let deleted = backend.delete("k").await;
    assert!(matches!(deleted, Err(Error::Other(_))));
    assert!(matches!(backend.head("k").await, Err(Error::NotFound(_))));
    let id = backend.create_upload("j").await.unwrap();
    let placed = backend.upload_part("j", &id, 1, part("abc")).await;
    assert!(matches!(placed, Err(Error::Other(_))));
}

/// Asserts that a streamed put syncs the directory once the name is linked, and that when that
/// sync fails it leaves no name and the retry succeeds. It would catch a streamed path that
/// links without syncing the directory, or one that keeps the name after the error.
#[tokio::test]
async fn a_streamed_put_syncs_the_directory_and_undoes_the_name_when_it_fails() {
    let (dir, backend, seen, switch) = switched(None, false, false);
    backend.put_stream("k", None, part("abc")).await.unwrap();
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].dir, dir.path());
        assert!(seen[0].names.contains(&"k".to_owned()));
    }
    switch.store(true, Ordering::SeqCst);
    let failed = backend.put_stream("j", None, part("abc")).await;
    assert!(matches!(failed, Err(Error::Other(_))));
    assert!(matches!(backend.head("j").await, Err(Error::NotFound(_))));
    switch.store(false, Ordering::SeqCst);
    backend.put_stream("j", None, part("abc")).await.unwrap();
    assert_eq!(backend.get("j", None).await.unwrap(), body("abc"));
}

/// Asserts that a create-only put whose directory sync fails after the link leaves no name, so
/// the object is never visible and unacknowledged, and that the retry succeeds once the sync
/// does. It would catch a put that returns the error and leaves the name, which makes the retry
/// fail with `AlreadyExists` for an object nobody was told was stored.
#[tokio::test]
async fn a_put_whose_sync_fails_leaves_no_name_and_a_retry_succeeds() {
    let (dir, backend, _seen, switch) = switched(None, true, false);
    let put = backend.put("k", body("one")).await;
    assert!(matches!(put, Err(Error::Other(_))));
    assert!(matches!(backend.head("k").await, Err(Error::NotFound(_))));
    let mut names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [".uploads".to_owned()]);
    switch.store(false, Ordering::SeqCst);
    backend.put("k", body("one")).await.unwrap();
    assert_eq!(backend.get("k", None).await.unwrap(), body("one"));
}

/// Asserts the same of the completion of an upload: it fails, leaves no object, keeps the
/// upload, and the completion succeeds once the sync does. The part is put in place by hand,
/// since placing it through the backend would fail the same sync first.
#[tokio::test]
async fn a_completion_whose_sync_fails_leaves_no_name_and_a_retry_succeeds() {
    let (dir, backend, _seen, switch) = switched(None, true, false);
    let id = backend.create_upload("k").await.unwrap();
    let upload = dir.path().join(".uploads").join(&id);
    let tag = "0".repeat(2 * TAG_LEN);
    std::fs::write(upload.join(format!("00001-{tag}")), b"abc").unwrap();
    let parts = [(1, tag)];
    let done = backend.complete_upload("k", &id, &parts).await;
    assert!(matches!(done, Err(Error::Other(_))));
    assert!(matches!(backend.head("k").await, Err(Error::NotFound(_))));
    assert!(upload.exists());
    switch.store(false, Ordering::SeqCst);
    backend.complete_upload("k", &id, &parts).await.unwrap();
    assert_eq!(backend.get("k", None).await.unwrap(), body("abc"));
}

/// Asserts that when the directory sync fails and the name cannot be removed either, the error
/// says that the name may exist without being durable. The directory is made read-only by the
/// recorder at the sync, so that the removal is refused.
#[tokio::test]
async fn a_name_that_cannot_be_removed_after_a_failed_sync_is_reported() {
    let (dir, backend, _seen, _switch) = switched(None, true, true);
    let put = backend.put("k", body("one")).await;
    let _ = std::fs::set_permissions(dir.path(), Permissions::from_mode(0o700));
    let Err(Error::Other(text)) = put else {
        panic!("expected an error that says the name may exist");
    };
    assert!(text.contains("may exist without being durable"), "{text}");
}

/// Asserts that the real sync of a directory succeeds on a directory and fails on one that is
/// absent.
#[tokio::test]
async fn the_real_sync_of_a_directory_succeeds_and_of_a_missing_one_fails() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-fsync");
    super::FsyncDir.sync_dir(dir.path()).unwrap();
    let missing = dir.path().join("absent");
    assert!(super::FsyncDir.sync_dir(&missing).is_err());
}

/// The directories that were synced, in order.
fn synced(seen: &Log) -> Vec<PathBuf> {
    let seen = seen.lock().unwrap();
    seen.iter().map(|seen| seen.dir.clone()).collect()
}

/// Asserts that a call that changes a key under `_entries/` syncs the subdirectory that holds its
/// file and not the root, whether it is a put, a replacement, a conditional delete or a delete,
/// and that the root is synced too, once, by the first write of an entry through this backend.
#[tokio::test]
async fn a_change_of_an_entry_syncs_the_subdirectory_and_the_root_once() {
    let (dir, backend, seen) = recorded(None, false);
    let inside = dir.path().join(".entries");

    backend.put("_entries/a", body("one")).await.unwrap();
    assert_eq!(synced(&seen), [dir.path().to_owned(), inside.clone()]);
    let tag = backend.put_tagged("_entries/b", body("two")).await.unwrap();
    let tag = backend.put_if_match("_entries/b", body("three"), &tag);
    let tag = tag.await.unwrap();
    backend.delete_if_match("_entries/b", &tag).await.unwrap();
    backend.delete("_entries/a").await.unwrap();

    let mut expected = vec![dir.path().to_owned()];
    expected.extend(std::iter::repeat_n(inside, 5));
    assert_eq!(synced(&seen), expected);
}

/// Asserts that a put that makes the subdirectory of `_entries/` fails, and leaves no object and
/// no temporary file, when the sync of the root that makes the new subdirectory durable fails.
#[tokio::test]
async fn an_entry_put_fails_when_the_sync_of_the_new_subdirectory_fails() {
    let (dir, backend, _seen) = recorded(None, true);
    let refused = backend.put("_entries/a", body("one")).await;
    assert!(matches!(refused, Err(Error::Other(_))));
    let listed = backend.list("_entries/").await.unwrap();
    assert!(listed.is_empty());
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [".entries", ".uploads"]);
}

/// Asserts that after a failed sync of the root, which leaves the subdirectory made, the retry of
/// the put syncs the root again before it is acknowledged, and a later write does not.
#[tokio::test]
async fn a_retry_after_a_failed_root_sync_syncs_the_root_again() {
    let (dir, backend, seen, switch) = switched(None, true, false);
    let inside = dir.path().join(".entries");
    let refused = backend.put("_entries/a", body("one")).await;
    assert!(matches!(refused, Err(Error::Other(_))));
    switch.store(false, Ordering::SeqCst);

    backend.put("_entries/a", body("one")).await.unwrap();
    backend.put("_entries/b", body("two")).await.unwrap();

    let root = dir.path().to_owned();
    assert_eq!(synced(&seen), [root.clone(), root, inside.clone(), inside]);
}

/// Asserts that a backend that did not make the subdirectory (another process did) still syncs
/// the root before it acknowledges its first entry write, and only that one.
#[tokio::test]
async fn a_writer_that_did_not_make_the_subdirectory_syncs_the_root_first() {
    let (dir, backend, seen) = recorded(None, false);
    let inside = dir.path().join(".entries");
    std::fs::create_dir(&inside).unwrap();

    backend.put("_entries/a", body("one")).await.unwrap();
    backend.put("_entries/b", body("two")).await.unwrap();

    let root = dir.path().to_owned();
    assert_eq!(synced(&seen), [root, inside.clone(), inside]);
}

/// Asserts that a replacement of a key the previous release made as a file of the root writes that
/// file in place and syncs the root it is in (after the sync of the root that the first entry
/// write of a backend makes), with the new body in the file, and makes no file in the subdirectory.
#[tokio::test]
async fn a_replacement_of_a_root_file_syncs_the_root_holding_the_new_body() {
    let (dir, backend, seen) = recorded(Some("_entries~old"), false);
    let tag = super::sha256(b"shipped");
    let mut file = tag.to_vec();
    file.extend_from_slice(b"shipped");
    std::fs::write(dir.path().join("_entries~old"), file).unwrap();

    let tag = hex::encode(tag);
    backend
        .put_if_match("_entries/old", body("newer"), &tag)
        .await
        .unwrap();

    let root = dir.path().to_owned();
    assert_eq!(synced(&seen), [root.clone(), root]);
    let seen = seen.lock().unwrap();
    let watched = seen[1].watched.as_ref().unwrap();
    assert_eq!(watched.len(), TAG_LEN + 5);
    assert!(watched.ends_with(b"newer"));
    assert!(!seen[1].names.contains(&"old".to_owned()));
}
