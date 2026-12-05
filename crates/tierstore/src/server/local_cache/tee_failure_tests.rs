//! The ways a copy of a read of the S3 front ends without an object, and the reads that keep
//! nothing: a disk that fails a write or the end of a file, the lock of the directory handed on
//! while a copy is written, an upstream that refuses or breaks off, and ranges that fill nothing.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::future::BoxFuture;

use super::{Tee, drain, drain_all, set};
use crate::server::local_cache::metrics::{FailedFill, read};
use crate::server::local_cache::testing::{FakeDisk, digest, pattern, until};
use crate::server::local_cache::{Disk, Space};
use crate::{Backend as _, Error, Op, Span, Window};

/// The disk of the rig, with the writes of stage files, or their ends, made to fail.
struct Breaking {
    inner: FakeDisk,
    writes: AtomicBool,
    ends: AtomicBool,
}

fn broken() -> io::Error {
    io::Error::other("the disk is broken")
}

impl Disk for Breaking {
    fn space(&self, path: &Path) -> io::Result<Space> {
        self.inner.space(path)
    }

    fn link(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.link(from, to)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        self.inner.links(path)
    }

    fn touch(&self, path: &Path, millis: u64) -> io::Result<()> {
        self.inner.touch(path, millis)
    }

    fn write_stage<'a>(
        &'a self,
        file: &'a mut tokio::fs::File,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, io::Result<()>> {
        if self.writes.load(Ordering::SeqCst) {
            return futures::future::ready(Err(broken())).boxed();
        }
        self.inner.write_stage(file, bytes)
    }

    fn finish_stage<'a>(&'a self, file: &'a mut tokio::fs::File) -> BoxFuture<'a, io::Result<()>> {
        if self.ends.load(Ordering::SeqCst) {
            return futures::future::ready(Err(broken())).boxed();
        }
        self.inner.finish_stage(file)
    }
}

fn breaking(name: &str) -> (Tee, Arc<Breaking>) {
    let disk = Arc::new(Breaking {
        inner: FakeDisk::new(),
        writes: AtomicBool::new(false),
        ends: AtomicBool::new(false),
    });
    let tee = Tee::on(name, |_| {}, Some(disk.clone()), false);
    (tee, disk)
}

/// The span of `len` bytes from `first`.
fn span(first: u64, len: u64) -> Option<Span> {
    Some(Span::From {
        first,
        last: Some(first + len - 1),
    })
}

// Catches: a write of the stage file that fails leaving the reader short, or a copy kept.
#[tokio::test]
async fn a_disk_that_fails_a_write_drops_the_copy_and_not_the_reader() {
    let (tee, disk) = breaking("tee-write-fails");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    disk.writes.store(true, Ordering::SeqCst);
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let body = tee.cache.open_read("cas/b/obj", None).await.unwrap().body;
    // The writer fails on the first piece and removes its file; the next pieces find it gone.
    until("the writer ended", || tee.staged() == 0).await;
    gate.add_permits(9);
    assert_eq!(drain(body).await.unwrap().concat(), bytes);
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::LocalIo), 1);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: a stage file whose end could not be written being kept.
#[tokio::test]
async fn a_disk_that_fails_the_end_of_the_file_keeps_nothing() {
    let (tee, disk) = breaking("tee-end-fails");
    tee.put("cas/b/obj", &pattern(1000)).await;
    disk.ends.store(true, Ordering::SeqCst);
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), pattern(1000));
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::LocalIo), 1);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: a copy that goes on writing to a directory whose lock was handed on while its body
// passed.
#[tokio::test]
async fn a_lock_handed_on_during_the_body_stops_the_copy() {
    let tee = Tee::new("tee-handed-body");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let mut body = tee.cache.open_read("cas/b/obj", None).await.unwrap().body;
    tee.cache.hand_writes();
    gate.add_permits(1);
    // The first piece was taken before the call returned; the second is queued for the copy.
    let first = body.next().await.unwrap().unwrap();
    let second = body.next().await.unwrap().unwrap();
    until("the writer stopped", || tee.staged() == 0).await;
    gate.add_permits(8);
    let rest = drain(body).await.unwrap().concat();
    assert_eq!([&first[..], &second[..], &rest[..]].concat(), bytes);
    tee.settled().await;
    assert_eq!(read(&tee.counters().fills_skipped), 1);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: a copy whose body all passed being kept in a directory whose lock was handed on
// before the copy was written.
#[tokio::test]
async fn a_lock_handed_on_before_the_copy_is_written_keeps_nothing() {
    let tee = Tee::new("tee-handed-copy");
    tee.put("cas/b/obj", &pattern(1000)).await;
    let writes = tee.rig.disk.hold_writes();
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), pattern(1000));
    tee.cache.hand_writes();
    writes.add_permits(100);
    tee.settled().await;
    assert_eq!(read(&tee.counters().fills_skipped), 1);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: a range whose object is filled after the lock of the directory was handed on.
#[tokio::test]
async fn a_range_read_after_the_lock_is_handed_on_fills_nothing() {
    let tee = Tee::new("tee-handed-range");
    tee.put("cas/b/obj", &pattern(1000)).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let body = tee
        .cache
        .open_read("cas/b/obj", span(100, 500))
        .await
        .unwrap()
        .body;
    tee.cache.hand_writes();
    gate.add_permits(4);
    assert_eq!(
        drain(body).await.unwrap().concat(),
        &pattern(1000)[100..600]
    );
    tee.settled().await;
    assert_eq!(tee.upstream.calls(Op::Get), 1);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: a refusal of the upstream that is not the reader's error, or that leaves the key's
// place taken.
#[tokio::test]
async fn a_miss_the_upstream_refuses_is_its_error() {
    let tee = Tee::new("tee-denied");
    tee.put("cas/b/obj", &pattern(100)).await;
    for range in [None, span(0, 10), span(10, 10)] {
        let refused = Error::Denied("AccessDenied: the key is not known".to_owned());
        tee.upstream.fail_next_with(Op::Get, refused);
        let error = tee.cache.open_read("cas/b/obj", range).await.unwrap_err();
        assert!(matches!(error, Error::Denied(_)), "{error:?}");
        // The place of the key is given back by the copy's task, before the next read.
        tee.settled().await;
    }
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::UpstreamError), 2);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: a range the upstream breaks off ending cleanly, or filling its object.
#[tokio::test]
async fn a_range_the_upstream_breaks_off_is_an_error_and_fills_nothing() {
    let tee = Tee::new("tee-range-broken");
    tee.put("cas/b/obj", &pattern(1000)).await;
    set(&tee.paced.fail_after, 2);
    let opened = tee.cache.open_read("cas/b/obj", span(100, 500)).await;
    let (pieces, error) = drain_all(opened.unwrap().body).await;
    assert_eq!(pieces.concat(), &pattern(1000)[100..300]);
    assert!(matches!(error, Some(Error::Unavailable(_))), "{error:?}");
    tee.settled().await;
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: an empty body under a name of content it does not hash to being given as the object.
#[tokio::test]
async fn an_empty_body_that_does_not_hash_to_its_name_is_refused() {
    let tee = Tee::new("tee-empty-mismatch");
    let key = format!("cas/l/{}", digest(b"not empty"));
    tee.put(&key, b"").await;
    let refused = tee.cache.open_read(&key, None).await;
    assert!(matches!(refused, Err(Error::Unavailable(_))));
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::HashMismatch), 1);
}

// Catches: a range from the start of an empty object (no byte to give) keeping a copy or the
// key's place; and a range of a large object, not from its start, filling more than the cell it
// touches (here all of the object) or fetching a byte twice.
#[tokio::test]
async fn a_range_of_an_empty_object_keeps_nothing_and_one_of_a_large_object_its_cell() {
    let tee = Tee::with("tee-ranges-nothing", |config| config.whole_limit = 1000);
    tee.put("cas/b/empty", b"").await;
    let opened = tee.cache.open_read("cas/b/empty", span(0, 100)).await;
    let opened = opened.unwrap();
    assert_eq!(opened.window, Window::Unsatisfiable);
    assert!(drain(opened.body).await.unwrap().is_empty());
    tee.put("cas/b/large", &pattern(2000)).await;
    let opened = tee.cache.open_read("cas/b/large", span(100, 100)).await;
    let got = drain(opened.unwrap().body).await.unwrap().concat();
    assert_eq!(got, &pattern(2000)[100..200]);
    until("the cell was filled", || {
        tee.cache.held() == (2000, 1) && tee.cache.extents_held() == (0, 0)
    })
    .await;
    tee.settled().await;
    // The empty object's GET, the range's, and the two of the bytes around the range.
    assert_eq!(tee.upstream.calls(Op::Get), 4);
    assert_eq!(read(&tee.counters().upstream_bytes_read), 2000);
}
