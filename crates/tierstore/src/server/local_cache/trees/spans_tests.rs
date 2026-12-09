//! The spans of the store's trees: the walk the scrub takes of them, a batch at a time, what the
//! scrub does with a span that no longer holds its file's bytes, and what an open does when a
//! span filled again after a mismatch does not hold them either.

use std::collections::BTreeSet;
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};

use tracing::Level;
use tracing::subscriber::set_default;

use super::super::fill::Pending;
use super::super::layout::name_of;
use super::super::metrics::read;
use super::super::testing::Quirk;
use super::super::{ScrubPass, Scrubber, SpanError, locked};
use super::testing::{Bench, fs_at, s3_at, zero};
use super::{FetchError, PlacementId};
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

/// A bench with the small tree placed, and its placement.
async fn placed(name: &str) -> (Bench, PlacementId) {
    let bench = Bench::new(name).await;
    let made = bench
        .store
        .create(bench.request(vec![s3_at("jobs/1/root/")]))
        .unwrap();
    (bench, made.placement)
}

/// Zeros the bytes of the blob `blob` in the file the cache of `bench` holds them in.
fn zero_blob(bench: &Bench, blob: usize) {
    let (_, offset, size) = bench.pack.blobs[blob];
    let span = bench.rig.cache.span_of(&bench.pack.key, offset, size);
    zero(&span.expect("the span is held"), size);
}

/// The mismatches of the bench's cache found at an open and by the scrub.
fn mismatches(bench: &Bench) -> (u64, u64) {
    let found = &bench.rig.cache.inner.extents.counters.span_mismatches;
    (read(&found[0]), read(&found[1]))
}

/// One tick of the scrub of the bench's cache, with credit for all of it.
fn scrubbed(bench: &Bench) -> ScrubPass {
    bench.rig.cache.scrub_once(&mut Scrubber::new(1 << 30))
}

/// Asserts that the walk of the spans names each file of each tree once, a tree of records and an
/// image alike, in batches of at most the number asked that follow on from the place of the last
/// span of the batch before, and ends with an empty batch; and that it names nothing once the
/// store is closed.
#[tokio::test]
async fn the_spans_of_the_trees_are_walked_in_batches() {
    let bench = Bench::new("trees-spans-walk").await;
    let _ = bench
        .store
        .create(bench.request(vec![s3_at("jobs/1/root/")]))
        .unwrap();
    let _ = bench
        .store
        .create_image(bench.image_request(vec![fs_at("jobs/2")]))
        .unwrap();
    let walk = &bench.rig.cache.inner.extents.spans;
    let (mut after, mut seen) = (None, Vec::new());
    loop {
        let batch = walk.after(after, 2);
        assert!(batch.len() <= 2);
        let Some((last, _)) = batch.last() else {
            break;
        };
        after = Some(*last);
        seen.extend(batch.into_iter().map(|(_, span)| span));
    }
    assert_eq!(seen.len(), 6, "three files in each of two trees: {seen:?}");
    let named: BTreeSet<(u64, u64, String)> = seen
        .iter()
        .map(|span| (span.offset, span.len, span.sha256.clone()))
        .collect();
    let want: BTreeSet<(u64, u64, String)> = bench
        .pack
        .blobs
        .iter()
        .map(|(sha, offset, size)| (*offset, *size, sha.clone()))
        .collect();
    assert_eq!(named, want);
    assert!(seen.iter().all(|span| *span.pack == bench.pack.key));
    let Bench { rig, store, .. } = bench;
    drop(store);
    assert!(rig.cache.inner.extents.spans.after(None, 10).is_empty());
}

/// Asserts that the scrub hashes every span of the trees the cache holds, after the objects, at
/// its rate: a pack held whole is one object and three spans, their bytes counted, nothing
/// dropped, and each span then given to an open that takes no wait.
#[tokio::test]
async fn the_scrub_hashes_the_spans_of_the_trees() {
    let (bench, _) = placed("trees-spans-scrub").await;
    bench.fill_all().await;
    let bench = bench.restarted(false).await;
    let pass = scrubbed(&bench);
    assert_eq!(
        pass,
        ScrubPass {
            scrubbed: 4,
            bytes: 12_000,
            dropped: 0
        }
    );
    let counters = &bench.rig.cache.inner.extents.counters;
    assert_eq!(read(&counters.scrubbed_spans), 3);
    assert_eq!(read(&bench.rig.cache.inner.counters.scrubbed_objects), 1);
    for (_, offset, size) in &bench.pack.blobs {
        let span = bench.store.held_span(&bench.pack.key, *offset, *size);
        assert!(span.is_some());
    }
}

/// Asserts that the scrub drops the entry by extents of a span whose bytes are zeros: the pass
/// counts one dropped, the mismatch is counted as the scrub's and named on the standard error
/// stream in one line, and the cache no longer holds the span.
#[tokio::test]
async fn the_scrub_drops_a_span_of_zeros() {
    let (bench, _) = placed("trees-spans-scrub-zeros").await;
    bench.fill(2).await;
    zero_blob(&bench, 2);
    let bench = bench.restarted(false).await;
    let stderr = Stderr::default();
    let log = set_default(LineLog::new(stderr.clone(), Level::WARN));
    let pass = scrubbed(&bench);
    drop(log);
    assert_eq!((pass.scrubbed, pass.dropped), (1, 1));
    assert_eq!(mismatches(&bench), (0, 1));
    let (sha, offset, size) = &bench.pack.blobs[2];
    assert_eq!(
        stderr.text(),
        format!(
            "tierstore: scrub: the span {offset}+{size} of {} does not hash to {sha}, the \
             digest of the file it holds: the pack's entry is dropped\n",
            bench.pack.key
        )
    );
    assert_eq!(bench.rig.cache.extents_held(), (0, 0));
    assert!(
        bench
            .rig
            .cache
            .metrics()
            .contains("tierstore_cache_span_mismatches_total{by=\"scrub\"} 1\n")
    );
}

/// Asserts that the scrub leaves a span it may not judge now, and judges it once it may: one of
/// an entry a fill writes to, one of a pack whose whole fill runs, and one of an entry loaded
/// from the saved index and not checked since (its first read hashes it).
#[tokio::test]
async fn the_scrub_leaves_a_span_it_may_not_judge_now() {
    let (bench, _) = placed("trees-spans-scrub-left").await;
    bench.fill(1).await;
    let bench = bench.restarted(true).await;
    assert_eq!(
        scrubbed(&bench),
        ScrubPass::default(),
        "loaded, not checked"
    );
    let (_, offset, size) = bench.pack.blobs[1];
    let _ = bench.rig.cache.span_of(&bench.pack.key, offset, size);
    let hex = name_of(&bench.pack.key).hex;
    let object = {
        let index = locked(&bench.rig.cache.inner.index);
        index.partials.get(&hex).unwrap().object.clone()
    };
    let serial = locked(&bench.rig.cache.inner.index).extent_hold(&hex, &object);
    assert_eq!(
        scrubbed(&bench),
        ScrubPass::default(),
        "a fill writes to it"
    );
    {
        let mut index = locked(&bench.rig.cache.inner.index);
        let _ = index.extent_release(&hex, serial.unwrap());
    }
    assert_eq!(scrubbed(&bench).scrubbed, 1);

    bench.fill_all().await;
    assert!(bench.rig.has_file(&bench.pack.key), "whole in obj/");
    let flights = &bench.rig.cache.inner.flights;
    drop(locked(flights).insert(hex.clone(), Pending::never()));
    assert_eq!(scrubbed(&bench).scrubbed, 0, "a fill of the pack runs");
    drop(locked(flights).remove(&hex));
    assert_eq!(scrubbed(&bench).scrubbed, 4);
}

/// Asserts that a span filled again after it did not match is hashed from the disk before it is
/// given, and is not given when the drive lost the fill too (it says it took the bytes and the
/// file reads as zeros after): the open fails as a span that does not match, two mismatches are
/// counted, and the cache holds nothing of the pack.
#[tokio::test]
async fn a_span_the_drive_loses_again_is_not_served() {
    let (bench, id) = placed("trees-spans-lost-again").await;
    bench.fill(0).await;
    zero_blob(&bench, 0);
    let bench = bench.restarted(false).await;
    bench.rig.disk.set(Quirk::SyncLoses);
    let opened = bench.store.open_file(&id, "bin/tool").await;
    assert_eq!(
        opened.err(),
        Some(FetchError::Span(SpanError::Mismatch)),
        "never the zeros"
    );
    assert_eq!(mismatches(&bench), (2, 0));
    assert_eq!(bench.rig.cache.extents_held(), (0, 0));
}

/// Asserts that a pack whose entry was dropped for a span that did not match is pinned again for
/// the tree once the span is filled again: the drop took the pins with the entry.
#[tokio::test]
async fn a_pack_filled_again_is_pinned_again() {
    let bench = Bench::new("trees-spans-pins").await;
    bench.fill(0).await;
    let made = bench
        .store
        .create(bench.request(vec![s3_at("jobs/1/root/")]))
        .unwrap();
    zero_blob(&bench, 0);
    let bench = bench.restarted(false).await;
    let hex = name_of(&bench.pack.key).hex;
    let pinned = || locked(&bench.rig.cache.inner.index).pins.is_pinned(&hex);
    assert!(pinned(), "the store pinned its pack at its start");
    let open = bench.store.open_file(&made.placement, "bin/tool").await;
    assert!(open.unwrap().span.is_some());
    assert_eq!(mismatches(&bench), (1, 0));
    assert!(pinned(), "pinned again");
}
