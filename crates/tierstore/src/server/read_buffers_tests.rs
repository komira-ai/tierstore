//! The pool of read buffers: buffers used again with the allocation they grew to, lanes taken
//! whole, readers past the pool's size that wait and all finish, the waits counted, a buffer made
//! into bytes given back with the last of them, a blocking take, and the two families.

use std::sync::Arc;
use std::sync::mpsc;

use futures::FutureExt as _;

use super::{ReadBuffers, acquired, render};

const MIB: usize = 1 << 20;

/// Yields to the runtime until `done` holds: the tasks of the test progress meanwhile.
async fn until(mut done: impl FnMut() -> bool) {
    while !done() {
        tokio::task::yield_now().await;
    }
}

/// Asserts that a buffer given back is the next one taken, empty, with its allocation and the
/// bytes a read left in it, so that a read into it again writes over them with no zeroing; that
/// a buffer grows for a longer read and keeps what it held, and is cut to what was read; and that
/// the pool counts the buffers its lanes hold.
#[tokio::test]
async fn a_buffer_given_back_is_used_again_with_its_allocation() {
    let pool = ReadBuffers::new(2);
    assert_eq!(pool.in_use(), 0);
    let lane = pool.lane(1).await;
    assert_eq!(pool.in_use(), 1);
    let mut first = lane.take().await;
    assert!(first.is_empty());
    first.fill(MIB).fill(7);
    let at = first.as_ptr();
    drop(first);
    let mut again = lane.take().await;
    assert!(again.is_empty());
    let into = again.fill(MIB);
    assert_eq!((into.as_ptr(), into[MIB - 1]), (at, 7));
    into[0] = 1;
    again.truncate(1);
    assert_eq!(&again[..], [1]);
    again.truncate(5);
    assert_eq!(again.len(), 1);
    let grown = again.fill(MIB + 1);
    assert_eq!((grown[MIB - 1], grown[MIB]), (7, 0));
    assert_eq!(again.as_ref().len(), MIB + 1);
    drop(again);
    drop(lane);
    assert_eq!((pool.in_use(), pool.waits()), (0, 0));
}

/// Asserts that a lane asks for at least one buffer and at most the pool's size, so that a lane
/// larger than the pool does not wait for ever, and that a pool has at least one buffer.
#[tokio::test]
async fn a_lane_holds_at_least_one_buffer_and_at_most_the_pool() {
    let pool = ReadBuffers::new(2);
    let whole = pool.lane(5).await;
    assert_eq!(pool.in_use(), 2);
    drop(whole);
    let one = pool.lane(0).await;
    assert_eq!(pool.in_use(), 1);
    drop(one);
    let least = ReadBuffers::new(0);
    let _lane = least.lane(1).await;
    assert_eq!(least.in_use(), 1);
}

/// Asserts that a reader whose lane's buffers are all taken, the pool holding none past them,
/// waits, counted, and takes the buffer of its lane given back.
#[tokio::test]
async fn a_take_from_a_full_lane_of_a_full_pool_waits_for_its_own_buffer() {
    let pool = ReadBuffers::new(2);
    let lane = pool.lane(2).await;
    let (mut a, b) = (lane.take().await, lane.take().await);
    a.fill(8);
    let mut third = Box::pin(lane.take());
    assert!((&mut third).now_or_never().is_none());
    assert_eq!((pool.in_use(), pool.waits()), (2, 1));
    let at = a.as_ptr();
    drop(a);
    let mut c = third.now_or_never().unwrap();
    assert_eq!(c.fill(8).as_ptr(), at);
    drop((b, c));
    drop(lane);
    assert_eq!((pool.in_use(), pool.waits()), (0, 1));
}

/// Asserts that a reader whose consumer keeps every buffer of its lane takes a buffer of the pool
/// past its lane at once while the pool has one free, with no wait: a consumer that keeps the
/// pieces of a body until its end does not wait on its own reader. The buffer past the lane goes
/// back to the pool, not to the lane.
#[tokio::test]
async fn a_take_past_a_full_lane_takes_a_free_buffer_of_the_pool() {
    let pool = ReadBuffers::new(4);
    let lane = pool.lane(2).await;
    let kept: Vec<_> = vec![
        lane.take().await,
        lane.take().await,
        lane.take().await,
        lane.take().await,
    ];
    assert_eq!((pool.in_use(), pool.waits()), (4, 0));
    let mut fifth = Box::pin(lane.take());
    assert!((&mut fifth).now_or_never().is_none());
    drop(kept);
    let fifth = fifth.now_or_never().unwrap();
    // The lane's two: the buffer of the pool the wait was given too goes back.
    assert_eq!(pool.in_use(), 2);
    drop(fifth);
    drop(lane);
    assert_eq!((pool.in_use(), pool.waits()), (0, 1));
}

/// Asserts that a reader waiting past its full lane takes the buffer another reader gives back to
/// the pool, when that comes first.
#[tokio::test]
async fn a_take_past_a_full_lane_takes_a_buffer_another_reader_gives_back() {
    let pool = ReadBuffers::new(3);
    let other = pool.lane(1).await;
    let lane = pool.lane(2).await;
    let kept = (lane.take().await, lane.take().await);
    let mut third = Box::pin(lane.take());
    assert!((&mut third).now_or_never().is_none());
    drop(other);
    let past = third.now_or_never().unwrap();
    assert_eq!((pool.in_use(), pool.waits()), (3, 1));
    drop((kept, past));
    drop(lane);
    assert_eq!(pool.in_use(), 0);
}

/// Asserts that eight readers of a pool of two all finish, the six that found no buffer free
/// waiting for one and counted; and that a lane larger than what is free waits whole and then
/// gets all its buffers.
#[tokio::test]
async fn readers_past_the_pools_size_wait_and_all_finish() {
    let pool = ReadBuffers::new(2);
    let held = (pool.lane(1).await, pool.lane(1).await);
    let readers: Vec<_> = (0..6u8)
        .map(|n| {
            let pool = Arc::clone(&pool);
            tokio::spawn(async move {
                let lane = pool.lane(1).await;
                let mut buf = lane.take().await;
                buf.fill(MIB);
                n
            })
        })
        .collect();
    until(|| pool.waits() == 6).await;
    assert_eq!(pool.in_use(), 2);
    drop(held);
    let mut got = Vec::new();
    for reader in readers {
        got.push(reader.await.unwrap());
    }
    got.sort_unstable();
    assert_eq!(got, [0, 1, 2, 3, 4, 5]);
    assert_eq!((pool.in_use(), pool.waits()), (0, 6));

    let three = ReadBuffers::new(3);
    let first = three.lane(2).await;
    let second = tokio::spawn({
        let three = Arc::clone(&three);
        async move {
            let lane = three.lane(2).await;
            let both = (lane.take().await, lane.take().await);
            both.0.len() + both.1.len()
        }
    });
    until(|| three.waits() == 1).await;
    assert!(!second.is_finished());
    drop(first);
    assert_eq!(second.await.unwrap(), 0);
    assert_eq!(three.in_use(), 0);
}

/// Asserts that a buffer made into bytes is given back only when the last of them, a slice
/// included, is dropped, and that the next take finds its allocation.
#[tokio::test]
async fn bytes_of_a_buffer_give_it_back_with_the_last_of_them() {
    let pool = ReadBuffers::new(1);
    let lane = pool.lane(1).await;
    let mut buf = lane.take().await;
    buf.fill(10).copy_from_slice(b"cell bytes");
    let at = buf.as_ptr();
    let bytes = buf.into_bytes();
    let slice = bytes.slice(5..);
    drop(bytes);
    assert_eq!(&slice[..], b"bytes");
    assert!(lane.take().now_or_never().is_none());
    drop(slice);
    let mut again = lane.take().now_or_never().unwrap();
    again.fill(10);
    assert_eq!((&again[..], again.as_ptr()), (&b"cell bytes"[..], at));
}

/// Asserts that a buffer shows and compares as the bytes read, not as the buffer it grew to.
#[tokio::test]
async fn a_buffer_shows_and_compares_as_its_bytes_read() {
    let pool = ReadBuffers::new(1);
    let mut buf = pool.lane(1).await.take().await;
    buf.fill(MIB).fill(9);
    buf.fill(3).copy_from_slice(&[1, 2, 3]);
    assert_eq!(format!("{buf:?}"), "[1, 2, 3]");
    assert_eq!(buf, [1, 2, 3]);
    assert_eq!(buf, vec![1, 2, 3]);
    assert_ne!(buf, [1, 2, 3, 9]);
}

/// Asserts that a blocking take on a thread of its own waits while the pool has no buffer free,
/// is counted, and returns once one is given back.
#[test]
fn a_blocking_take_waits_on_its_thread_for_a_buffer() {
    let pool = ReadBuffers::new(1);
    let held = pool.take_blocking();
    let (tx, rx) = mpsc::channel();
    let taker = std::thread::spawn({
        let pool = Arc::clone(&pool);
        move || {
            let mut buf = pool.take_blocking();
            buf.fill(1);
            tx.send(buf.len()).unwrap();
        }
    });
    while pool.waits() == 0 {
        std::thread::yield_now();
    }
    assert!(rx.try_recv().is_err());
    drop(held);
    assert_eq!(rx.recv().unwrap(), 1);
    taker.join().unwrap();
    assert_eq!((pool.in_use(), pool.waits()), (0, 1));
}

/// Asserts that the permits of a closed semaphore, which the pool never closes, are waited for
/// and never given: a reader is never handed a buffer the pool does not have.
#[tokio::test]
async fn a_closed_semaphore_gives_no_permit() {
    let closed = Arc::new(tokio::sync::Semaphore::new(1));
    closed.close();
    let refused = closed.acquire_owned().await;
    assert!(refused.is_err());
    assert!(acquired(refused).now_or_never().is_none());
}

/// Asserts the two families exactly, under the names the front gives them.
#[tokio::test]
async fn the_families_are_the_buffers_held_and_the_waits() {
    let pool = ReadBuffers::new(3);
    let _lane = pool.lane(2).await;
    assert_eq!(
        render(&pool, "x_in_use", "x_waits_total"),
        "# TYPE x_in_use gauge\nx_in_use 2\n# TYPE x_waits_total counter\nx_waits_total 0\n"
    );
}
