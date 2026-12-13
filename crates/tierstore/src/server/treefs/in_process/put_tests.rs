//! The put of a staged file: the answer for each outcome of the put, what the staged file must be,
//! and what the cache keeps.

use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use futures::StreamExt as _;
use tokio::io::{AsyncRead, ReadBuf};
use tracing::Level;
use tracing::subscriber::{DefaultGuard, set_default};

use super::{answer, send};
use crate::server::build_info::stderr_log::LineLog;
use crate::server::local_cache::RangeWant;
use crate::server::local_cache::entry_path;
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::testing::{Quirk, Rig, until};
use crate::server::put_ingest::chunks::chunks;
use crate::{Backend as _, Error, Op, TreeDigest};

const CREATED: &str = r#"{"ok":true,"created":true}"#;
const EXISTED: &str = r#"{"ok":true,"created":false}"#;

/// The answer that names `word`.
fn failed(word: &str) -> String {
    format!(r#"{{"ok":false,"error":"{word}"}}"#)
}

/// A subscriber that drops what it is told, so that the warnings of a failed put are made, as they
/// are when the server runs, and are not shown.
fn quiet() -> DefaultGuard {
    set_default(LineLog::new(std::io::sink(), Level::INFO))
}

fn sha(bytes: &[u8]) -> TreeDigest {
    TreeDigest::of(bytes)
}

/// A file of `bytes` named `name` in the rig's scratch directory.
fn staged(rig: &Rig, name: &str, bytes: &[u8]) -> PathBuf {
    let path = rig.dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// The answer to a put of the file at `path`, named as `bytes`, under `key`.
async fn put(rig: &Rig, key: &str, path: &Path, bytes: &[u8]) -> String {
    let len = bytes.len() as u64;
    answer(&rig.cache, key, sha(bytes), len, path).await
}

/// Asserts that a put of a staged file makes the object (`created: true`), that the same put
/// again is `created: false` and writes nothing, and that other bytes under the key are
/// `exists_different`, leaving the first object as it was.
#[tokio::test]
async fn a_put_makes_the_object_and_the_same_put_again_is_not_a_failure() {
    let rig = Rig::writing("tfs-put-made");
    let file = staged(&rig, "pack.part", b"pack bytes");
    assert_eq!(
        put(&rig, "cas/b/1/n/pack", &file, b"pack bytes").await,
        CREATED
    );
    let got = rig.tamper.get("cas/b/1/n/pack", None).await.unwrap();
    assert_eq!(got, "pack bytes");
    assert_eq!(
        put(&rig, "cas/b/1/n/pack", &file, b"pack bytes").await,
        EXISTED
    );
    let _log = quiet();
    let other = staged(&rig, "other.part", b"pack bytez");
    let answer = put(&rig, "cas/b/1/n/pack", &other, b"pack bytez").await;
    assert_eq!(answer, failed("exists_different"));
    let got = rig.tamper.get("cas/b/1/n/pack", None).await.unwrap();
    assert_eq!(got, "pack bytes");
}

/// Asserts that a file whose bytes are not the digest named, or that is not the size named
/// (shorter or longer: a short or unflushed file), is `checksum` and makes no object.
#[tokio::test]
async fn a_file_that_is_not_its_digest_or_its_size_is_checksum() {
    let rig = Rig::writing("tfs-put-checksum");
    let _log = quiet();
    let file = staged(&rig, "a.part", b"abc");
    let wrong = answer(&rig.cache, "cas/b/w", sha(b"abd"), 3, &file).await;
    assert_eq!(wrong, failed("checksum"));
    let short = answer(&rig.cache, "cas/b/s", sha(b"abcd"), 4, &file).await;
    assert_eq!(short, failed("checksum"));
    let long = answer(&rig.cache, "cas/b/l", sha(b"ab"), 2, &file).await;
    assert_eq!(long, failed("checksum"));
    for key in ["cas/b/w", "cas/b/s", "cas/b/l"] {
        let missing = rig.tamper.get(key, None).await.unwrap_err();
        assert_eq!(missing, Error::NotFound(key.to_owned()), "{key}");
    }
}

/// Asserts that a staged path that is not a regular file the cache may open is `stage` and sends
/// nothing upstream: no file, a link (not followed, even to a good file), a directory, a socket
/// and, on Linux, a FIFO (opened without waiting for a writer).
#[tokio::test]
async fn a_path_that_is_not_a_regular_file_is_stage() {
    let rig = Rig::writing("tfs-put-stage");
    let _log = quiet();
    let good = staged(&rig, "good.part", b"abc");
    let link = rig.dir.path().join("link.part");
    std::os::unix::fs::symlink(&good, &link).unwrap();
    let dir = rig.dir.path().join("dir.part");
    std::fs::create_dir(&dir).unwrap();
    let socket = rig.dir.path().join("socket.part");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let missing = rig.dir.path().join("missing.part");
    let mut paths = vec![missing, link, dir, socket];
    paths.extend(fifo(&rig));
    for path in paths {
        let got = put(&rig, "cas/b/k", &path, b"abc").await;
        assert_eq!(got, failed("stage"), "{}", path.display());
    }
    assert_eq!(rig.calls(Op::Put), 0);
}

/// A FIFO in the rig's scratch directory.
#[cfg(target_os = "linux")]
fn fifo(rig: &Rig) -> Option<PathBuf> {
    let fifo = rig.dir.path().join("fifo.part");
    let mode = rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR;
    rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo, mode, 0).unwrap();
    Some(fifo)
}

/// No FIFO on macOS: rustix has neither `mknodat` nor `mkfifoat` there, the standard library
/// makes none, and this workspace adds no `unsafe` to call libc's `mkfifo`. The socket of the
/// test is the special file that macOS checks.
#[cfg(not(target_os = "linux"))]
fn fifo(_rig: &Rig) -> Option<PathBuf> {
    None
}

/// Asserts the words for the upstream's refusals: an object too large is `toolarge`, and a store
/// that does not answer is `upstream`, as is a cache that does not write through.
#[tokio::test]
async fn the_refusals_of_the_upstream_have_their_words() {
    let rig = Rig::writing("tfs-put-upstream");
    let _log = quiet();
    let file = staged(&rig, "a.part", b"abc");
    let too_large = Error::TooLarge("cas/b/k".to_owned());
    rig.upstream.fail_next_with(Op::Put, too_large);
    assert_eq!(
        put(&rig, "cas/b/k", &file, b"abc").await,
        failed("toolarge")
    );
    rig.upstream.fail_next(Op::Put, 1);
    assert_eq!(
        put(&rig, "cas/b/k", &file, b"abc").await,
        failed("upstream")
    );
    let reading = Rig::new("tfs-put-read-only");
    let file = staged(&reading, "a.part", b"abc");
    let refused = put(&reading, "cas/b/k", &file, b"abc").await;
    assert_eq!(refused, failed("upstream"));
}

/// Asserts that the put goes through the cache as a create-only put does, with no HEAD before
/// it (a key that exists is compared, not refused), and that the cache keeps the copy of what it
/// made under a prefix it keeps, so the node reads it without the upstream; a put that found the
/// object makes no second copy.
#[tokio::test]
async fn the_put_is_sent_without_a_head_first_and_the_cache_keeps_its_copy() {
    let rig = Rig::writing("tfs-put-keep");
    let file = staged(&rig, "a.part", b"kept bytes");
    assert_eq!(put(&rig, "cas/b/k", &file, b"kept bytes").await, CREATED);
    let log = rig.upstream.call_log();
    assert_eq!(
        log.first(),
        Some(&(Op::Put, "cas/b/k".to_owned())),
        "{log:?}"
    );
    assert!(rig.has_file("cas/b/k"), "the copy is kept");
    let gets = rig.calls(Op::Get);
    assert_eq!(rig.get("cas/b/k").await.unwrap(), "kept bytes");
    assert_eq!(rig.calls(Op::Get), gets, "read from the cache");
    assert_eq!(put(&rig, "cas/b/k", &file, b"kept bytes").await, EXISTED);
    // The copy a put that found the object began is dropped; its writer removes the stage file
    // when the runtime next runs it.
    until("the stage file was removed", || rig.staged_files() == 0).await;
}

/// The device and inode of the file at `path`.
fn id_of(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

/// Asserts that the copy the cache keeps of a staged file is that file itself, linked into the
/// cache (its data file has the staged file's inode, so no byte was written twice), and that it
/// stays the node's copy once the put directory has removed its own name: the next read is the
/// bytes, from the cache. Catches a keep that copies the body into a stage file of its own.
#[tokio::test]
async fn the_cache_keeps_the_staged_file_itself_by_a_link() {
    let rig = Rig::writing("tfs-put-link");
    let file = staged(&rig, "a.part", b"linked bytes");
    let staged_id = id_of(&file);
    assert_eq!(put(&rig, "cas/b/k", &file, b"linked bytes").await, CREATED);
    assert_eq!(id_of(&rig.file("cas/b/k")), staged_id);
    std::fs::remove_file(&file).unwrap();
    let gets = rig.calls(Op::Get);
    assert_eq!(rig.get("cas/b/k").await.unwrap(), "linked bytes");
    assert_eq!(rig.calls(Op::Get), gets, "read from the cache");
    until("the stage file was removed", || rig.staged_files() == 0).await;
}

/// Asserts the two staged files the cache does not link: one on another file system than the
/// cache's stage directory (here, a device that is not the directory's) is kept as a copy, a file
/// of its own; and one whose name is another file by the time of the link (an inode that is not
/// the one opened) is not kept at all, with no stage file left. Both puts succeed.
#[tokio::test]
async fn a_staged_file_elsewhere_is_copied_and_one_replaced_is_not_kept() {
    let rig = Rig::writing("tfs-put-link-not");
    let bytes = b"copied bytes";
    let open = |file: &Path| tokio::fs::File::from_std(std::fs::File::open(file).unwrap());
    let (len, broken) = (bytes.len() as u64, AtomicBool::new(false));

    let file = staged(&rig, "far.part", bytes);
    let (dev, ino) = id_of(&file);
    let far = (file.as_path(), (dev.wrapping_add(1), ino));
    let body = chunks(open(&file), &broken);
    let put = rig
        .cache
        .put_staged_sha256(("cas/b/far", len, sha(bytes)), body, far);
    assert_eq!(put.await, Ok(crate::PutOutcome::Created));
    assert_ne!(id_of(&rig.file("cas/b/far")), (dev, ino));
    assert_eq!(std::fs::read(rig.file("cas/b/far")).unwrap(), bytes);

    let file = staged(&rig, "moved.part", bytes);
    let (dev, ino) = id_of(&file);
    let moved = (file.as_path(), (dev, ino.wrapping_add(1)));
    let body = chunks(open(&file), &broken);
    let put = rig
        .cache
        .put_staged_sha256(("cas/b/moved", len, sha(bytes)), body, moved);
    assert_eq!(put.await, Ok(crate::PutOutcome::Created));
    assert!(!rig.has_file("cas/b/moved"));
    until("the stage file was removed", || rig.staged_files() == 0).await;
    let got = rig.tamper.get("cas/b/moved", None).await.unwrap();
    assert_eq!(got, &bytes[..]);
}

/// Asserts what a link of a staged file that does not happen leaves: a link the file system
/// refuses, and a put whose request is dropped while its link is held, each keep nothing (counted
/// as `io` for the refusal), and leave no stage file, and the put after them is kept. Catches a link
/// whose name is left in the stage directory with nothing that owns it.
#[tokio::test]
async fn a_link_that_fails_or_is_dropped_leaves_no_stage_file() {
    let rig = Rig::writing("tfs-put-link-fails");
    let _log = quiet();
    rig.disk
        .set(Quirk::LinkFails(io::ErrorKind::PermissionDenied));
    let file = staged(&rig, "refused.part", b"refused");
    assert_eq!(put(&rig, "cas/b/refused", &file, b"refused").await, CREATED);
    assert!(!rig.has_file("cas/b/refused"));
    let skipped = "tierstore_cache_write_keep_skipped_total{reason=\"io\"} 1\n";
    until("the refused link is counted", || {
        rig.cache.metrics().contains(skipped)
    })
    .await;
    rig.disk.set(Quirk::None);

    let gate = rig.disk.hold_links();
    let links = rig.disk.linked.lock().unwrap().len();
    let file = staged(&rig, "dropped.part", b"dropped");
    let cache = rig.cache.clone();
    let path = file.clone();
    let request =
        tokio::spawn(
            async move { answer(&cache, "cas/b/dropped", sha(b"dropped"), 7, &path).await },
        );
    until("the link is under way", || {
        rig.disk.linked.lock().unwrap().len() > links
    })
    .await;
    request.abort();
    let _ = request.await;
    gate.open();
    until("nothing is staged", || rig.staged_files() == 0).await;
    assert!(!rig.has_file("cas/b/dropped"));
    // The permit and the room went with it: the same put again is kept.
    assert_eq!(put(&rig, "cas/b/dropped", &file, b"dropped").await, EXISTED);
    let again = staged(&rig, "again.part", b"again");
    assert_eq!(put(&rig, "cas/b/again", &again, b"again").await, CREATED);
    until("the next put is kept", || rig.has_file("cas/b/again")).await;
}

/// Asserts that a tree read on the node that wrote it is served from the pack its job put: the
/// pack goes through the put of a staged file (a job's commit), and each file of the tree, a span
/// of that pack, is then filled by the cache's fill of a range, with exactly its bytes and no GET
/// or HEAD at the upstream. Catches a fill that fetches the span from the upstream again although
/// the cache kept the pack.
#[tokio::test]
async fn a_tree_over_the_pack_a_put_kept_is_filled_with_no_upstream_read() {
    let rig = Rig::writing("tfs-put-tree");
    let pack = Pack::new("cas/b/1/n/pack", &[1000, 2000, 3000]);
    let file = staged(&rig, "pack.part", pack.bytes());
    assert_eq!(put(&rig, &pack.key, &file, pack.bytes()).await, CREATED);
    let before = (rig.calls(Op::Get), rig.calls(Op::Head));
    let kept = std::fs::read(entry_path(&rig.config.path, &pack.key)).unwrap();
    for (i, (sha256, offset, len)) in pack.blobs.iter().enumerate() {
        let want = RangeWant {
            pack: &pack.key,
            known: None,
            offset: *offset,
            len: *len,
            sha256,
        };
        rig.cache.fill_range(&want).await.unwrap();
        let at = *offset as usize;
        assert_eq!(&kept[at..at + *len as usize], pack.content(i));
    }
    assert_eq!((rig.calls(Op::Get), rig.calls(Op::Head)), before);
}

/// A reader that gives `first` and then fails.
struct Failing {
    first: Option<&'static [u8]>,
}

impl AsyncRead for Failing {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.first.take() {
            Some(first) => {
                buf.put_slice(first);
                Poll::Ready(Ok(()))
            }
            None => Poll::Ready(Err(io::Error::other("the disk failed"))),
        }
    }
}

/// Asserts that a read of the staged file that fails ends the body with an error after the bytes
/// read before it, says so, and makes the answer `stage` with no object made.
#[tokio::test]
async fn a_read_of_the_staged_file_that_fails_is_stage() {
    let broken = AtomicBool::new(false);
    let items: Vec<_> = chunks(Failing { first: Some(b"ab") }, &broken)
        .collect()
        .await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].as_ref().unwrap(), "ab");
    assert!(items[1].is_err());
    assert!(broken.load(Ordering::Relaxed));

    let rig = Rig::writing("tfs-put-broken");
    let _log = quiet();
    let reader = Failing { first: Some(b"ab") };
    let got = send(&rig.cache, ("cas/b/k", sha(b"abcd"), 4), reader, None).await;
    assert_eq!(got, failed("stage"));
    let missing = rig.tamper.get("cas/b/k", None).await.unwrap_err();
    assert_eq!(missing, Error::NotFound("cas/b/k".to_owned()));
}

/// Asserts that a staged file whose read fails (a directory, opened as a file: its first read is
/// `EISDIR`) makes the answer `stage` with no object made, through the file reader the put of a
/// staged path uses.
#[tokio::test]
async fn a_staged_file_whose_first_read_fails_is_stage() {
    let rig = Rig::writing("tfs-put-read-fails");
    let _log = quiet();
    let dir = rig.dir.path().join("dir.part");
    std::fs::create_dir(&dir).unwrap();
    let file = tokio::fs::File::from_std(std::fs::File::open(&dir).unwrap());
    let got = send(&rig.cache, ("cas/b/k", sha(b"abc"), 3), file, None).await;
    assert_eq!(got, failed("stage"));
    let missing = rig.tamper.get("cas/b/k", None).await.unwrap_err();
    assert_eq!(missing, Error::NotFound("cas/b/k".to_owned()));
}

/// Asserts that an empty staged file with the digest of no bytes is put as an empty object
/// (`created: true`, then `created: false`), which reads back empty through the cache.
#[tokio::test]
async fn an_empty_file_is_put_as_an_empty_object() {
    let rig = Rig::writing("tfs-put-empty");
    let file = staged(&rig, "empty.part", b"");
    assert_eq!(put(&rig, "cas/b/e", &file, b"").await, CREATED);
    assert_eq!(put(&rig, "cas/b/e", &file, b"").await, EXISTED);
    assert_eq!(rig.get("cas/b/e").await.unwrap(), "");
}

/// Asserts the words of what the upstream itself answers: a refusal of the checksum is `checksum`,
/// and an object deleted while the answer was decided (`Conflict`) is `upstream`.
#[tokio::test]
async fn a_checksum_refused_upstream_and_a_conflict_have_their_words() {
    let rig = Rig::writing("tfs-put-upstream-words");
    let _log = quiet();
    let file = staged(&rig, "a.part", b"abc");
    let refused = Error::BadDigest("cas/b/k".to_owned());
    rig.upstream.fail_next_with(Op::Put, refused);
    assert_eq!(
        put(&rig, "cas/b/k", &file, b"abc").await,
        failed("checksum")
    );
    let conflict = Error::Conflict("cas/b/k".to_owned());
    rig.upstream.fail_next_with(Op::Put, conflict);
    assert_eq!(
        put(&rig, "cas/b/k", &file, b"abc").await,
        failed("upstream")
    );
}
