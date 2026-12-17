//! The bounds of the OCI front at and past their limits: an upload holds at most
//! `MAX_UPLOAD_CHUNKS` chunks, and a call of the store that a client's leaving would not end
//! takes one of the detached slots. The chunk counts are read from the text of the front's
//! counters, the detached slots from the resource manager's row.

use bytes::Bytes;
use hyper::{Method, StatusCode};
use tierstore_limits::{Manager, Resource};

use super::bounds::MAX_UPLOAD_CHUNKS;
use super::push_tests::{Rig, digest_of, full};
use crate::Backend as _;
use crate::server::detached::MAX_DETACHED;

/// Whether the counters show `family` with `value`.
fn shows(rig: &Rig, family: &str, value: usize) -> bool {
    rig.metrics
        .render()
        .contains(&format!("\n{family} {value}\n"))
}

/// Stores `count` chunks of no bytes in the upload `id`, at the offsets from 1 on (so that the
/// offset 0, where the next chunk of the upload goes, is free).
async fn seed_chunks(rig: &Rig, id: &str, count: usize) {
    for offset in 1..=count {
        let key = format!("oci/uploads/{id}/c{offset:020}");
        rig.memory.put(&key, Bytes::new()).await.expect("a put");
    }
}

/// Asserts that an upload that holds one chunk fewer than the most takes one more, and that a
/// `PATCH` of an upload that holds the most is answered 400 `BLOB_UPLOAD_INVALID` naming the
/// limit, stores nothing, and is counted; that the chunks never pass the limit; and that the
/// upload, so full, is still ended by a `PUT`, which makes the blob and leaves nothing.
#[tokio::test]
async fn a_chunk_past_the_most_an_upload_holds_is_refused_and_the_upload_can_be_ended() {
    let rig = Rig::new();
    let id = rig.begin().await;
    seed_chunks(&rig, &id, MAX_UPLOAD_CHUNKS - 1).await;
    let session = Rig::session(&id);

    let last = rig.ask(Method::PATCH, &session, &[], full(b"ab")).await;
    assert_eq!(last.status, StatusCode::ACCEPTED, "{}", last.text());
    let held = rig.staged().await.len();
    assert_eq!(
        held,
        MAX_UPLOAD_CHUNKS + 1,
        "the chunks and the session's begin"
    );

    let over = rig.ask(Method::PATCH, &session, &[], full(b"cd")).await;
    let (_, detail) = over.assert_error(StatusCode::BAD_REQUEST, "BLOB_UPLOAD_INVALID");
    assert_eq!(detail["most"], MAX_UPLOAD_CHUNKS);
    assert_eq!(detail["chunks"], MAX_UPLOAD_CHUNKS);
    assert_eq!(
        rig.staged().await.len(),
        held,
        "the refused chunk was not stored"
    );
    assert!(shows(
        &rig,
        "tierstore_oci_upload_chunks_most",
        MAX_UPLOAD_CHUNKS
    ));
    assert!(shows(&rig, "tierstore_oci_upload_chunks_refused_total", 1));

    let end = format!("{session}?digest={}", digest_of(b"ab"));
    let done = rig.send(Method::PUT, &end).await;
    assert_eq!(done.status, StatusCode::CREATED, "{}", done.text());
    assert_eq!(
        rig.blob(&digest_of(b"ab")).await.as_deref(),
        Some(b"ab".as_slice())
    );
    assert!(rig.staged().await.is_empty());
}

/// Asserts that a chunk and a monolithic upload that find every detached slot taken are answered
/// 503 `UNAVAILABLE` with `Retry-After`, store nothing, and are counted in the detached slots' row
/// of the resource manager; that the slots held stay at the limit; and that once a slot is free a
/// chunk is taken and gives the slot back.
#[tokio::test]
async fn a_push_over_the_detached_slots_is_refused_before_it_stores() {
    let rig = Rig::new();
    let id = rig.begin().await;
    let session = Rig::session(&id);
    let manager = Manager::unlimited();
    rig.metrics.bounds.slots.report_to(&manager);
    let row = || manager.row(Resource::DetachedSlots);
    let mut held: Vec<_> = (0..MAX_DETACHED)
        .map(|_| rig.metrics.bounds.slots.take().expect("a free slot"))
        .collect();
    assert_eq!(row().held, MAX_DETACHED as u64);

    let chunk = rig.ask(Method::PATCH, &session, &[], full(b"ab")).await;
    chunk.assert_error(StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE");
    assert_eq!(chunk.header("retry-after"), "1");
    let monolithic = format!("/v2/app/blobs/uploads/?digest={}", digest_of(b"ab"));
    let whole = rig.ask(Method::POST, &monolithic, &[], full(b"ab")).await;
    whole.assert_error(StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE");
    assert_eq!(whole.header("retry-after"), "1");
    assert_eq!(rig.staged().await.len(), 1, "only the session's begin");
    assert!(rig.blob(&digest_of(b"ab")).await.is_none());
    assert_eq!(row().held, MAX_DETACHED as u64);
    assert_eq!(row().refusals, 2);

    held.pop();
    let taken = rig.ask(Method::PATCH, &session, &[], full(b"ab")).await;
    assert_eq!(taken.status, StatusCode::ACCEPTED, "{}", taken.text());
    assert_eq!(row().held, MAX_DETACHED as u64 - 1);
    assert_eq!(row().refusals, 2);
}
