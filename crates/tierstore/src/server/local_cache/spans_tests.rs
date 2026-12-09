//! The check of a span before its first read in a process (`spans`): a span this process filled
//! is given at once, one found on the disk is hashed once and then given at once, and one whose
//! bytes do not hash to the file's digest is never given: its entry is dropped, counted and named.

use std::io::Write;
use std::os::unix::fs::FileExt as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tracing::Level;
use tracing::subscriber::set_default;

use super::extents::files::data_of;
use super::layout::name_of;
use super::metrics::read;
use super::pack_testing::Pack;
use super::scrub::Verdict;
use super::span_checks::SpanChecks;
use super::spans::{ScrubSpan, hash_range};
use super::testing::Rig;
use super::{LocalCache, RangeWant, Span, SpanError, locked};
use crate::server::build_info::stderr_log::LineLog;

/// What the cache wrote to the standard error stream.
#[derive(Clone, Default)]
struct Stderr(Arc<Mutex<Vec<u8>>>);

impl Stderr {
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8(bytes.clone()).unwrap()
    }
}

impl Write for Stderr {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The pack of three blobs (1000, 2000 and 3000 bytes) in the upstream of `rig`.
async fn pack_in(rig: &Rig) -> Pack {
    Pack::put(rig, "cas/pack/one", &[1000, 2000, 3000]).await
}

/// Fills the blob `blob` of `pack` through `cache`.
async fn fill(cache: &LocalCache, pack: &Pack, blob: usize) {
    let (sha256, offset, len) = &pack.blobs[blob];
    let want = RangeWant {
        pack: &pack.key,
        known: None,
        offset: *offset,
        len: *len,
        sha256,
    };
    cache.fill_range(&want).await.unwrap();
}

/// The check of the blob `blob` of `pack` through `cache`.
async fn check(cache: &LocalCache, pack: &Pack, blob: usize) -> Result<Option<Span>, SpanError> {
    let (sha256, offset, len) = &pack.blobs[blob];
    cache.check_span(&pack.key, (*offset, *len), sha256).await
}

/// Zeros the bytes of the blob `blob` in the file `cache` holds them in.
fn zero_blob(cache: &LocalCache, pack: &Pack, blob: usize) {
    let (_, offset, len) = pack.blobs[blob];
    let span = cache.span_of(&pack.key, offset, len).unwrap();
    crate::server::local_cache::trees::testing::zero(&span, len);
}

/// The checks of `cache`: spans hashed, bytes read, and mismatches found at an open.
fn checks(cache: &LocalCache) -> (u64, u64, u64) {
    let counters = &cache.inner.extents.counters;
    (
        read(&counters.span_checks),
        read(&counters.span_check_bytes),
        read(&counters.span_mismatches[0]),
    )
}

/// Asserts that a span this process filled is given at once, as checked (its bytes hashed to the
/// digest on their way to the disk), with nothing read again; and that it is given as checked to
/// an open that takes no wait.
#[tokio::test]
async fn a_span_this_process_filled_is_given_with_no_hash() {
    let rig = Rig::new("tsspan-filled");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 1).await;
    let (_, offset, len) = pack.blobs[1];
    let held = rig.cache.span_of(&pack.key, offset, len);
    assert_eq!(check(&rig.cache, &pack, 1).await.unwrap(), held);
    assert_eq!(rig.cache.checked_span(&pack.key, offset, len), held);
    assert_eq!(checks(&rig.cache), (0, 0, 0));
}

/// Asserts that a span an earlier process filled is not given to an open that takes no wait
/// before it is checked, is hashed once at its first check (its bytes counted), and is given at
/// once after: by the next check with no read, and to an open that takes no wait.
#[tokio::test]
async fn a_span_found_on_the_disk_is_hashed_once() {
    let rig = Rig::new("tsspan-found");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 1).await;
    let again = rig.reopen();
    let (_, offset, len) = pack.blobs[1];
    assert_eq!(again.checked_span(&pack.key, offset, len), None);
    let held = again.span_of(&pack.key, offset, len);
    assert!(held.is_some());
    assert_eq!(check(&again, &pack, 1).await.unwrap(), held);
    assert_eq!(check(&again, &pack, 1).await.unwrap(), held);
    assert_eq!(checks(&again), (1, len, 0));
    assert_eq!(again.checked_span(&pack.key, offset, len), held);
}

/// Asserts that a span the cache does not hold is no check's: none, with nothing read.
#[tokio::test]
async fn a_span_the_cache_lacks_is_none() {
    let rig = Rig::new("tsspan-none");
    let pack = pack_in(&rig).await;
    assert_eq!(check(&rig.cache, &pack, 0).await, Ok(None));
    assert_eq!(rig.cache.span_of("not/kept", 0, 1), None);
    let checked = rig.cache.check_span("not/kept", (0, 1), "00");
    assert_eq!(checked.await, Ok(None));
    assert_eq!(checks(&rig.cache), (0, 0, 0));
}

/// Asserts that a span of an entry by extents whose bytes are zeros (an earlier process's write
/// the drive lost) is not given: the check says `Mismatch`, the entry of the pack is gone from
/// the cache and its files from the directory (its other range, whose bytes are intact, too), the
/// mismatch is counted on `/metricz` and named on the standard error stream in one line.
#[tokio::test]
async fn a_span_of_zeros_is_dropped_counted_and_named() {
    let rig = Rig::new("tsspan-zeros");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 0).await;
    fill(&rig.cache, &pack, 2).await;
    zero_blob(&rig.cache, &pack, 2);
    let again = rig.reopen();
    let stderr = Stderr::default();
    let log = set_default(LineLog::new(stderr.clone(), Level::WARN));
    assert_eq!(check(&again, &pack, 2).await, Err(SpanError::Mismatch));
    drop(log);
    let (sha, offset, len) = &pack.blobs[2];
    assert_eq!(
        stderr.text(),
        format!(
            "tierstore: the span {offset}+{len} of {} does not hash to {sha}, the digest of the \
             file it holds: the pack's entry is dropped and the span fills again\n",
            pack.key
        )
    );
    assert_eq!(checks(&again), (1, *len, 1));
    assert_eq!(again.extents_held(), (0, 0));
    assert_eq!(again.span_of(&pack.key, 0, 1000), None);
    let hex = name_of(&pack.key).hex;
    assert!(!data_of(&again.config().path, &hex).exists());
    assert!(
        again
            .metrics()
            .contains("tierstore_cache_span_mismatches_total{by=\"open\"} 1\n")
    );
    assert!(
        again
            .metrics()
            .contains("tierstore_cache_span_checks_total 1\n")
    );
}

/// Asserts that a span of a pack held whole in `obj/` whose bytes are zeros is not given: the
/// object is dropped, its file is gone, and a fill of the span gets it again from the upstream,
/// after which the span is given with the true bytes.
#[tokio::test]
async fn a_span_of_zeros_in_a_whole_pack_drops_the_object() {
    let rig = Rig::new("tsspan-whole");
    let pack = pack_in(&rig).await;
    for blob in 0..3 {
        fill(&rig.cache, &pack, blob).await;
    }
    assert!(rig.has_file(&pack.key), "the pack is whole in obj/");
    zero_blob(&rig.cache, &pack, 0);
    let again = rig.reopen();
    assert_eq!(check(&again, &pack, 0).await, Err(SpanError::Mismatch));
    assert!(!rig.has_file(&pack.key));
    fill(&again, &pack, 0).await;
    let span = check(&again, &pack, 0).await.unwrap().unwrap();
    let mut bytes = vec![0; 1000];
    std::fs::File::open(&span.path)
        .unwrap()
        .read_exact_at(&mut bytes, span.offset)
        .unwrap();
    assert_eq!(bytes, pack.content(0));
}

/// Asserts that a span whose file cannot be read (a directory where the data file was) is not
/// given and not dropped: the check says what the system said, and the entry stays.
#[tokio::test]
async fn a_span_that_cannot_be_read_is_not_given_nor_dropped() {
    let rig = Rig::new("tsspan-unreadable");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 1).await;
    let again = rig.reopen();
    let path = data_of(&again.config().path, &name_of(&pack.key).hex);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let checked = check(&again, &pack, 1).await;
    assert_eq!(
        checked,
        Err(SpanError::Unreadable(
            "Is a directory (os error 21)".to_owned()
        ))
    );
    assert_eq!(again.extents_held(), (1, 2000));
}

/// Asserts that what was checked of an entry is forgotten with it: a span checked, whose entry is
/// then dropped and filled again by another process (the bytes are on the disk, not filled
/// here), is hashed again at its next check.
#[tokio::test]
async fn what_was_checked_goes_with_the_entry() {
    let rig = Rig::new("tsspan-forgotten");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 1).await;
    let again = rig.reopen();
    assert!(check(&again, &pack, 1).await.unwrap().is_some());
    let hex = name_of(&pack.key).hex;
    again.inner.drop_partial(&hex);
    assert_eq!(locked(&again.inner.index).span_checks.len(), 0);
    fill(&rig.reopen(), &pack, 1).await;
    let third = rig.reopen();
    assert!(check(&third, &pack, 1).await.unwrap().is_some());
    assert_eq!(checks(&third).0, 1);
}

/// Asserts that an entry filled whole and moved into `obj/` keeps what was checked of it (the same
/// file): a span this process filled is still given at once from `obj/`.
#[tokio::test]
async fn a_whole_pack_keeps_what_was_checked() {
    let rig = Rig::new("tsspan-promoted");
    let pack = pack_in(&rig).await;
    for blob in 0..3 {
        fill(&rig.cache, &pack, blob).await;
    }
    let (_, offset, len) = pack.blobs[1];
    let span = rig.cache.checked_span(&pack.key, offset, len).unwrap();
    assert!(span.whole);
    assert_eq!(checks(&rig.cache), (0, 0, 0));
}

/// Asserts that a fill whose range covers a range found on the disk (not written by the fill, its
/// bytes not read) does not vouch for that range: the range it wrote is given at once, the range
/// it only covered is hashed at its first check.
#[tokio::test]
async fn a_fill_vouches_only_for_what_it_wrote() {
    let rig = Rig::new("tsspan-overlap");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 1).await;
    let again = rig.reopen();
    let bytes = &pack.bytes()[..3000];
    let sha = super::testing::digest(bytes);
    let want = RangeWant {
        pack: &pack.key,
        known: None,
        offset: 0,
        len: 3000,
        sha256: &sha,
    };
    again.fill_range(&want).await.unwrap();
    assert!(again.checked_span(&pack.key, 0, 3000).is_none());
    assert!(again.checked_span(&pack.key, 1000, 2000).is_none());
    let checked = again.check_span(&pack.key, (0, 3000), &sha).await;
    assert!(checked.unwrap().is_some());
    assert_eq!(checks(&again), (1, 3000, 0));
}

/// Asserts the record of checked ranges: a range noted under the token of the record is covered,
/// one noted under a token of a record forgotten since is not (a check that ran while its entry
/// was dropped and made again notes nothing), and a fill's range is noted with no token.
#[test]
fn a_check_of_a_forgotten_entry_notes_nothing() {
    let mut checks = SpanChecks::default();
    let old = checks.token("aa");
    checks.forget("aa");
    assert!(!checks.note("aa", old, (0, 10)));
    assert!(!checks.covers("aa", 0, 10));
    let now = checks.token("aa");
    assert_ne!(now, old);
    assert!(checks.note("aa", now, (0, 10)));
    assert!(checks.covers("aa", 0, 10));
    assert!(!checks.covers("aa", 0, 11));
    checks.filled("bb", (5, 6));
    assert!(checks.covers("bb", 5, 6));
    assert!(!checks.note("cc", now, (0, 1)));
}

/// Asserts that a span that ends past the end of the file (a file cut short after it was
/// recorded) is a mismatch, not bytes read short and served.
#[tokio::test]
async fn a_span_past_the_end_of_its_file_is_a_mismatch() {
    let rig = Rig::new("tsspan-short");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 2).await;
    let again = rig.reopen();
    let path = data_of(&again.config().path, &name_of(&pack.key).hex);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(4000).unwrap();
    assert_eq!(check(&again, &pack, 2).await, Err(SpanError::Mismatch));
    assert_eq!(again.extents_held(), (0, 0));
}

/// Asserts that a whole object kept in place of an entry by extents (a whole read of the pack,
/// fetched apart from the entry's file) does not inherit what was checked of the entry: its span
/// is not given to an open that takes no wait, and its first check hashes it from the disk.
#[tokio::test]
async fn a_whole_object_kept_over_an_entry_is_checked_again() {
    let rig = Rig::new("tsspan-kept-over");
    let pack = pack_in(&rig).await;
    fill(&rig.cache, &pack, 1).await;
    let (_, offset, len) = pack.blobs[1];
    assert!(rig.cache.checked_span(&pack.key, offset, len).is_some());
    assert_eq!(rig.get(&pack.key).await.unwrap(), pack.bytes());
    assert!(rig.has_file(&pack.key), "whole in obj/");
    assert_eq!(rig.cache.extents_held(), (0, 0));
    assert_eq!(rig.cache.checked_span(&pack.key, offset, len), None);
    assert!(check(&rig.cache, &pack, 1).await.unwrap().is_some());
    assert_eq!(checks(&rig.cache), (1, len, 0));
}

/// Asserts that a hash told to stop before its first chunk reads nothing, runs no chunk and gives
/// no digest: the scrub's stop between two chunks.
#[tokio::test]
async fn a_hash_told_to_stop_reads_nothing() {
    let rig = Rig::new("tsspan-stop");
    let path = rig.config.path.join("bytes");
    std::fs::write(&path, b"abc").unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let chunks = AtomicU64::new(0);
    let hashed = hash_range(&file, (0, 3), &AtomicBool::new(true), &|| {
        chunks.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!((hashed.unwrap(), chunks.load(Ordering::SeqCst)), (None, 0));
}

/// Asserts that the scrub leaves, hashing nothing, a span it cannot judge: of a pack the cache
/// does not keep, past the end of the object held whole, of an object loaded from the saved
/// index and not checked since, and of an object whose data file is gone; and that it hashes the
/// same span once it can.
#[tokio::test]
async fn the_scrub_leaves_a_span_it_cannot_judge() {
    let rig = Rig::new("tsspan-scrub-left");
    let pack = pack_in(&rig).await;
    for blob in 0..3 {
        fill(&rig.cache, &pack, blob).await;
    }
    assert!(rig.has_file(&pack.key), "the pack is whole in obj/");
    let (sha256, offset, len) = pack.blobs[2].clone();
    let span = |key: &str, len: u64| ScrubSpan {
        pack: Arc::from(key),
        offset,
        len,
        sha256: sha256.clone(),
    };
    let never = AtomicBool::new(false);
    let scrub = |cache: &LocalCache, span: &ScrubSpan| cache.inner.scrub_span(span, &never, &|| {});
    assert_eq!(scrub(&rig.cache, &span("not/kept", len)), Verdict::Left);
    assert_eq!(
        scrub(&rig.cache, &span(&pack.key, len + 1)),
        Verdict::Left,
        "past the end of the object"
    );
    assert_eq!(
        scrub(&rig.cache, &span(&pack.key, len)),
        Verdict::Intact(len)
    );
    rig.cache.tick().unwrap();
    let again = rig.reopen();
    assert_eq!(
        scrub(&again, &span(&pack.key, len)),
        Verdict::Left,
        "loaded, not checked"
    );
    std::fs::remove_file(rig.file(&pack.key)).unwrap();
    assert_eq!(
        scrub(&rig.cache, &span(&pack.key, len)),
        Verdict::Left,
        "no data file"
    );
    let scrubbed = |cache: &LocalCache| read(&cache.inner.extents.counters.scrubbed_spans);
    assert_eq!((scrubbed(&rig.cache), scrubbed(&again)), (1, 0));
}
