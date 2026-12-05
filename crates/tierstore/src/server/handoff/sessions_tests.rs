//! The bounds of the control socket's conversations: the deadlines on a silent peer, the limit on
//! how many are open, and the gauges.

use std::time::Duration;

use futures::FutureExt as _;
use tokio::net::UnixStream;

use crate::server::handoff::testing::{
    ask, connect, listening, scratch, send, settle, socket, texts, within,
};
use crate::server::handoff::{Front, Offer, wire};

use super::{ACK_WAIT, FIRST_FRAME_WAIT, MOST_SESSIONS, Sessions};

/// A wait that only a hung test reaches.
const NEVER: Duration = Duration::from_secs(3600);

/// A deadline of the tests that runs out on the paused clock (no real time passes).
const SHORT: Duration = Duration::from_secs(5);

/// An offer of one S3 socket with room for `most` conversations and the waits `first` and `ack`,
/// serving; its count of conversations.
fn serving(
    path: &std::path::Path,
    (most, first, ack): (usize, Duration, Duration),
) -> (tokio::task::JoinHandle<()>, std::sync::Arc<Sessions>) {
    let (s3, _) = listening();
    let offer = Offer::bind(path, vec![socket(Front::S3, &s3)])
        .unwrap()
        .with_session_bounds(most, first, ack);
    let sessions = offer.sessions();
    (tokio::spawn(offer.serve()), sessions)
}

/// Waits until `n` conversations are open.
async fn open_is(sessions: &Sessions, n: usize) {
    within("the open conversations", async {
        while sessions.open() != n {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// Whether `stream` has something to read now (a frame, or the end of the connection).
fn readable(stream: &UnixStream) -> bool {
    stream.readable().now_or_never().is_some()
}

/// Asserts the constants: sixteen conversations, a first request within thirty seconds and an
/// answer to the offer within five minutes.
#[test]
fn the_limits_are_the_documented_ones() {
    assert_eq!(MOST_SESSIONS, 16);
    assert_eq!(FIRST_FRAME_WAIT, Duration::from_secs(30));
    assert_eq!(ACK_WAIT, Duration::from_secs(300));
}

/// Asserts that a process whose offer does not report shows nothing, and that one that does shows
/// the four families, the limit as it was set, in the exact text.
#[test]
fn the_families_show_only_for_an_offer_that_reports() {
    let sessions = Sessions::new(2);
    assert_eq!(sessions.render(), "");
    sessions.show();
    sessions.opened(1);
    sessions.note_full();
    assert_eq!(
        sessions.render(),
        "# TYPE tierstore_handoff_sessions_open gauge\ntierstore_handoff_sessions_open 1\n\
         # TYPE tierstore_handoff_sessions_limit gauge\ntierstore_handoff_sessions_limit 2\n\
         # TYPE tierstore_handoff_sessions_full_total counter\n\
         tierstore_handoff_sessions_full_total 1\n\
         # TYPE tierstore_handoff_sessions_expired_total counter\n\
         tierstore_handoff_sessions_expired_total 0\n"
    );
}

/// Asserts that a connection that sends nothing is closed by the instance once the first-request
/// deadline has run out, is counted, and leaves the instance able to be taken from.
#[tokio::test(start_paused = true)]
async fn a_connection_silent_before_its_request_is_closed_and_counted() {
    let (_dir, path) = scratch();
    let (serve, sessions) = serving(&path, (MOST_SESSIONS, SHORT, NEVER));
    let silent = connect(&path).await;
    let ended = within("the silent connection's end", wire::recv(&silent)).await;
    assert_eq!(ended.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    settle().await;
    assert_eq!((sessions.expired(), sessions.open()), (1, 0));

    let taker = connect(&path).await;
    let offer = ask(&taker, &["take 1"]).await;
    assert_eq!(offer.lines[0], "offer");
    let done = ask(&taker, &["ack"]).await;
    assert_eq!(texts(&done.lines), vec!["done"]);
    within("the serve's end", serve).await.unwrap();
    assert_eq!(
        sessions.expired(),
        1,
        "a taker that completes expires nothing"
    );
}

/// Asserts that a taker that reads the offer and then says nothing is closed once the answer's
/// deadline has run out, is counted, and lets go of the one taker's place: the next taker is
/// offered the sockets, not refused as "another taker is taking the sockets".
#[tokio::test(start_paused = true)]
async fn a_taker_silent_after_the_offer_is_closed_and_the_next_one_is_offered() {
    let (_dir, path) = scratch();
    let (serve, sessions) = serving(&path, (MOST_SESSIONS, NEVER, SHORT));
    let silent = connect(&path).await;
    let offer = ask(&silent, &["take 1"]).await;
    assert_eq!(offer.lines[0], "offer");
    let ended = within("the silent taker's end", wire::recv(&silent)).await;
    assert_eq!(ended.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    settle().await;
    assert_eq!((sessions.expired(), sessions.open()), (1, 0));

    let taker = connect(&path).await;
    let offer = ask(&taker, &["take 1"]).await;
    assert_eq!(
        offer.lines[0], "offer",
        "the place of the silent taker is free"
    );
    let done = ask(&taker, &["ack"]).await;
    assert_eq!(texts(&done.lines), vec!["done"]);
    within("the serve's end", serve).await.unwrap();
}

/// Asserts the limit of two: two silent connections fill it, a third (with its request sent) is
/// not answered while they are open, is answered when one ends, and the open conversations never
/// pass two; a fourth then waits for the next end the same way; every connection that waited is
/// served in the end, none is refused or closed, and the gauges say so.
#[tokio::test]
async fn a_connection_past_the_limit_waits_and_is_served_when_one_ends() {
    let (_dir, path) = scratch();
    let (serve, sessions) = serving(&path, (2, NEVER, NEVER));
    let first = connect(&path).await;
    let second = connect(&path).await;
    open_is(&sessions, 2).await;

    let third = connect(&path).await;
    send(&third, &["take 1"]).await;
    settle().await;
    assert!(!readable(&third), "one past the limit waits, unanswered");
    assert_eq!(
        sessions.open(),
        2,
        "the open conversations stay at the limit"
    );
    assert!(sessions.full() >= 1);

    drop(first);
    let offer = within("the third's offer", wire::recv(&third))
        .await
        .unwrap();
    assert_eq!(
        offer.lines[0], "offer",
        "room freed is taken by the one that waited"
    );
    assert_eq!(sessions.open(), 2);

    let fourth = connect(&path).await;
    send(&fourth, &["take 1"]).await;
    settle().await;
    assert!(!readable(&fourth), "the limit holds again");
    assert_eq!(sessions.open(), 2);
    drop(second);
    // The third holds the offer: the fourth is answered, as any second taker is.
    let answer = within("the fourth's answer", wire::recv(&fourth))
        .await
        .unwrap();
    assert_eq!(
        texts(&answer.lines),
        vec!["refused", "another taker is taking the sockets"]
    );
    send(&third, &["nak"]).await;
    drop(third);
    drop(fourth);
    open_is(&sessions, 0).await;
    assert!(
        sessions
            .render()
            .contains("tierstore_handoff_sessions_limit 2\n")
    );
    serve.abort();
}

/// Asserts that a taker is served and takes the sockets while the instance has the other place
/// held by a silent connection, and while it is at its limit once the taker is in: the
/// instance's last place is never kept from the taker that comes first.
#[tokio::test]
async fn a_real_taker_takes_the_offer_beside_a_silent_connection() {
    let (_dir, path) = scratch();
    let (serve, sessions) = serving(&path, (2, NEVER, NEVER));
    let silent = connect(&path).await;
    let taker = connect(&path).await;
    let offer = ask(&taker, &["take 1"]).await;
    assert_eq!(offer.lines[0], "offer");
    assert_eq!(sessions.open(), 2);
    let done = ask(&taker, &["ack"]).await;
    assert_eq!(texts(&done.lines), vec!["done"]);
    within("the serve's end", serve).await.unwrap();
    drop(silent);
}
