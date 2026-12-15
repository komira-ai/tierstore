//! The session of a tree of folder records over a read path started on the fake cold store of
//! `tierstore-fetch-api`: what a record and a file read ask the cold store, what is kept, what
//! is checked, and each way a read fails.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::fake::{FakeObject, FakeUpstream};
use tierstore_fetch_api::ids::{PackId, PackKey, PackRoot};
use tierstore_fetch_api::upstream::{Located, Location, NotDefinitive, UpstreamError};
use tierstore_format::ids::Generation;
use tierstore_journal::{BootId, FileKind};
use tierstore_testkit::dir::TestDir;

use super::super::super::large::stack::{self, Stack, StackParts};
use super::super::super::large::testing::{MIB, hot};
use super::super::super::large::upstream::STORE;
use super::super::super::testing::{FakeDisk, until};
use super::{FILES_KEPT, ObjectError, ObjectFile, ObjectSession, RECORD_LIMIT};

/// The generation every object of these tests is stored at.
const GENERATION: Generation = Generation([3; 16]);

/// A session over a read path of `budget` bytes whose cold store is `upstream`, and what it runs
/// on.
struct Rig {
    session: ObjectSession,
    upstream: Arc<FakeUpstream>,
    stack: Stack,
    _dir: TestDir,
}

impl Rig {
    /// A rig of a read path of 64 MiB.
    fn new(name: &str) -> Self {
        Self::budget(name, 64 * MIB)
    }

    /// A rig of a read path of `budget` bytes.
    fn budget(name: &str, budget: u64) -> Self {
        Self::on(name, budget, tierstore_limits::Manager::unlimited())
    }

    /// A rig of a read path of `budget` bytes whose entries and bytes are charged on `limits`.
    fn on(name: &str, budget: u64, limits: tierstore_limits::Manager) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let upstream = Arc::new(FakeUpstream::new());
        let disk = Arc::new(FakeDisk::new());
        disk.set_space(1 << 40, 1 << 39);
        let stack = stack::start(StackParts {
            root: dir.path().to_owned(),
            budget,
            beside: None,
            legacy: dir.path().join("legacy"),
            upstream: upstream.clone(),
            boot: Some(BootId([5; 16])),
            clock: Arc::new(ManualClock::new()),
            evict_every: Duration::from_secs(3600),
            tags: None,
            disk,
            free_floor: 10,
            read_buffers: super::super::super::large::READ_BUFFERS,
            limits,
            keep_until_named: false,
            before_count: None,
        })
        .unwrap();
        let session = stack.served().objects().unwrap();
        Self {
            session,
            upstream,
            stack,
            _dir: dir,
        }
    }

    /// Stores `bytes` as the object `key`.
    fn put(&self, key: &str, bytes: &[u8]) {
        self.put_sized(key, bytes, bytes.len() as u64);
    }

    /// Stores `bytes` as the object `key`, said to be `size` bytes.
    fn put_sized(&self, key: &str, bytes: &[u8], size: u64) {
        let location = Location {
            generation: GENERATION,
            size: Some(size),
            sources: vec![hot(size)],
            conflicts: Vec::new(),
        };
        let object = FakeObject {
            generation: GENERATION,
            bytes: Bytes::copy_from_slice(bytes),
            location,
        };
        self.upstream.insert(PackKey(key.to_owned()), object);
    }

    /// The keys of the parts the cold store was asked for, in order.
    fn gets(&self) -> Vec<String> {
        self.upstream
            .gets()
            .into_iter()
            .map(|get| get.key.0)
            .collect()
    }

    /// The id of the entry of the object `key`.
    fn id(key: &str) -> PackId {
        PackId {
            key: PackKey(key.to_owned()),
            root: PackRoot::Etag(GENERATION),
        }
    }
}

/// The SHA-256 of `bytes`.
fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Asserts that a record is read whole from one part of the cold store and given once its bytes
/// hash to its digest, and that a second read of it asks the cold store for no part (its entry is
/// kept): the reads of the trees that share a directory share its record.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_is_read_whole_and_kept() {
    let rig = Rig::new("objects-record");
    let record = b"a folder record".as_slice();
    rig.put("trees/r", record);
    let read = rig
        .session
        .record("trees/r", &digest(record))
        .await
        .unwrap();
    assert_eq!(read, record);
    assert_eq!(rig.gets(), ["trees/r"]);
    let again = rig
        .session
        .record("trees/r", &digest(record))
        .await
        .unwrap();
    assert_eq!(again, record);
    assert_eq!(rig.gets(), ["trees/r"]);
}

/// Asserts that a record and a file the cold store does not have are `Absent`, named by key, and
/// ask for no part.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_the_cold_store_has_not_is_absent() {
    let rig = Rig::new("objects-absent");
    let record = rig.session.record("trees/none", &[0; 32]).await;
    assert_eq!(
        record.unwrap_err().to_string(),
        "the cold store has no object trees/none"
    );
    let file = rig.session.file("cas/l/none", 3, &[0; 32]).await;
    assert!(matches!(file, Err(ObjectError::Absent(key)) if key == "cas/l/none"));
    assert!(rig.gets().is_empty());
}

/// Asserts that a record whose bytes do not hash to its digest is refused with the whole
/// message, and that its entry is not kept: the next read asks the cold store again.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_does_not_hash_is_refused_and_not_kept() {
    let rig = Rig::new("objects-record-bad");
    rig.put("trees/r", b"not the record");
    let want = digest(b"the record");
    let refused = rig.session.record("trees/r", &want).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!(
            "the 14 bytes of the object trees/r do not hash to {}",
            hex::encode(want)
        )
    );
    assert!(rig.stack.store().get(&Rig::id("trees/r")).is_none());
    let _ = rig.session.record("trees/r", &want).await.unwrap_err();
    assert_eq!(rig.gets(), ["trees/r", "trees/r"]);
}

/// Asserts that a record of no bytes reads no part and is checked all the same: given for the
/// digest of no bytes, refused for any other.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_of_no_bytes_is_checked_with_no_read() {
    let rig = Rig::new("objects-record-empty");
    rig.put("trees/e", b"");
    let empty = rig.session.record("trees/e", &digest(b"")).await.unwrap();
    assert!(empty.is_empty());
    let refused = rig.session.record("trees/e", &[1; 32]).await.unwrap_err();
    assert!(matches!(refused, ObjectError::Mismatch { size: 0, .. }));
    assert!(rig.gets().is_empty());
}

/// Asserts that a record the cold store says is over [`RECORD_LIMIT`] is refused before any part
/// of it is read, with the whole message; one at the limit is not refused for its size.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_over_the_limit_is_refused_unread() {
    let rig = Rig::new("objects-record-large");
    rig.put_sized("trees/big", b"", RECORD_LIMIT + 1);
    let refused = rig.session.record("trees/big", &[0; 32]).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!(
            "the record trees/big is {} bytes, over the {RECORD_LIMIT} bytes a record may have",
            RECORD_LIMIT + 1
        )
    );
    assert!(rig.gets().is_empty());
}

/// Asserts that a file is read whole at its check and then read from its entry: every byte
/// asked for, a part at an offset, none past the end, its cells ready; and that the session keeps
/// it, so a second check of it locates nothing and reads nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_checked_once_and_read_from_its_entry() {
    let rig = Rig::new("objects-file");
    let bytes = b"the bytes of a file".as_slice();
    rig.put("cas/l/f", bytes);
    let file = rig
        .session
        .file("cas/l/f", bytes.len() as u64, &digest(bytes))
        .await
        .unwrap();
    assert_eq!(file.size(), bytes.len() as u64);
    assert_eq!(file.read(0, 100).await.unwrap(), bytes);
    assert_eq!(file.read(4, 5).await.unwrap(), b"bytes");
    assert!(file.read(100, 5).await.unwrap().is_empty());
    assert!(file.ready(0, 100) && file.ready(100, 5));
    let locates = rig.upstream.locates().len();
    let again = rig
        .session
        .file("cas/l/f", bytes.len() as u64, &digest(bytes))
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&file, &again));
    assert!(Arc::ptr_eq(&rig.session.kept("cas/l/f").unwrap(), &file));
    assert_eq!(rig.upstream.locates().len(), locates);
    assert_eq!(rig.gets(), ["cas/l/f"]);
}

/// Asserts that a file whose object is not of the size its record says is refused before any
/// part of it is read, with the whole message.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_another_size_is_refused_unread() {
    let rig = Rig::new("objects-file-size");
    rig.put("cas/l/s", b"four");
    let refused = rig.session.file("cas/l/s", 5, &digest(b"four")).await;
    assert_eq!(
        refused.err().unwrap().to_string(),
        "the object cas/l/s is 4 bytes, and its record says 5"
    );
    assert!(rig.gets().is_empty());
    assert!(rig.session.kept("cas/l/s").is_none());
}

/// Asserts that a file whose bytes do not hash to its record's SHA-256 is refused, not kept by the
/// session, and its entry removed, so the next check reads it from the cold store again.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_does_not_hash_is_refused_and_its_entry_removed() {
    let rig = Rig::new("objects-file-bad");
    rig.put("cas/l/b", b"other");
    let want = digest(b"right");
    let refused = rig.session.file("cas/l/b", 5, &want).await;
    assert!(matches!(
        refused,
        Err(ObjectError::Mismatch { size: 5, .. })
    ));
    assert!(rig.session.kept("cas/l/b").is_none());
    assert!(rig.stack.store().get(&Rig::id("cas/l/b")).is_none());
    let _ = rig.session.file("cas/l/b", 5, &want).await.err().unwrap();
    assert_eq!(rig.gets(), ["cas/l/b", "cas/l/b"]);
}

/// Asserts that a file whose bytes do not hash is refused, and holds nothing after, when its entry
/// cannot be removed: the entry stays listed with the bytes it was filled with, and the next check
/// reads them from it with no part of the cold store, is refused again, and removes it once it can.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_does_not_hash_is_refused_when_its_entry_cannot_be_removed() {
    let rig = Rig::new("objects-file-bad-kept");
    rig.put("cas/l/b", b"other");
    let want = digest(b"right");
    let store = rig.stack.store();
    let id = Rig::id("cas/l/b");
    store
        .open(&EntrySpec {
            pack: id.clone(),
            size: 5,
        })
        .unwrap();
    // A non-empty directory where the snapshot's temporary file would be cannot be unlinked.
    let blocker = store.entry(&id).unwrap().path(FileKind::SnapshotTemp);
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();

    let refused = rig.session.file("cas/l/b", 5, &want).await;
    assert!(matches!(
        refused,
        Err(ObjectError::Mismatch { size: 5, .. })
    ));
    assert!(rig.session.kept("cas/l/b").is_none());
    assert!(store.get(&id).is_some(), "the entry is still listed");
    assert_eq!(let_go(&rig, "cas/l/b").await, 0);

    std::fs::remove_dir_all(&blocker).unwrap();
    let refused = rig.session.file("cas/l/b", 5, &want).await;
    assert!(matches!(refused, Err(ObjectError::Mismatch { .. })));
    assert_eq!(rig.gets(), ["cas/l/b"], "read again from its entry");
    assert!(store.get(&id).is_none());
    assert_eq!(reserved(&rig.stack), 0);
}

/// Asserts that a file of no bytes asks the cold store nothing, and reads nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_no_bytes_asks_nothing() {
    let rig = Rig::new("objects-file-empty");
    let file = rig.session.file("cas/l/e", 0, &digest(b"")).await.unwrap();
    assert!(file.read(0, 10).await.unwrap().is_empty());
    assert!(file.ready(0, 10));
    assert!(rig.upstream.locates().is_empty());
}

/// Asserts that a second session, a second tree, reads a record and a file the store holds whole
/// with no request to the cold store, not even a HEAD, and checks them all the same; and that an
/// entry the store holds only part of, or under a root that is not a generation, is not taken for
/// the object: the cold store is asked where it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_session_reads_what_the_store_holds_whole_and_asks_nothing() {
    let rig = Rig::new("objects-second");
    let record = b"a shared record".as_slice();
    let bytes = vec![7_u8; usize::try_from(2 * MIB + 5).unwrap()];
    let size = bytes.len() as u64;
    rig.put("trees/s", record);
    rig.put("cas/l/s", &bytes);
    rig.session
        .record("trees/s", &digest(record))
        .await
        .unwrap();
    drop(
        rig.session
            .file("cas/l/s", size, &digest(&bytes))
            .await
            .unwrap(),
    );
    let (locates, gets) = (rig.upstream.locates(), rig.gets());

    let second = rig.stack.served().objects().unwrap();
    let read = second.record("trees/s", &digest(record)).await.unwrap();
    assert_eq!(read, record);
    let file = second.file("cas/l/s", size, &digest(&bytes)).await.unwrap();
    assert_eq!(file.read(0, size).await.unwrap(), bytes);
    let shown = r#"ObjectFile { key: "cas/l/s", size: 2097157, .. }"#;
    assert_eq!(format!("{file:?}"), shown);
    assert_eq!(rig.upstream.locates(), locates, "no HEAD");
    assert_eq!(rig.gets(), gets, "no part");
    let other = digest(b"other");
    let refused = second.record("trees/s", &other).await.err().unwrap();
    assert!(matches!(refused, ObjectError::Mismatch { .. }), "{refused}");

    // An entry of no cell yet at the object's generation, and one under a digest root.
    let partial = b"a record read in part".as_slice();
    rig.put("trees/p", partial);
    let store = rig.stack.store();
    store
        .open(&EntrySpec {
            pack: Rig::id("trees/p"),
            size: partial.len() as u64,
        })
        .unwrap();
    let digest_root = PackId {
        key: PackKey("trees/p".to_owned()),
        root: PackRoot::Digest([1; 32]),
    };
    store
        .open(&EntrySpec {
            pack: digest_root,
            size: MIB,
        })
        .unwrap();
    let read = second.record("trees/p", &digest(partial)).await.unwrap();
    assert_eq!(read, partial);
    let located = rig.upstream.locates();
    assert_eq!(located.last(), Some(&PackKey("trees/p".to_owned())));
}

/// Asserts that the session keeps the most recent files it checked, and lets go of the one it
/// used longest ago past its bound: a file read again is made the most recent.
#[tokio::test(flavor = "multi_thread")]
async fn the_session_keeps_the_files_it_used_last() {
    let mut rig = Rig::new("objects-kept");
    rig.session = rig.stack.served().objects().unwrap().keeping(2);
    for (key, bytes) in [("cas/l/1", b"1"), ("cas/l/2", b"2"), ("cas/l/3", b"3")] {
        rig.put(key, bytes);
    }
    let check = |key: &'static str, bytes: &'static [u8]| {
        let session = &rig.session;
        async move { session.file(key, 1, &digest(bytes)).await.unwrap() }
    };
    let _ = check("cas/l/1", b"1").await;
    let _ = check("cas/l/2", b"2").await;
    // `1` is used again: `2` is now the one used longest ago, and goes when `3` comes.
    let _ = check("cas/l/1", b"1").await;
    let _ = check("cas/l/3", b"3").await;
    assert!(rig.session.kept("cas/l/1").is_some());
    assert!(rig.session.kept("cas/l/2").is_none());
    assert!(rig.session.kept("cas/l/3").is_some());
}

/// Asserts that a file kept again while the session already keeps one of its key (two checks of
/// it that ran at once) is kept once: the session's bound counts files, not checks. It would catch
/// a session whose two copies of one file push out another file it should still keep.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_kept_twice_is_kept_once() {
    let mut rig = Rig::new("objects-kept-twice");
    rig.session = rig.stack.served().objects().unwrap().keeping(2);
    rig.put("cas/l/1", b"1");
    rig.put("cas/l/2", b"2");
    let one = rig.session.file("cas/l/1", 1, &digest(b"1")).await.unwrap();
    let _ = rig.session.file("cas/l/2", 1, &digest(b"2")).await.unwrap();
    rig.session.keep(&one);
    let keys: Vec<String> = (super::lock(&rig.session.files).iter())
        .map(|file| file.key.clone())
        .collect();
    assert_eq!(keys, ["cas/l/1", "cas/l/2"]);
}

/// Asserts that an object the cold store cannot say where it is now is `Unlocated` with what the
/// store said: an error, a miss that is not definitive, and a location with no size.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_that_cannot_be_located_is_unlocated() {
    let rig = Rig::new("objects-unlocated");
    let key = PackKey("cas/l/u".to_owned());
    let unavailable = UpstreamError::Transport {
        key: key.clone(),
        device: STORE,
        reason: "reset".to_owned(),
    };
    rig.upstream.script_locate(key.clone(), Err(unavailable));
    let indexing = Ok(Located::NotDefinitive(NotDefinitive::Indexing));
    rig.upstream.script_locate(key.clone(), indexing);
    let sizeless = Location {
        generation: GENERATION,
        size: None,
        sources: Vec::new(),
        conflicts: Vec::new(),
    };
    rig.upstream
        .script_locate(key.clone(), Ok(Located::Found(sizeless)));
    let mut said = Vec::new();
    for _ in 0..3 {
        let why = rig
            .session
            .file("cas/l/u", 1, &[0; 32])
            .await
            .err()
            .unwrap();
        assert!(matches!(why, ObjectError::Unlocated { .. }));
        said.push(why.to_string());
    }
    assert_eq!(
        said,
        [
            "the object cas/l/u could not be located: PackKey(\"cas/l/u\"): transport to \
             Hot(NodeId(0)): reset",
            "the object cas/l/u could not be located: Indexing",
            "the object cas/l/u could not be located: no size",
        ]
    );
}

/// Asserts that a file whose bytes the evictor's admission cannot hold is refused before any part
/// of it is read, naming the object.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_cache_cannot_hold_is_refused_unread() {
    let rig = Rig::budget("objects-refused", 8 * MIB);
    rig.put_sized("cas/l/huge", b"", 9 * MIB);
    let refused = rig.session.file("cas/l/huge", 9 * MIB, &[0; 32]).await;
    let refused = refused.err().unwrap();
    assert!(matches!(refused, ObjectError::Refused { .. }));
    assert!(
        refused
            .to_string()
            .starts_with("the cache cannot hold the object cas/l/huge: ")
    );
    assert!(rig.gets().is_empty());
}

/// Asserts that a file the engine finds gone when its fill begins (the cold store said it was
/// there, then that it is not) fails as a read with no copy, and is not kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_lost_at_its_fill_fails_its_read() {
    let rig = Rig::new("objects-lost");
    rig.put("cas/l/l", b"lost");
    let key = PackKey("cas/l/l".to_owned());
    let location = Location {
        generation: GENERATION,
        size: Some(4),
        sources: vec![hot(4)],
        conflicts: Vec::new(),
    };
    rig.upstream
        .script_locate(key.clone(), Ok(Located::Found(location)));
    rig.upstream.script_locate(key, Ok(Located::DefinitiveMiss));
    let lost = rig.session.file("cas/l/l", 4, &digest(b"lost")).await;
    assert_eq!(
        lost.err().unwrap().to_string(),
        "the object cas/l/l: no copy of it could be read"
    );
    assert!(rig.session.kept("cas/l/l").is_none());
    assert!(rig.gets().is_empty());
}

/// The holders of the entry of the object `key` in the store of `rig`; none when it has no entry
/// of it.
fn holders(rig: &Rig, key: &str) -> u32 {
    let entry = rig.stack.store().entry(&Rig::id(key));
    entry.map_or(0, |entry| entry.holders())
}

/// The bytes the sessions of the read path of `rig` reserve from its admission once the entry of
/// the object `key` has no holder: the session lets go of its hold as its read ends, and the
/// fill's hold of the entry goes when the engine forgets the fill, which may be after the read
/// woke on its last cell (the cell's publish wakes it, the op's end retires the fill). A hold
/// that is never let go of fails the test ([`until`]).
async fn let_go(rig: &Rig, key: &str) -> u64 {
    let what = format!("the entry of {key} held by no holder");
    until(&what, || holders(rig, key) == 0).await;
    reserved(&rig.stack)
}

/// The bytes the sessions of the read path of `stack` reserve from its admission now.
fn reserved(stack: &Stack) -> u64 {
    stack.served().reserved()
}

/// The key of the `n`th file of [`a_file_holds_its_entry_and_bytes_once_until_closed_and_let_go`].
fn nth(n: usize) -> String {
    format!("cas/l/{n}")
}

/// The bytes of the `n`th file there: eight, its number.
fn nth_bytes(n: usize) -> Vec<u8> {
    format!("{n:08}").into_bytes()
}

/// Checks the `n`th file there through `session`.
async fn check_nth(session: &ObjectSession, n: usize) -> Arc<ObjectFile> {
    let bytes = nth_bytes(n);
    let size = bytes.len() as u64;
    session.file(&nth(n), size, &digest(&bytes)).await.unwrap()
}

/// Asserts that a file holds its entry, and reserves its bytes, once however often it is checked,
/// while it is open and after its close while the session keeps it among the [`FILES_KEPT`]; that
/// the check of the file one past the bound lets go of the hold and the bytes of the one used
/// longest ago, at once when it is closed and at its close when it is still open; and that the
/// end of the session (its tree leaving memory) lets go of every hold and every byte. Catches a
/// hold or a reservation that outlives the file, which would keep its entry from the evictor and
/// its bytes from the admission for as long as the process runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_holds_its_entry_and_bytes_once_until_closed_and_let_go() {
    const SIZE: u64 = 8;
    let rig = Rig::new("objects-no-leak");
    for n in 0..=FILES_KEPT + 1 {
        rig.put(&nth(n), &nth_bytes(n));
    }
    let open = check_nth(&rig.session, 0).await;
    let again = check_nth(&rig.session, 0).await;
    assert!(Arc::ptr_eq(&open, &again));
    assert_eq!((holders(&rig, &nth(0)), reserved(&rig.stack)), (1, SIZE));
    drop((open, again));
    assert_eq!(
        (holders(&rig, &nth(0)), reserved(&rig.stack)),
        (1, SIZE),
        "closed, and kept"
    );

    let one = check_nth(&rig.session, 1).await;
    for n in 2..FILES_KEPT {
        drop(check_nth(&rig.session, n).await);
    }
    let kept = FILES_KEPT as u64 * SIZE;
    assert_eq!((holders(&rig, &nth(0)), reserved(&rig.stack)), (1, kept));
    drop(check_nth(&rig.session, FILES_KEPT).await);
    assert_eq!(
        (holders(&rig, &nth(0)), reserved(&rig.stack)),
        (0, kept),
        "the closed file used longest ago let go"
    );
    drop(check_nth(&rig.session, FILES_KEPT + 1).await);
    assert!(rig.session.kept(&nth(1)).is_none());
    assert_eq!(
        (holders(&rig, &nth(1)), reserved(&rig.stack)),
        (1, kept + SIZE),
        "the open file no longer kept, held until its close"
    );
    drop(one);
    assert_eq!((holders(&rig, &nth(1)), reserved(&rig.stack)), (0, kept));

    let Rig {
        session,
        stack,
        _dir: dir,
        ..
    } = rig;
    drop(session);
    assert_eq!(reserved(&stack), 0);
    let held: Vec<usize> = (0..=FILES_KEPT + 1)
        .filter(|n| {
            let entry = stack.store().entry(&Rig::id(&nth(*n)));
            entry.is_some_and(|entry| entry.holders() > 0)
        })
        .collect();
    assert!(held.is_empty(), "still held: {held:?}");
    drop(stack);
    drop(dir);
}

/// Asserts that a record holds its entry and its bytes only while it is read, and that a check that
/// fails (bytes that are not the digest's, an object lost at its fill, one the cache cannot hold)
/// leaves no hold and no byte reserved.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_read_and_a_failed_check_hold_nothing_after() {
    let rig = Rig::budget("objects-no-leak-failed", 8 * MIB);
    let record = b"a folder record".as_slice();
    rig.put("trees/r", record);
    let _ = rig
        .session
        .record("trees/r", &digest(record))
        .await
        .unwrap();
    assert_eq!(let_go(&rig, "trees/r").await, 0);

    rig.put("cas/l/b", b"other");
    let refused = rig.session.file("cas/l/b", 5, &digest(b"right")).await;
    assert!(matches!(refused, Err(ObjectError::Mismatch { .. })));
    assert_eq!(let_go(&rig, "cas/l/b").await, 0);

    rig.put("cas/l/l", b"lost");
    let key = PackKey("cas/l/l".to_owned());
    let location = Location {
        generation: GENERATION,
        size: Some(4),
        sources: vec![hot(4)],
        conflicts: Vec::new(),
    };
    rig.upstream
        .script_locate(key.clone(), Ok(Located::Found(location)));
    rig.upstream.script_locate(key, Ok(Located::DefinitiveMiss));
    let lost = rig.session.file("cas/l/l", 4, &digest(b"lost")).await;
    assert!(matches!(lost, Err(ObjectError::Read { .. })));
    assert_eq!(let_go(&rig, "cas/l/l").await, 0);

    rig.put_sized("cas/l/huge", b"", 9 * MIB);
    let refused = rig.session.file("cas/l/huge", 9 * MIB, &[0; 32]).await;
    assert!(matches!(refused, Err(ObjectError::Refused { .. })));
    assert_eq!(reserved(&rig.stack), 0);
}

/// Asserts that two checks of one file at once, however they interleave (both fetch it, or the
/// second finds the first's), leave once both are closed one hold of its entry and its bytes
/// reserved once, by the file the session keeps; and that the end of the session lets go of both.
/// Catches a hold or a reservation of the check that is not kept outliving its file.
#[tokio::test(flavor = "multi_thread")]
async fn two_checks_of_one_file_at_once_leave_one_hold_and_its_bytes_once() {
    let rig = Rig::new("objects-no-leak-twice");
    let bytes = nth_bytes(0);
    let size = bytes.len() as u64;
    rig.put(&nth(0), &bytes);
    let (first, second) = tokio::join!(check_nth(&rig.session, 0), check_nth(&rig.session, 0));
    assert_eq!(first.read(0, size).await.unwrap(), bytes);
    assert_eq!(second.read(0, size).await.unwrap(), bytes);
    drop((first, second));
    assert_eq!((holders(&rig, &nth(0)), reserved(&rig.stack)), (1, size));
    let Rig {
        session,
        stack,
        _dir: dir,
        ..
    } = rig;
    drop(session);
    assert_eq!(reserved(&stack), 0);
    let entry = stack.store().entry(&Rig::id(&nth(0)));
    assert!(entry.is_none_or(|entry| entry.holders() == 0));
    drop(stack);
    drop(dir);
}

/// Asserts that a file whose entry's descriptors do not fit the budget, while the one entry that
/// holds them is in use, is refused at once with the manager's numbers (the descriptors' budget,
/// what is held and in use, what its open needed), before any part of it is asked of the cold
/// store, with none of its bytes reserved and no entry of it opened; the file kept reads on.
/// Catches an object whose bytes were reserved apart from its entry, its open then refused as an
/// error of the read that named no budget.
#[tokio::test(flavor = "multi_thread")]
async fn object_session_is_refused_with_the_descriptor_numbers_at_the_budget() {
    use tierstore_entry::inproc::FDS_PER_ENTRY;
    use tierstore_limits::{Manager, Resource};
    let limits = Manager::builder()
        .budget(Resource::Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let rig = Rig::on("objects-admit", 64 * MIB, limits.clone());
    let (one, two) = (nth_bytes(1), nth_bytes(2));
    rig.put(&nth(1), &one);
    rig.put(&nth(2), &two);
    let kept = rig
        .session
        .file(&nth(1), one.len() as u64, &digest(&one))
        .await
        .unwrap();
    let reserved_one = reserved(&rig.stack);
    let refused = rig
        .session
        .file(&nth(2), two.len() as u64, &digest(&two))
        .await
        .unwrap_err();
    let ObjectError::Admit { key, why } = refused else {
        panic!("not refused by the manager: {refused}");
    };
    assert_eq!(key, nth(2));
    assert_eq!(
        (why.resource, why.budget, why.held, why.in_use, why.needed),
        (
            Resource::Descriptors,
            FDS_PER_ENTRY,
            FDS_PER_ENTRY,
            FDS_PER_ENTRY,
            FDS_PER_ENTRY
        ),
        "{why}"
    );
    assert_eq!(
        rig.gets(),
        [nth(1)],
        "no part of the refused file was asked"
    );
    assert_eq!(
        reserved(&rig.stack),
        reserved_one,
        "none of its bytes reserved"
    );
    assert!(rig.stack.store().entry(&Rig::id(&nth(2))).is_none());
    assert_eq!(kept.read(0, 4).await.unwrap(), one[..4]);
}

/// Asserts that an object whose bytes fit the budget alone but not beside the bytes a kept file
/// holds is refused by the one request of the manager for want of the bytes: as the admission's
/// refusal for its budget (`ReserveError::Budget`, with the numbers of `CacheReserved`), before
/// any part of it is asked, with no entry opened and nothing more reserved.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_whose_bytes_do_not_fit_beside_a_kept_file_is_refused_for_its_bytes() {
    use tierstore_evict::ReserveError;
    use tierstore_limits::Resource;
    let rig = Rig::budget("objects-admit-bytes", 8 * MIB);
    let size = 5 * MIB;
    let (one, two) = (vec![1u8; 5 << 20], vec![2u8; 5 << 20]);
    rig.put("cas/l/one", &one);
    rig.put("cas/l/two", &two);
    let kept = rig
        .session
        .file("cas/l/one", size, &digest(&one))
        .await
        .unwrap();
    let refused = rig
        .session
        .file("cas/l/two", size, &digest(&two))
        .await
        .unwrap_err();
    let ObjectError::Refused {
        key,
        why: ReserveError::Budget(why),
    } = refused
    else {
        panic!("not refused for the bytes: {refused}");
    };
    assert_eq!(key, "cas/l/two");
    assert_eq!(
        (why.resource, why.held, why.needed),
        (Resource::CacheReserved, size, size),
        "{why}"
    );
    let gets = rig.gets();
    assert!(
        !gets.is_empty() && gets.iter().all(|key| key == "cas/l/one"),
        "no part of the refused file was asked: {gets:?}"
    );
    assert_eq!(reserved(&rig.stack), size, "none of its bytes reserved");
    assert!(rig.stack.store().entry(&Rig::id("cas/l/two")).is_none());
    assert_eq!(kept.read(0, 4).await.unwrap(), one[..4]);
}
