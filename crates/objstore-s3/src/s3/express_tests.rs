//! The sessions of a directory bucket: the task that asks for them and when, what a request signs
//! with, how each scheme signs, and the answer of a CreateSession.
//!
//! The task is driven here by a script of CreateSession answers in memory, on tokio's paused
//! clock, with a wall clock that moves with it: no socket, so the clock moves only when every
//! task waits on a timer, and each step of a test is a time the test sets.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use reqwest::Method;
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, sleep};

use super::*;
use crate::ObjectStoreError;
use crate::s3::S3Store;
use crate::s3::credentials::Keys;
use crate::s3::sigv4::EMPTY_SHA256;
use crate::s3::tests::{config, keys};

/// The wall time at the start of a test.
const T0: u64 = 1_800_000_000;

/// A wall clock that moves with tokio's: [`T0`] when it is made.
fn wall() -> Clock {
    let start = Instant::now();
    Arc::new(move || UNIX_EPOCH + Duration::from_secs(T0) + start.elapsed())
}

/// What one CreateSession of a script answers.
enum Answer {
    /// A session that lasts this long from when it is answered, after `held` is notified if
    /// there is one.
    Session {
        life: Duration,
        held: Option<Arc<Notify>>,
    },
    /// The store's refusal (403 `AccessDenied`).
    Refused,
}

fn session(secs: u64) -> Answer {
    Answer::Session {
        life: Duration::from_secs(secs),
        held: None,
    }
}

/// The CreateSessions of a test: the answers still to give, in order (none left is a store that is
/// gone), and how many were sent.
struct Script {
    answers: Mutex<VecDeque<Answer>>,
    sent: AtomicUsize,
    clock: Clock,
}

impl Script {
    fn new(answers: impl IntoIterator<Item = Answer>, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            sent: AtomicUsize::new(0),
            clock,
        })
    }

    fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }

    /// The `create` of [`renew`]: each call is one CreateSession; the session `n` (from 1) has the
    /// keys `session-n`.
    fn create(
        self: &Arc<Self>,
    ) -> impl FnMut()
        -> Option<futures::future::BoxFuture<'static, Result<Created, ObjectStoreError>>>
    + use<> {
        let script = Arc::clone(self);
        move || {
            let answer = script.answers.lock().unwrap().pop_front()?;
            let n = script.sent.fetch_add(1, Ordering::SeqCst) + 1;
            let clock = Arc::clone(&script.clock);
            Some(
                async move {
                    match answer {
                        Answer::Session { life, held } => {
                            if let Some(held) = held {
                                held.notified().await;
                            }
                            let keys = keys(&format!("session-{n}"), Some("token"));
                            let expires = clock() + life;
                            Ok(Created { keys, expires })
                        }
                        Answer::Refused => Err(refused()),
                    }
                }
                .boxed(),
            )
        }
    }
}

fn refused() -> ObjectStoreError {
    ObjectStoreError::Service {
        status: 403,
        code: "AccessDenied".to_owned(),
        message: "no".to_owned(),
    }
}

/// The task of `script`, started, and the end requests read.
fn started(script: &Arc<Script>) -> watch::Receiver<Current> {
    let (renewer, current) = watch::channel(Current::default());
    drop(tokio::spawn(renew(
        renewer,
        Arc::clone(&script.clock),
        script.create(),
    )));
    current
}

/// The id of the keys a request at once signs with: it must not wait.
fn signs_with(current: &watch::Receiver<Current>) -> String {
    let keys = wait_keys(current.clone()).now_or_never();
    let keys = keys.expect("a request that waited").expect("keys");
    keys.access_key_id.clone()
}

/// The error a request at once fails with: it must not wait.
fn fails_with(current: &watch::Receiver<Current>) -> String {
    let failed = wait_keys(current.clone()).now_or_never();
    let Err(error) = failed.expect("a request that waited") else {
        panic!("a request that signed");
    };
    error.to_string()
}

/// Asserts that the task renews a five-minute session four minutes in (a minute before it ends),
/// not before, and that no request sends a CreateSession or waits for one: while the renewal is
/// held at the store, requests sign at once with the session it renews, and after it with the new
/// one; twelve requests in all send none of the two CreateSessions.
#[tokio::test(start_paused = true)]
async fn a_session_is_renewed_before_it_expires_and_never_on_a_request_path() {
    let held = Arc::new(Notify::new());
    let renewal = Answer::Session {
        life: Duration::from_secs(300),
        held: Some(Arc::clone(&held)),
    };
    let script = Script::new([session(300), renewal], wall());
    let current = started(&script);
    let first = wait_keys(current.clone()).await.unwrap();
    assert_eq!(first.access_key_id, "session-1");
    assert_eq!(script.sent(), 1);

    sleep(Duration::from_secs(239)).await;
    assert_eq!(signs_with(&current), "session-1");
    assert_eq!(script.sent(), 1, "renewed before four minutes");

    sleep(Duration::from_secs(2)).await;
    assert_eq!(script.sent(), 2, "not renewed at four minutes");
    for _ in 0..10 {
        assert_eq!(signs_with(&current), "session-1");
    }
    held.notify_one();
    let mut renewed = current.clone();
    let second = |now: &Current| {
        let session = now.session.as_ref();
        session.is_some_and(|session| session.keys.access_key_id == "session-2")
    };
    let _ = renewed.wait_for(second).await;
    assert_eq!(signs_with(&current), "session-2");
    assert_eq!(script.sent(), 2);
}

/// Asserts that a request before the first session waits for it (the task's first CreateSession,
/// held at the store), and signs with it once it is given.
#[tokio::test(start_paused = true)]
async fn a_request_before_the_first_session_waits_for_it() {
    let held = Arc::new(Notify::new());
    let first = Answer::Session {
        life: Duration::from_secs(300),
        held: Some(Arc::clone(&held)),
    };
    let script = Script::new([first], wall());
    let current = started(&script);
    let mut waiting = Box::pin(wait_keys(current.clone()));
    assert!(futures::poll!(waiting.as_mut()).is_pending());
    tokio::task::yield_now().await;
    assert!(futures::poll!(waiting.as_mut()).is_pending());
    assert_eq!(script.sent(), 1);
    held.notify_one();
    assert_eq!(waiting.await.unwrap().access_key_id, "session-1");
}

/// Asserts what failed renewals do: requests keep signing with the session they renew while more
/// than ten seconds of it is left, then fail at once with the error of the last CreateSession;
/// the CreateSession is sent again 1, 2, 4, 8, 16 and then 30 seconds after each failure (the
/// doubling capped at 30); a session given ends the failures, and the wait after the next failure
/// is 1 second again.
#[tokio::test(start_paused = true)]
async fn failed_renewals_keep_the_session_until_its_last_ten_seconds_then_fail_requests() {
    let mut answers = vec![session(300)];
    answers.extend((0..6).map(|_| Answer::Refused));
    answers.extend([session(300), Answer::Refused, session(300)]);
    let script = Script::new(answers, wall());
    let current = started(&script);
    assert_eq!(
        wait_keys(current.clone()).await.unwrap().access_key_id,
        "session-1"
    );
    // Renewals fail at 240, 241, 243, 247, 255 and 271 s.
    let at = Instant::now();
    let to = |secs: u64| tokio::time::sleep_until(at + Duration::from_millis(secs * 1000 + 500));
    for (secs, sent) in [(240, 2), (242, 3), (246, 4), (254, 5), (270, 6), (279, 7)] {
        to(secs).await;
        assert_eq!(script.sent(), sent, "at {secs}.5 s");
        assert_eq!(signs_with(&current), "session-1", "at {secs}.5 s");
    }
    to(289).await;
    assert_eq!(signs_with(&current), "session-1");
    to(290).await;
    let error = "store answered 403 AccessDenied: no";
    assert_eq!(fails_with(&current), error);
    to(300).await;
    assert_eq!((fails_with(&current), script.sent()), (error.to_owned(), 7));
    // The seventh failure, at 271 s, waits 30 s: the session at 301 s.
    to(301).await;
    assert_eq!(
        (signs_with(&current), script.sent()),
        ("session-8".to_owned(), 8)
    );
    // Its renewal fails at 541 s, and is sent again 1 s later.
    to(541).await;
    assert_eq!(
        (signs_with(&current), script.sent()),
        ("session-8".to_owned(), 9)
    );
    to(542).await;
    assert_eq!(
        (signs_with(&current), script.sent()),
        ("session-10".to_owned(), 10)
    );
}

/// Asserts that a request waiting for the first session fails with the error of the first
/// CreateSession when it fails, and that the next request, during the wait before the
/// CreateSession is sent again, fails at once with it.
#[tokio::test(start_paused = true)]
async fn a_request_with_no_session_fails_with_the_refusal_of_the_create_session() {
    let script = Script::new([Answer::Refused, session(300)], wall());
    let current = started(&script);
    let failed = wait_keys(current.clone()).await;
    assert_eq!(
        failed.err().unwrap().to_string(),
        "store answered 403 AccessDenied: no"
    );
    assert_eq!(fails_with(&current), "store answered 403 AccessDenied: no");
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(signs_with(&current), "session-2");
}

/// Asserts that the task ends when the store is gone (its `create` gives nothing), and that a
/// request after the last session's last ten seconds then fails with a transport error that says
/// the renewal has ended, rather than waiting for ever.
#[tokio::test(start_paused = true)]
async fn when_the_store_is_gone_the_task_ends_and_a_request_after_its_session_fails() {
    let script = Script::new([session(300)], wall());
    let (renewer, current) = watch::channel(Current::default());
    let task = tokio::spawn(renew(renewer, wall(), script.create()));
    assert_eq!(
        wait_keys(current.clone()).await.unwrap().access_key_id,
        "session-1"
    );
    sleep(Duration::from_secs(241)).await;
    assert!(task.is_finished());
    assert_eq!(signs_with(&current), "session-1");
    sleep(Duration::from_secs(50)).await;
    assert_eq!(
        fails_with(&current),
        "request to the store failed: no S3 Express session: their renewal has ended"
    );
}

/// Asserts the boundaries of a session's life as given: ten seconds or less left (or an
/// `Expiration` already past) is refused with the time left in the message, eleven seconds is
/// taken and renewed halfway, five minutes is renewed a minute before its end, and a session that
/// says it lasts a day is taken to last an hour.
#[test]
fn a_session_with_ten_seconds_or_less_left_is_refused_and_a_longer_one_is_renewed_in_time() {
    let wall = UNIX_EPOCH + Duration::from_secs(T0);
    let now = Instant::now();
    let given = |secs: i64| Created {
        keys: keys("k", Some("t")),
        expires: if secs < 0 {
            wall - Duration::from_secs(secs.unsigned_abs())
        } else {
            wall + Duration::from_secs(secs.unsigned_abs())
        },
    };
    for secs in [-5, 0, 10] {
        let refused = session_of(given(secs), wall, now).err().unwrap();
        let left = secs.max(0);
        let why =
            format!("store broke the protocol: CreateSession gave a session with {left}s left");
        assert_eq!(refused.to_string(), why);
    }
    for (secs, renew_in, lasts) in [
        (11, Duration::from_millis(5500), 11),
        (300, Duration::from_secs(240), 300),
        (86_400, Duration::from_secs(3540), 3600),
    ] {
        let (session, renew) = session_of(given(secs), wall, now).unwrap();
        assert_eq!(renew, renew_in, "{secs}");
        assert_eq!(session.ends, now + Duration::from_secs(lasts), "{secs}");
    }
}

/// Asserts that a request decides by what is current: no session and no failure waits; a session
/// with more than ten seconds left signs, even after a failure; a session with ten seconds or less
/// left and a failure fails; and the same with no failure waits for the renewal.
#[test]
fn a_request_signs_fails_or_waits_by_what_is_current() {
    let now = Instant::now();
    let with = |left: u64, failed: bool| Current {
        session: Some(Session {
            keys: Arc::new(keys("k", None)),
            ends: now + Duration::from_secs(left),
        }),
        failed: failed.then(refused),
    };
    assert!(Current::default().decided(now).is_none());
    assert!(matches!(with(11, true).decided(now), Some(Ok(_))));
    assert!(matches!(with(10, true).decided(now), Some(Err(_))));
    assert!(with(10, false).decided(now).is_none());
}

/// Asserts which buckets are directory buckets: a name ending in `--x-s3`, and no other.
#[test]
fn a_directory_bucket_is_a_name_ending_in_x_s3() {
    for bucket in ["b--use1-az4--x-s3", "a--x-s3"] {
        assert!(is_directory_bucket(bucket), "{bucket}");
    }
    for bucket in ["bucket", "x-s3", "b-x-s3", "b--x-s3-old", "b--x-s3a"] {
        assert!(!is_directory_bucket(bucket), "{bucket}");
    }
}

/// The request `store` signs as `scheme` with keys whose token is `token`, and its `Authorization`.
fn signed(store: &S3Store, scheme: Scheme, token: Option<&str>) -> (reqwest::Request, String) {
    let keys = keys("ASIA", token);
    let target = &store.conn.targets[0];
    let query = [("session", String::new())];
    let signed = store.conn.signed_as(
        scheme,
        &keys,
        target,
        Method::GET,
        None,
        &query,
        Vec::new(),
        EMPTY_SHA256,
    );
    let request = signed.build().unwrap();
    let authorization = request.headers()["authorization"]
        .to_str()
        .unwrap()
        .to_owned();
    (request, authorization)
}

/// Asserts how each scheme signs: a store of a directory bucket signs its requests with a session
/// and any other store plainly; a CreateSession is signed for `s3express` with the token of the
/// store's keys in `x-amz-security-token`; a request with a session is signed for `s3express` with
/// its token in `x-amz-s3session-token` and no `x-amz-security-token`; a plain request is signed
/// for `s3`; and each token header is among the signed headers.
#[test]
fn each_scheme_signs_for_its_service_with_the_token_in_its_header() {
    let directory = S3Store::new(config("http://127.0.0.1:9000", "b--x-s3")).unwrap();
    let plain = S3Store::new(config("http://127.0.0.1:9000", "example-bucket")).unwrap();
    assert_eq!(directory.conn.scheme(), Scheme::Session);
    assert_eq!(plain.conn.scheme(), Scheme::Plain);

    let (request, authorization) = signed(&directory, Scheme::CreateSession, Some("base"));
    assert_eq!(request.headers()["x-amz-security-token"], "base");
    assert!(!request.headers().contains_key("x-amz-s3session-token"));
    assert!(
        authorization.contains("/us-east-1/s3express/aws4_request, "),
        "{authorization}"
    );
    assert!(
        authorization.contains(";x-amz-security-token,"),
        "{authorization}"
    );
    assert_eq!(
        request.url().as_str(),
        "http://127.0.0.1:9000/b--x-s3?session="
    );

    let (request, authorization) = signed(&directory, Scheme::Session, Some("session"));
    assert_eq!(request.headers()["x-amz-s3session-token"], "session");
    assert!(!request.headers().contains_key("x-amz-security-token"));
    assert!(
        authorization.contains("/us-east-1/s3express/aws4_request, "),
        "{authorization}"
    );
    assert!(
        authorization.contains(";x-amz-s3session-token,"),
        "{authorization}"
    );

    let (request, authorization) = signed(&plain, Scheme::Plain, None);
    assert!(!request.headers().contains_key("x-amz-security-token"));
    assert!(
        authorization.contains("/us-east-1/s3/aws4_request, "),
        "{authorization}"
    );
}

/// A CreateSession answer with `credentials` inside its `<Credentials>`.
fn answer(credentials: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CreateSessionResult \
         xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Credentials>{credentials}\
         </Credentials></CreateSessionResult>"
    )
    .into_bytes()
}

const WHOLE: &str = "<SessionToken> tok </SessionToken><SecretAccessKey>sec</SecretAccessKey>\
                     <AccessKeyId>id</AccessKeyId><Expiration>2027-01-15T08:00:00Z</Expiration>";

/// Asserts that an answer gives its key pair, its token and its expiry (spaces around a field
/// cut, in S3's namespace).
#[test]
fn a_create_session_answer_gives_its_keys_token_and_expiry() {
    let created = created(&answer(WHOLE)).unwrap();
    let Keys {
        access_key_id,
        secret_access_key,
        session_token,
    } = created.keys;
    assert_eq!(
        (access_key_id.as_str(), secret_access_key.as_str()),
        ("id", "sec")
    );
    assert_eq!(session_token.as_deref(), Some("tok"));
    let expected = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    assert_eq!(created.expires, expected);
}

/// Asserts that an answer that gives no session is refused with what it lacks, exactly, and with
/// no key, token or body in the message: not UTF-8, not XML, no `<Credentials>`, each field
/// missing or empty, and an `Expiration` that is not a UTC time.
#[test]
fn a_create_session_answer_without_a_session_is_refused_with_what_it_lacks() {
    let protocol = |body: &[u8]| created(body).err().unwrap().to_string();
    let says = |what: &str| format!("store broke the protocol: CreateSession answered {what}");
    assert_eq!(protocol(&[0xff, 0xfe]), says("what is not UTF-8"));
    assert_eq!(protocol(b"<CreateSessionResult>"), says("what is not XML"));
    assert_eq!(protocol(b"<CreateSessionResult/>"), says("no Credentials"));
    for field in [
        "AccessKeyId",
        "SecretAccessKey",
        "SessionToken",
        "Expiration",
    ] {
        let open = format!("<{field}>");
        let start = WHOLE.find(&open).unwrap();
        let end = WHOLE.find(&format!("</{field}>")).unwrap() + field.len() + 3;
        let missing = format!("{}{}", &WHOLE[..start], &WHOLE[end..]);
        assert_eq!(protocol(&answer(&missing)), says(&format!("no {field}")));
        let empty = format!("{}{open} </{field}>{}", &WHOLE[..start], &WHOLE[end..]);
        assert_eq!(protocol(&answer(&empty)), says(&format!("no {field}")));
    }
    let late = WHOLE.replace("2027-01-15T08:00:00Z", "tomorrow");
    assert_eq!(
        protocol(&answer(&late)),
        says("an Expiration that is not a UTC time")
    );
}
