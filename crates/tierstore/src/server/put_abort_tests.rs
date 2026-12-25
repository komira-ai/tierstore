//! A put through the S3 front straight over an S3 tier (no hot tier) whose body is refused: it
//! stops coming for the idle time (at once, or after some bytes), the client goes away, or it comes
//! slower than the least rate. The tier is the loopback S3 service made to keep a PUT cut short
//! that has no `Content-Type`, as SeaweedFS 4.54 does, and the look after the cut PUT fails (its
//! HEAD is answered 500), as one does that comes before the store made the object or finds no
//! place. Each put is answered with its refusal, leaves no object under the key, and the next
//! create-only put of the whole body is taken.
//!
//! The waits are not real: the clock is paused only once the tier has read the head of the PUT the
//! server sends it, so the server then waits for nothing but its idle timer; it is resumed once
//! the tier has seen the PUT cut. A body the test ends ends when the test says so.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt as _;
use hyper::body::{Body, Frame};
use hyper::{Request, StatusCode};
use objstore_s3::ObjectKey;
use objstore_s3::s3::fake::{Failure, FakeS3};
use tokio::sync::oneshot;

use crate::s3::{Addressing, Capabilities, Credentials, S3Config, S3Tuning};
use crate::server::auth::{sign, sign_claiming};
use crate::server::testing::{BUCKET, KEY_ID, NOW, Reply, SECRET};
use crate::server::{Server, ServerConfig};
use crate::{Mono, S3Backend, TestClock};

/// The idle time of the server: the default of `server.body_idle_timeout`.
const IDLE: Duration = Duration::from_secs(30);

/// The bytes the puts declare (`Content-Length: 10`) and the next put sends whole.
const TEN: &[u8] = b"0123456789";

/// The least rate of the server of the test of a slow body, in bytes a second.
const LEAST_RATE: u64 = 1000;

/// The time the slow body takes for its one byte, by the server's rate clock: far below
/// [`LEAST_RATE`].
const SLOW: Duration = Duration::from_secs(10);

/// What a body does once its first pieces are given.
enum Then {
    /// Sends nothing more, and never ends.
    Stalls,
    /// Fails once the test opens the gate: the client went away.
    Fails,
    /// Gives one byte once the test opens the gate, the rate clock moved on by [`SLOW`] first.
    Trickles(Arc<Mono>),
}

/// The body of a client: `first` at once, then what `then` says.
struct Client {
    first: VecDeque<Bytes>,
    /// Opened by the test; taken once it is, so that it is polled no more.
    gate: Option<oneshot::Receiver<()>>,
    then: Then,
}

impl Body for Client {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        let this = self.get_mut();
        if let Some(piece) = this.first.pop_front() {
            return Poll::Ready(Some(Ok(Frame::data(piece))));
        }
        if matches!(this.then, Then::Stalls) {
            return Poll::Pending;
        }
        let Some(gate) = &mut this.gate else {
            return Poll::Pending;
        };
        if Pin::new(gate).poll(cx).is_pending() {
            return Poll::Pending;
        }
        this.gate = None;
        match &this.then {
            Then::Trickles(clock) => {
                clock.advance(SLOW);
                Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"0")))))
            }
            Then::Stalls | Then::Fails => {
                Poll::Ready(Some(Err(std::io::Error::other("the client went away"))))
            }
        }
    }
}

/// A server straight over a bucket of the loopback S3 service, which keeps a PUT cut short that
/// has no `Content-Type`.
struct Front {
    s3: FakeS3,
    backend: Arc<S3Backend>,
    server: Arc<Server>,
    config: ServerConfig,
    rate: Arc<Mono>,
}

impl Front {
    async fn new() -> Self {
        let s3 = FakeS3::start().await;
        s3.keep_untyped_cut_bodies();
        let clock = Arc::new(TestClock::new());
        clock.set(NOW);
        let rate = Arc::new(Mono::new());
        let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, clock);
        config.body_idle_timeout = IDLE;
        config.put_min_bytes_per_sec = LEAST_RATE;
        config.put_rate_grace = Duration::ZERO;
        config.rate_clock = rate.clone();
        let store = S3Config {
            endpoint: s3.endpoint().to_owned(),
            region: "us-east-1".to_owned(),
            bucket: "tier-test".to_owned(),
            addressing: Addressing::Path,
            ca_pem: None,
            credentials: Credentials::new("test-key", "test-secret"),
            capabilities: Capabilities::default(),
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(60),
            min_body_rate: None,
        };
        let tuning = S3Tuning {
            cut_put_look_after: Duration::ZERO,
            ..S3Tuning::default()
        };
        let backend = Arc::new(S3Backend::new_tuned(store, tuning).unwrap());
        let server = Server::new(backend.clone(), config.clone());
        Self {
            s3,
            backend,
            server,
            config,
            rate,
        }
    }

    /// A create-only put of `key` that declares ten bytes and whose body gives `first` and then
    /// does as `then` says, with the next HEAD of the tier (the look after the cut PUT) answered
    /// 500. Once the tier has read the head of the PUT the server sends it, the gate is opened
    /// and the clock paused, so that a body that stalls is ended by the idle timer; the answer is
    /// given once the tier has seen the PUT cut and every look after it has ended.
    async fn refused(&self, key: &str, first: &[&'static [u8]], then: Then) -> Reply {
        let begun = self.s3.requests_begun();
        let cuts = self.s3.cut_requests();
        self.s3.fail(Failure::Head(1));
        let uri = format!("/{BUCKET}/{key}");
        let extra = [("content-length", "10"), ("if-none-match", "*")];
        let who = (KEY_ID, SECRET);
        let signed = sign_claiming(
            &self.config,
            who,
            "PUT",
            &uri,
            &extra,
            "UNSIGNED-PAYLOAD",
            b"",
        );
        let (open, gate) = oneshot::channel();
        let first = first.iter().copied().map(Bytes::from_static).collect();
        let gate = Some(gate);
        let body = Client { first, gate, then };
        let request = Request::from_parts(signed.into_parts().0, body);
        let server = Arc::clone(&self.server);
        let answer = tokio::spawn(async move { reply(server.handle(request).await).await });
        self.s3.wait_for(|s| s.requests_begun() == begun + 1).await;
        let _ = open.send(());
        tokio::time::pause();
        let answered = answer.await.unwrap();
        self.s3.wait_for(|s| s.cut_requests() == cuts + 1).await;
        tokio::time::resume();
        self.backend.cleanups_idle().await;
        answered
    }

    /// A create-only put of the ten bytes under `key`, whole.
    async fn create(&self, key: &str) -> Reply {
        let uri = format!("/{BUCKET}/{key}");
        let extra = [("content-length", "10"), ("if-none-match", "*")];
        let request = sign(&self.config, "PUT", &uri, &extra, TEN);
        reply(self.server.handle(request).await).await
    }

    fn object_len(&self, key: &str) -> Option<u64> {
        self.s3.object_len(&ObjectKey::new(key).unwrap())
    }

    /// How many DELETEs the tier took.
    fn deletes(&self) -> usize {
        let requests = self.s3.requests();
        requests.iter().filter(|r| r.starts_with("DELETE ")).count()
    }
}

async fn reply<B>(response: hyper::Response<B>) -> Reply
where
    B: Body,
    B::Error: std::fmt::Debug,
{
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// Asserts what every refused put of these tests comes to: answered 400 with `code`; no object
/// under the key and nothing the tier had to delete, so the tier never made one; and the next
/// create-only put of the whole body is answered 200 and makes the object of ten bytes.
async fn assert_nothing_kept(front: &Front, key: &str, answer: &Reply, code: &str) {
    assert_eq!(
        (answer.status, answer.code()),
        (StatusCode::BAD_REQUEST, code.to_owned()),
        "{}",
        answer.body
    );
    assert_eq!(front.object_len(key), None);
    assert_eq!(front.deletes(), 0);
    let made = front.create(key).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    assert_eq!(front.object_len(key), Some(10));
}

/// Asserts the case of a client that sends the head of a create-only put of ten bytes and no byte
/// of its body: the idle time ends it with `RequestTimeout`, the tier keeps nothing, and the next
/// create-only put of the whole body is taken.
/// Catches: a PUT to the tier without `Content-Type`, which SeaweedFS keeps cut short as an object
/// of 0 bytes that refuses every create-only put of the key after it.
#[tokio::test]
async fn a_put_whose_body_never_comes_leaves_no_object_and_the_next_put_is_taken() {
    let front = Front::new().await;
    let answer = front.refused("cas/l/never", &[], Then::Stalls).await;
    assert_nothing_kept(&front, "cas/l/never", &answer, "RequestTimeout").await;
}

/// Asserts the same of a body that stops after four of its ten bytes, two of which reach the tier
/// (the S3 client holds a piece back until it has the next): `RequestTimeout`, nothing kept, and
/// the next put is taken.
#[tokio::test]
async fn a_put_whose_body_stops_part_way_leaves_no_object_and_the_next_put_is_taken() {
    let front = Front::new().await;
    let answer = front
        .refused("cas/l/part", &[b"01", b"23"], Then::Stalls)
        .await;
    assert_nothing_kept(&front, "cas/l/part", &answer, "RequestTimeout").await;
}

/// Asserts the same of a client that goes away after two bytes: `IncompleteBody`, nothing kept,
/// and the next put is taken.
#[tokio::test]
async fn a_put_whose_client_goes_away_leaves_no_object_and_the_next_put_is_taken() {
    let front = Front::new().await;
    let answer = front.refused("cas/l/gone", &[b"01"], Then::Fails).await;
    assert_nothing_kept(&front, "cas/l/gone", &answer, "IncompleteBody").await;
}

/// Asserts the same of a body slower than the least rate (one byte in ten seconds of the rate
/// clock, against 1000 bytes a second): `RequestTimeout`, nothing kept, and the next put is taken.
#[tokio::test]
async fn a_put_slower_than_the_least_rate_leaves_no_object_and_the_next_put_is_taken() {
    let front = Front::new().await;
    let slow = Then::Trickles(front.rate.clone());
    let answer = front.refused("cas/l/slow", &[], slow).await;
    assert_nothing_kept(&front, "cas/l/slow", &answer, "RequestTimeout").await;
}
