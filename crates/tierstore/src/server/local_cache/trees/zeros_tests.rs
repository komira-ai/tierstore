//! A file of a placement whose span the cache records as filled while the pack's file holds zeros
//! there (the writes of an earlier process that the drive lost): the open is answered with the
//! file's true bytes, filled again from the upstream, never with the zeros.

use std::os::unix::fs::FileExt as _;

use super::super::Span;
use super::PlacementId;
use super::testing::{Bench, s3_at, zero};
use crate::Op;

/// A bench with the small tree placed, and its placement.
async fn placed(name: &str) -> (Bench, PlacementId) {
    let bench = Bench::new(name).await;
    let made = bench
        .store
        .create(bench.request(vec![s3_at("jobs/1/root/")]))
        .unwrap();
    (bench, made.placement)
}

/// The span of the blob `blob` that the cache of `bench` holds.
fn held(bench: &Bench, blob: usize) -> Span {
    let (_, offset, size) = &bench.pack.blobs[blob];
    let span = bench.rig.cache.span_of(&bench.pack.key, *offset, *size);
    span.expect("the span is held")
}

/// The `len` bytes of `span`'s file from its offset.
fn read(span: &Span, len: u64) -> Vec<u8> {
    let mut bytes = vec![0; usize::try_from(len).unwrap()];
    let file = std::fs::File::open(&span.path).unwrap();
    file.read_exact_at(&mut bytes, span.offset).unwrap();
    bytes
}

/// The bytes the open of `path` of the placement `id` gives, read from its span.
async fn opened(bench: &Bench, id: &PlacementId, path: &str) -> Vec<u8> {
    let open = bench.store.open_file(id, path).await.unwrap();
    read(open.span.as_ref().expect("a span"), open.size)
}

/// Asserts that, after a restart, a file whose span of an entry by extents holds zeros where its
/// record says it is filled opens with its true bytes: the span is filled again from the
/// upstream (one more GET), and the pack's file holds the bytes after the open.
#[tokio::test]
async fn a_span_of_zeros_in_an_entry_by_extents_opens_with_its_true_bytes() {
    let (bench, id) = placed("trees-zeros-extents").await;
    bench.fill(0).await;
    let (_, _, size) = bench.pack.blobs[0];
    zero(&held(&bench, 0), size);
    let bench = bench.restarted(false).await;
    let gets = bench.rig.calls(Op::Get);
    assert_eq!(opened(&bench, &id, "bin/tool").await, bench.pack.content(0));
    assert!(bench.rig.calls(Op::Get) > gets, "the span was filled again");
    assert_eq!(read(&held(&bench, 0), size), bench.pack.content(0));
}

/// Asserts the same of a pack the cache holds whole in `obj/` (every blob filled, so the entry was
/// moved there) whose middle blob's span holds zeros, after a restart that loads the saved
/// index: the file opens with its true bytes, and so does its neighbour.
#[tokio::test]
async fn a_span_of_zeros_in_a_whole_pack_opens_with_its_true_bytes() {
    let (bench, id) = placed("trees-zeros-whole").await;
    bench.fill_all().await;
    let whole = held(&bench, 1);
    assert!(whole.whole, "the pack was moved into obj/");
    zero(&whole, bench.pack.blobs[1].2);
    let bench = bench.restarted(true).await;
    assert_eq!(
        opened(&bench, &id, "bin/other").await,
        bench.pack.content(1)
    );
    assert_eq!(
        opened(&bench, &id, "lib/deep/data").await,
        bench.pack.content(2)
    );
}
