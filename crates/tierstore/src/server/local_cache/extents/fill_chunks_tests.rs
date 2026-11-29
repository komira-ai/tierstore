//! A range fill of many chunks: how many it asks of the upstream at once, the order it takes them
//! in, and what a chunk that fails part way through leaves.

use std::sync::atomic::Ordering;

use tokio::task::JoinHandle;

use super::super::pack_testing::Pack;
use super::super::testing::{Rig, digest, until};
use super::fill::CHUNKS_AT_ONCE;
use super::fill_tests::{data, fill, pack_in};
use super::{RangeError, RangeWant};
use crate::Op;

/// A pack of 6000 bytes in `rig`, read below in chunks of 500 bytes.
async fn pack_of(rig: &Rig) -> Pack {
    Pack::put(rig, "cas/pack/chunks", &[1000, 2000, 3000]).await
}

/// A fill of the first 5000 bytes of `pack`, under the digest of their true bytes, on a task of
/// its own.
fn spawn_fill(rig: &Rig, pack: &Pack) -> JoinHandle<Result<(), RangeError>> {
    let cache = rig.cache.clone();
    let (key, sha) = (pack.key.clone(), digest(&pack.bytes()[..5000]));
    tokio::spawn(async move {
        let want = RangeWant {
            pack: &key,
            known: None,
            offset: 0,
            len: 5000,
            sha256: &sha,
        };
        cache.fill_range(&want).await
    })
}

/// Lets the task that holds the fill run as far as it can before the test looks again.
async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// Asserts that a range of ten chunks asks the upstream for four of them at once and no more: with
/// every read held, four GETs are asked and the fifth is not; each chunk that comes back lets one
/// more be asked; and once all are let go the range is kept with the bytes of the pack, under the
/// digest of the whole range, the chunks having been asked in the order of their offsets.
#[tokio::test]
async fn a_range_of_many_chunks_is_read_four_chunks_at_a_time() {
    let rig = Rig::with("tsext-chunks-at-once", |config| config.fill_chunk = 500);
    let pack = pack_of(&rig).await;
    let gate = rig.tamper.hold_key(&pack.key);
    let filling = spawn_fill(&rig, &pack);
    until("four chunks asked", || rig.calls(Op::Get) == 4).await;
    settle().await;
    assert_eq!(CHUNKS_AT_ONCE, 4);
    assert_eq!(rig.calls(Op::Get), 4);
    gate.add_permits(1);
    until("a fifth chunk asked", || rig.calls(Op::Get) == 5).await;
    settle().await;
    assert_eq!(rig.calls(Op::Get), 5);
    gate.add_permits(64);
    assert_eq!(filling.await.unwrap(), Ok(()));
    let asked: Vec<_> = (0..10).map(|n| Some((n * 500, 500))).collect();
    assert_eq!(rig.upstream.get_ranges(), asked);
    let file = std::fs::read(data(&rig, &pack)).unwrap();
    assert_eq!(file[..5000], pack.bytes()[..5000]);
    assert_eq!(rig.cache.extents_held(), (1, 5000));
}

/// Asserts that a chunk that fails while others are in flight fails the fill: the first chunk comes
/// back, the second fails, the fill is `Upstream(503)`, no chunk after the fifth is asked, and
/// nothing is kept, so a later fill of the same range reads it again and keeps it.
#[tokio::test]
async fn a_chunk_that_fails_ends_the_fill_and_keeps_nothing() {
    let rig = Rig::with("tsext-chunks-fail", |config| config.fill_chunk = 500);
    let pack = pack_of(&rig).await;
    let gate = rig.tamper.hold_key(&pack.key);
    let filling = spawn_fill(&rig, &pack);
    until("four chunks asked", || rig.calls(Op::Get) == 4).await;
    gate.add_permits(1);
    until("a fifth chunk asked", || rig.calls(Op::Get) == 5).await;
    rig.tamper.fail_once.store(true, Ordering::SeqCst);
    gate.add_permits(1);
    assert_eq!(filling.await.unwrap(), Err(RangeError::Upstream(503)));
    assert_eq!(rig.calls(Op::Get), 5);
    assert_eq!(rig.cache.extents_held(), (0, 0));
    gate.add_permits(64);
    fill(&rig, &pack, 0, 5000).await.unwrap();
    assert_eq!(rig.cache.extents_held(), (1, 5000));
}

/// Asserts that a chunk the upstream gives short while later chunks are in flight ends the fill as
/// `short`: four chunks are asked, the first comes back one byte short, the fill is `Short`, no
/// fifth chunk is asked, and nothing is kept.
#[tokio::test]
async fn a_short_chunk_among_chunks_in_flight_ends_the_fill() {
    let rig = Rig::with("tsext-chunks-short", |config| config.fill_chunk = 500);
    let pack = pack_of(&rig).await;
    let gate = rig.tamper.hold_key(&pack.key);
    let filling = spawn_fill(&rig, &pack);
    until("four chunks asked", || rig.calls(Op::Get) == 4).await;
    rig.tamper.short.store(true, Ordering::SeqCst);
    gate.add_permits(1);
    assert_eq!(filling.await.unwrap(), Err(RangeError::Short));
    assert_eq!(rig.calls(Op::Get), 4);
    assert_eq!(rig.cache.extents_held(), (0, 0));
}

/// Asserts that a range that starts inside a chunk and is not a whole number of chunks is asked
/// from its own first byte in chunks of the size, the last one what is left, and is kept with the
/// pack's bytes: 4500 bytes from 250 in chunks of 1000 are five GETs, the last of 500 bytes.
#[tokio::test]
async fn a_range_from_inside_the_pack_ends_with_a_shorter_chunk() {
    let rig = Rig::with("tsext-chunks-offset", |config| config.fill_chunk = 1000);
    let pack = pack_of(&rig).await;
    fill(&rig, &pack, 250, 4750).await.unwrap();
    assert_eq!(
        rig.upstream.get_ranges(),
        [
            Some((250, 1000)),
            Some((1250, 1000)),
            Some((2250, 1000)),
            Some((3250, 1000)),
            Some((4250, 500))
        ]
    );
    let file = std::fs::read(data(&rig, &pack)).unwrap();
    assert_eq!(file[250..4750], pack.bytes()[250..4750]);
    assert_eq!(rig.cache.extents_held(), (1, 4500));
}

/// A fill of `[from, to)` of `pack`, under the digest of its true bytes, on a task of its own.
fn spawn_range(rig: &Rig, pack: &Pack, from: u64, to: u64) -> JoinHandle<Result<(), RangeError>> {
    let cache = rig.cache.clone();
    let (key, sha) = (
        pack.key.clone(),
        digest(&pack.bytes()[from as usize..to as usize]),
    );
    tokio::spawn(async move {
        let want = RangeWant {
            pack: &key,
            known: None,
            offset: from,
            len: to - from,
            sha256: &sha,
        };
        cache.fill_range(&want).await
    })
}

/// Asserts that the table of flights holds at most its bound and that a request past it is answered
/// `busy` at once: with room for two flights held at the upstream, a third range is refused with no
/// flight started (the gauge reads 2, the refusals 1), a request for a range that is in flight joins
/// it and is not refused, and when the upstream answers the table is empty and the refused range
/// fills. It would catch a request that starts a task whatever the table holds.
#[tokio::test]
async fn flights_past_the_bound_are_refused_busy_and_a_joining_request_is_not() {
    let rig = Rig::new("tsext-flights-bound");
    let pack = pack_in(&rig).await;
    rig.cache
        .inner
        .extents
        .flights_max
        .store(2, Ordering::Relaxed);
    let gate = rig.tamper.hold();
    let first = spawn_range(&rig, &pack, 0, 100);
    let second = spawn_range(&rig, &pack, 1000, 1100);
    until("two flights run", || {
        rig.cache.inner.extents.flights_running() == 2
    })
    .await;

    assert_eq!(fill(&rig, &pack, 2000, 2100).await, Err(RangeError::Busy));
    let joined = spawn_range(&rig, &pack, 0, 100);
    settle().await;
    let extents = &rig.cache.inner.extents;
    assert_eq!(extents.flights_running(), 2);
    assert_eq!(extents.counters.flights_refused.load(Ordering::Relaxed), 1);
    let text = rig.cache.metrics();
    assert!(
        text.contains("tierstore_cache_extent_flights 2\n"),
        "{text}"
    );
    assert!(
        text.contains("tierstore_cache_extent_flights_refused_total 1\n"),
        "{text}"
    );

    gate.add_permits(64);
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    joined.await.unwrap().unwrap();
    assert_eq!(rig.cache.inner.extents.flights_running(), 0);
    fill(&rig, &pack, 2000, 2100).await.unwrap();
}
