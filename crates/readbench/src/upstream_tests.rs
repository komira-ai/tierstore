use std::future::Future as _;
use std::sync::Arc;
use std::task::Poll;

use futures::StreamExt as _;
use futures::task::noop_waker_ref;
use tierstore_fetch_api::ids::PackKey;
use tierstore_fetch_api::upstream::DeviceRef;
use tierstore_format::ids::NodeId;

use super::{BodyStream, PartBody, PartTimer, Recorder, generation_of, status_of};
use crate::Error;
use crate::clock::ManualClock;

/// The body of a part of `want` bytes asked for now, whose answer gives `inner`.
fn part(recorder: &Arc<Recorder>, want: u64, inner: BodyStream) -> PartBody {
    let clock = ManualClock::new(0);
    let timer = PartTimer::start(clock, Arc::clone(recorder), "n1d1".into(), "demand".into());
    PartBody {
        inner,
        key: PackKey("k".into()),
        device: DeviceRef::Hot(NodeId(1)),
        want,
        got: 0,
        first: None,
        done: false,
        timer,
    }
}

fn http(why: &str) -> Error {
    Error::Http {
        url: "u".into(),
        why: why.into(),
    }
}

#[test]
fn an_etag_of_32_hex_digits_is_the_generation_itself() {
    let g = generation_of("00112233445566778899aabbccddeeff");
    assert_eq!(g.0[0], 0x00);
    assert_eq!(g.0[15], 0xff);
    assert_eq!(g.0[7], 0x77);
}

#[test]
fn any_other_etag_is_the_digest_of_its_text() {
    let a = generation_of("not hex");
    assert_eq!(a, generation_of("not hex"));
    assert_ne!(a, generation_of("not hex either"));
    // 8 hex digits decode, but to too few bytes.
    assert_ne!(generation_of("00112233").0[..4], [0, 0x11, 0x22, 0x33]);
    // The first 16 bytes of the SHA-256 of "abc".
    assert_eq!(
        hex::encode(generation_of("abc").0),
        "ba7816bf8f01cfea414140de5dae2223"
    );
}

#[test]
fn a_status_is_read_from_the_error_the_client_makes_for_it() {
    assert_eq!(status_of(&http("status 503")), Some(503));
    assert_eq!(status_of(&http("status x")), None);
    assert_eq!(status_of(&http("transport: refused")), None);
    assert_eq!(status_of(&Error::Usage("status 503".into())), None);
}

/// A body whose source has nothing to give yet is pending, and is not recorded until it ends.
#[test]
fn a_body_with_nothing_yet_is_pending_and_unrecorded() {
    let recorder = Recorder::new();
    let mut body = part(&recorder, 4, futures::stream::pending().boxed());
    let mut cx = std::task::Context::from_waker(noop_waker_ref());
    assert!(matches!(body.poll_next_unpin(&mut cx), Poll::Pending));
    assert!(recorder.parts().is_empty());
    drop(body);
    let parts = recorder.parts();
    assert_eq!(parts.len(), 1);
    assert!(!parts[0].ok);
}

/// Asserts that `settled` waits while a part is open: a body whose last bytes were taken but
/// that was not polled to its end, and a timer whose part was given up before its answer (its
/// task aborted); and that it returns once both are closed, with the part written down.
#[tokio::test]
async fn settled_waits_until_every_part_asked_for_is_closed() {
    let recorder = Recorder::new();
    let bytes = bytes::Bytes::from_static(b"ab");
    let mut whole = part(&recorder, 2, futures::stream::iter([Ok(bytes)]).boxed());
    let given_up = PartTimer::start(
        ManualClock::new(0),
        Arc::clone(&recorder),
        "n1d1".into(),
        "demand".into(),
    );
    let mut settled = Box::pin(recorder.settled());
    let mut cx = std::task::Context::from_waker(noop_waker_ref());
    assert!(settled.as_mut().poll(&mut cx).is_pending());

    // The last bytes are taken, but the body has not been polled to its end.
    assert!(matches!(whole.next().await, Some(Ok(_))));
    assert!(recorder.parts().is_empty());
    assert!(settled.as_mut().poll(&mut cx).is_pending());

    assert!(whole.next().await.is_none());
    drop(whole);
    assert_eq!(recorder.parts().len(), 1);
    assert!(settled.as_mut().poll(&mut cx).is_pending());

    drop(given_up);
    assert!(settled.as_mut().poll(&mut cx).is_ready());
    assert_eq!(recorder.bytes(), 2);
    assert!(recorder.parts()[0].ok);
    // Nothing open: a wait returns at once.
    recorder.settled().await;
}
