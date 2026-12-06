//! The format refresh off the answer path: while the heartbeat runs, a task of its own reads the
//! format object every half of `format_refresh`, and a put (or any other request) uses what was
//! kept and never reads the object itself.
//!
//! No test waits for time. The kept answer's age is judged by the runtime's clock, which each test
//! pauses and moves by hand; the heartbeat and the refresh wait on [`Stepped`] sleepers the test
//! steps, so each read of the format is one the test asked for.

use std::sync::Arc;
use std::time::Duration;

use super::heartbeat_tests::Stepped;
use super::plain_put_tests::{MARKS_FORMAT, Rig, body, is_busy};
use crate::journal::FORMAT_KEY;
use crate::{Backend, Error, Op, Phase};

const REFRESH: Duration = Duration::from_secs(5);

/// A rig over `MARKS_FORMAT` whose proxy keeps the format for `refresh` and whose waits (the
/// refresh's among them) are on `waits`, with its heartbeat started on a sleeper of its own and its
/// first beat (and the look at the format after it) made.
async fn beating(refresh: Duration, waits: &Arc<Stepped>) -> (Rig, Arc<Stepped>) {
    let waits = Arc::clone(waits);
    let rig = Rig::with(MARKS_FORMAT, move |config| {
        config.format_refresh = refresh;
        config.sleeper = waits;
    })
    .await;
    let beats = Stepped::new();
    assert!(rig.proxy.start_heartbeat(beats.clone()));
    beats.beat_done().await;
    (rig, beats)
}

/// The calls to the hot tier from the `from`th on, in order, on data keys and on the format
/// object: the proxy's other objects (its registration, the usage object the rig reads at every
/// use) are left out.
fn hot_calls_from(rig: &Rig, from: usize) -> Vec<(Op, String)> {
    rig.hot_faults
        .call_log()
        .split_off(from)
        .into_iter()
        .filter(|(_, key)| !key.starts_with('_') || key == FORMAT_KEY)
        .collect()
}

/// Returns once the background refresh has reached a wait on `waits`, and fails the test if it has
/// not after the runtime's other tasks have had many turns: a refresh that never waits never
/// started, and the test ends instead of hanging.
async fn reach(waits: &Stepped) {
    for _ in 0..64 {
        if waits.try_reached() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the background refresh of the format never reached its wait");
}

/// The calls of a plain put to the hot tier that does not hold `key`, over the memory hot tier
/// the rig has: the one write of the object (the one-wave put sends no HEAD before it).
fn put_of(key: &str) -> Vec<(Op, String)> {
    vec![(Op::Put, key.to_owned())]
}

fn format_read() -> (Op, String) {
    (Op::Get, FORMAT_KEY.to_owned())
}

/// Asserts that a put made after `format_refresh` has passed since the last read of the format
/// asks the hot tier for its object write and nothing else: the format object is not read on the
/// put's path while the background refresh runs.
#[tokio::test(start_paused = true)]
async fn a_put_after_format_refresh_has_passed_sends_no_format_read() {
    let waits = Stepped::new();
    let (rig, _beats) = beating(REFRESH, &waits).await;
    tokio::time::advance(REFRESH + Duration::from_secs(1)).await;

    let from = rig.hot_faults.call_log().len();
    rig.put("k", "v").await.unwrap();
    assert_eq!(hot_calls_from(&rig, from), put_of("k"));
    rig.proxy.stop_heartbeat().await;
}

/// Asserts that the background task waits half of `format_refresh` between its reads, so a read
/// that succeeds is kept before the answer it replaces is `format_refresh` old; that each of its
/// steps reads the format object once; and that a put follows what it read (here a pause of
/// writes) without reading the object itself.
#[tokio::test(start_paused = true)]
async fn the_background_task_reads_the_format_every_half_format_refresh_and_a_put_follows_it() {
    let waits = Stepped::new();
    let (rig, _beats) = beating(REFRESH, &waits).await;
    reach(&waits).await;
    assert_eq!(waits.asked(), [REFRESH / 2]);

    rig.hot_mem.delete(FORMAT_KEY).await.unwrap();
    rig.hot_mem
        .put(FORMAT_KEY, body(r#"{"phase":"drained"}"#))
        .await
        .unwrap();
    let from = rig.hot_faults.call_log().len();
    waits.next();
    reach(&waits).await;
    assert_eq!(waits.asked(), [REFRESH / 2, REFRESH / 2]);
    assert_eq!(hot_calls_from(&rig, from), [format_read()]);

    tokio::time::advance(REFRESH + Duration::from_secs(1)).await;
    let from = rig.hot_faults.call_log().len();
    let refused = rig.put("k", "v").await.unwrap_err();
    assert!(is_busy(&refused), "{refused:?}");
    assert!(hot_calls_from(&rig, from).is_empty());
    rig.proxy.stop_heartbeat().await;
}

/// Asserts that a background read that fails keeps what was kept before it, and that the put that
/// follows still reads nothing of the format: it is admitted on the last answer that was read, as a
/// failed read leaves it for every request.
#[tokio::test(start_paused = true)]
async fn a_failed_background_read_keeps_the_last_answer_and_a_put_still_reads_no_format() {
    let waits = Stepped::new();
    let (rig, _beats) = beating(REFRESH, &waits).await;
    reach(&waits).await;

    rig.hot_faults
        .fail_next_on(Op::Get, FORMAT_KEY, Error::Unavailable("down".to_owned()));
    waits.next();
    reach(&waits).await;
    tokio::time::advance(REFRESH * 3).await;

    let from = rig.hot_faults.call_log().len();
    rig.put("k", "v").await.unwrap();
    assert_eq!(hot_calls_from(&rig, from), put_of("k"));
    rig.proxy.stop_heartbeat().await;
}

/// Asserts that a background read the hot tier holds is cut once half of `format_refresh` has
/// passed (the task then waits again, and its next read follows that wait), and that a put made
/// while nothing newer was kept still reads no format and is admitted on the last answer.
#[tokio::test(start_paused = true)]
async fn a_background_read_the_store_holds_is_cut_at_half_the_refresh_and_a_put_reads_no_format() {
    let waits = Stepped::new();
    let (rig, _beats) = beating(REFRESH, &waits).await;
    reach(&waits).await;

    let held = rig.hot.gate(Op::Get, FORMAT_KEY, Phase::Pre);
    waits.next();
    held.parked().await;
    tokio::time::advance(REFRESH / 2).await;
    reach(&waits).await;
    assert_eq!(waits.asked(), [REFRESH / 2, REFRESH / 2]);

    tokio::time::advance(REFRESH).await;
    let from = rig.hot_faults.call_log().len();
    rig.put("k", "v").await.unwrap();
    assert_eq!(hot_calls_from(&rig, from), put_of("k"));
    rig.proxy.stop_heartbeat().await;
}

/// Asserts that while no read of the format has succeeded yet (the heartbeat's look after its first
/// beat failed), a put reads the format itself even though the background refresh runs: there is
/// no kept answer to use, and refusing the put for want of one would refuse every write of a proxy
/// that has just started.
#[tokio::test(start_paused = true)]
async fn a_put_before_any_read_of_the_format_has_succeeded_reads_it_itself() {
    let waits = Stepped::new();
    let rig = Rig::with(MARKS_FORMAT, {
        let waits = Arc::clone(&waits);
        move |config| {
            config.format_refresh = REFRESH;
            config.sleeper = waits;
        }
    })
    .await;
    rig.hot_faults
        .fail_next_on(Op::Get, FORMAT_KEY, Error::Unavailable("down".to_owned()));
    let beats = Stepped::new();
    assert!(rig.proxy.start_heartbeat(beats.clone()));
    beats.beat_done().await;

    let from = rig.hot_faults.call_log().len();
    rig.put("k", "v").await.unwrap();
    let mut expected = vec![format_read()];
    expected.extend(put_of("k"));
    assert_eq!(hot_calls_from(&rig, from), expected);
    rig.proxy.stop_heartbeat().await;
}

/// Asserts that a proxy whose `format_refresh` is zero (the kept answer is never fresh) starts no
/// background refresh, whose waits would be zero, and that its put reads the format as before.
#[tokio::test(start_paused = true)]
async fn a_zero_format_refresh_starts_no_background_read_and_a_put_reads_the_format() {
    let waits = Stepped::new();
    let (rig, _beats) = beating(Duration::ZERO, &waits).await;

    let from = rig.hot_faults.call_log().len();
    rig.put("k", "v").await.unwrap();
    let mut expected = vec![format_read()];
    expected.extend(put_of("k"));
    assert_eq!(hot_calls_from(&rig, from), expected);
    assert!(waits.asked().is_empty());
    rig.proxy.stop_heartbeat().await;
}

/// Asserts that the stop of the heartbeat ends the background refresh while it waits (the stop
/// returns, though its sleeper would never let it go), that it asks for no wait after that, and
/// that a put made after `format_refresh` has passed then reads the format itself again: with no
/// task to keep the answer fresh, the put does not use a stale one.
#[tokio::test(start_paused = true)]
async fn the_stop_of_the_heartbeat_ends_the_background_refresh_and_puts_read_the_format_again() {
    let waits = Stepped::new();
    let (rig, _beats) = beating(REFRESH, &waits).await;
    reach(&waits).await;

    rig.proxy.stop_heartbeat().await;
    assert_eq!(waits.asked(), [REFRESH / 2]);
    tokio::time::advance(REFRESH + Duration::from_secs(1)).await;

    let from = rig.hot_faults.call_log().len();
    rig.put("k", "v").await.unwrap();
    let mut expected = vec![format_read()];
    expected.extend(put_of("k"));
    assert_eq!(hot_calls_from(&rig, from), expected);
}
