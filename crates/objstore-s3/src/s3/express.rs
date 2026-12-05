//! The sessions of a directory bucket of S3 Express One Zone: a bucket whose name ends in
//! `--x-s3`.
//!
//! S3 Express One Zone authorizes the requests of a directory bucket by a session: CreateSession
//! (`GET /<bucket>?session`, signed for the service `s3express` with the store's own credentials,
//! their token, if any, as `x-amz-security-token`) gives a key pair and a token for five minutes,
//! and every other request is signed for `s3express` with that key pair and carries the token as
//! `x-amz-s3session-token`. A store of such a bucket signs every request so ([`Scheme`]); a store of
//! any other bucket signs for `s3` as before, and never asks for a session.
//!
//! A task of the store's own asks for the sessions ([`renew`]), never a request: it asks for the
//! first when the store's first request needs one ([`S3Store::new`](super::S3Store::new) does no
//! I/O), and renews each [`RENEW_BEFORE`] before it ends (halfway through it, if it is shorter).
//! A request signs with the session the task gave last while more than [`MARGIN`] of it is left;
//! with none (before the first, or after the CreateSessions that should have renewed it failed) it
//! waits for the task's next answer, and fails with the error of a CreateSession that failed. A
//! CreateSession that fails is sent again after [`RETRY_FIRST`], the wait doubling up to
//! [`RETRY_CAP`] while they keep failing. The task ends at its first CreateSession after the store
//! is dropped.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{Method, StatusCode};
use tokio::sync::watch;
use tokio::time::Instant;

use super::credentials::{Clock, Keys};
use super::sigv4::EMPTY_SHA256;
use super::timed::RequestOp;
use super::times::iso8601_millis;
use super::{Conn, failed, failure};
use crate::ObjectStoreError;

/// How long before a session ends it is renewed (or halfway through it, if it is shorter).
const RENEW_BEFORE: Duration = Duration::from_secs(60);

/// A session with this long or less left is never signed with.
const MARGIN: Duration = Duration::from_secs(10);

/// How long after a CreateSession that failed it is sent again; the wait doubles with each one
/// that fails after it, up to [`RETRY_CAP`].
const RETRY_FIRST: Duration = Duration::from_secs(1);

/// The longest wait between two CreateSessions that fail.
const RETRY_CAP: Duration = Duration::from_secs(30);

/// The most bytes of an answer to CreateSession that are read.
const ANSWER_LIMIT: u64 = 64 << 10;

/// The longest a session is taken to last, whatever its `Expiration` says: S3's last five
/// minutes, and a clock of this machine far behind the store's never keeps one for long.
const LONGEST: Duration = Duration::from_secs(3600);

/// Whether `bucket` is a directory bucket of S3 Express One Zone, whose names end in `--x-s3`.
pub(super) fn is_directory_bucket(bucket: &str) -> bool {
    bucket.ends_with("--x-s3")
}

/// How a request is signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scheme {
    /// For `s3`, with the store's credentials: every request of a bucket that is not a directory
    /// bucket.
    Plain,
    /// For `s3express`, with the store's credentials: the CreateSession of a directory bucket.
    CreateSession,
    /// For `s3express`, with the keys of a session: every other request of a directory bucket.
    Session,
}

impl Scheme {
    /// The service of the scope the request is signed for.
    pub(super) fn service(self) -> &'static str {
        match self {
            Self::Plain => "s3",
            Self::CreateSession | Self::Session => "s3express",
        }
    }

    /// The header that carries the token of the keys the request is signed with.
    pub(super) fn token_header(self) -> &'static str {
        match self {
            Self::Session => "x-amz-s3session-token",
            Self::Plain | Self::CreateSession => "x-amz-security-token",
        }
    }
}

/// What a CreateSession gave: the session's keys, its token among them, and when it expires.
pub(super) struct Created {
    pub(super) keys: Keys,
    pub(super) expires: SystemTime,
}

/// A session to sign with, and when it ends by tokio's clock.
struct Session {
    keys: Arc<Keys>,
    ends: Instant,
}

/// The session the task gave last, and the error of the CreateSession that failed after it, if
/// one did.
#[derive(Default)]
struct Current {
    session: Option<Session>,
    failed: Option<ObjectStoreError>,
}

impl Current {
    /// What a request at `now` does: sign with the session while more than [`MARGIN`] of it is
    /// left; else fail with the error of the CreateSession that failed last; else (no session
    /// yet, or one that ended while its renewal is under way) wait, `None`.
    fn decided(&self, now: Instant) -> Option<Result<Arc<Keys>, ObjectStoreError>> {
        match (&self.session, &self.failed) {
            (Some(session), _) if now + MARGIN < session.ends => {
                Some(Ok(Arc::clone(&session.keys)))
            }
            (_, Some(error)) => Some(Err(error.clone())),
            _ => None,
        }
    }
}

/// The sessions of one store's directory bucket: what its requests sign with, and the task
/// that asks for them (module docs).
pub(super) struct Sessions {
    /// What the task gave last.
    current: watch::Receiver<Current>,
    /// The other end of `current`, until the first request starts the task with it.
    renewer: Mutex<Option<watch::Sender<Current>>>,
    /// The store, which the task sends each CreateSession through while it is there.
    conn: Weak<Conn>,
    /// The wall clock a session's `Expiration` is read against.
    clock: Clock,
}

impl Sessions {
    /// The sessions of the store `conn`, whose expirations are read against `clock`. Starts
    /// nothing: the first request does.
    pub(super) fn new(conn: Weak<Conn>, clock: Clock) -> Self {
        let (renewer, current) = watch::channel(Current::default());
        Self {
            current,
            renewer: Mutex::new(Some(renewer)),
            conn,
            clock,
        }
    }

    /// The keys of the session to sign a request with (module docs). The first call starts the
    /// task that asks for the sessions, on the runtime of the request, and it is never started
    /// again: a store is to be used on the runtime it first sent a request on, since when that
    /// runtime shuts down the task ends with it, and every request after its session fails.
    ///
    /// # Errors
    /// The error of the CreateSession that failed last, when there is no session to sign with.
    ///
    /// Not an `async fn`: the task it starts sends requests that sign with these keys, and an
    /// `async fn` would make the task's future contain itself, whose `Send` the compiler cannot
    /// prove; the future returned holds only the receiver of the current session.
    pub(super) fn keys(
        &self,
    ) -> impl Future<Output = Result<Arc<Keys>, ObjectStoreError>> + Send + 'static {
        self.start();
        wait_keys(self.current.clone())
    }

    /// Starts the task that asks for the sessions, on the first call only.
    fn start(&self) {
        let renewer = self.renewer.lock();
        let renewer = renewer.unwrap_or_else(PoisonError::into_inner).take();
        if let Some(renewer) = renewer {
            let conn = self.conn.clone();
            let create = move || {
                let conn = conn.upgrade();
                conn.map(|conn| async move { conn.create_session().await })
            };
            drop(tokio::spawn(renew(
                renewer,
                Arc::clone(&self.clock),
                create,
            )));
        }
    }
}

/// The keys a request signs with, once `current` has decided ([`Current::decided`]).
///
/// # Errors
/// The error of the CreateSession that failed last; a transport error if the task that asks for
/// the sessions has ended with none to sign with.
async fn wait_keys(mut current: watch::Receiver<Current>) -> Result<Arc<Keys>, ObjectStoreError> {
    let mut decided = None;
    let _ = current
        .wait_for(|now| {
            decided = now.decided(Instant::now());
            decided.is_some()
        })
        .await;
    decided.unwrap_or_else(|| {
        let ended = std::io::Error::other("no S3 Express session: their renewal has ended");
        Err(ObjectStoreError::Transport(Arc::new(ended)))
    })
}

/// The task that asks for the sessions (module docs): it sends a CreateSession through what
/// `create` gives, publishes the session or the failure in `current`, waits until the session is
/// to be renewed or the CreateSession to be sent again, and ends when `create` gives nothing (the
/// store is gone). `clock` is the wall clock a session's `Expiration` is read against.
async fn renew<C, F>(current: watch::Sender<Current>, clock: Clock, mut create: C)
where
    C: FnMut() -> Option<F>,
    F: Future<Output = Result<Created, ObjectStoreError>>,
{
    let mut retry = RETRY_FIRST;
    while let Some(creating) = create() {
        let created = creating.await;
        let now = Instant::now();
        let wait = match created.and_then(|created| session_of(created, clock(), now)) {
            Ok((session, renew_in)) => {
                retry = RETRY_FIRST;
                let session = Some(session);
                current.send_replace(Current {
                    session,
                    failed: None,
                });
                renew_in
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    again_in = ?retry,
                    "S3 Express CreateSession failed; requests sign with the session kept while it lasts"
                );
                current.send_modify(|current| current.failed = Some(error));
                let wait = retry;
                retry = retry.saturating_mul(2).min(RETRY_CAP);
                wait
            }
        };
        tokio::time::sleep(wait).await;
    }
}

/// The session `created` gives, as of the wall time `wall` and tokio's `now`, and how long after
/// `now` it is to be renewed.
///
/// # Errors
/// [`ObjectStoreError::Protocol`] for a session with [`MARGIN`] or less left.
fn session_of(
    created: Created,
    wall: SystemTime,
    now: Instant,
) -> Result<(Session, Duration), ObjectStoreError> {
    let life = created
        .expires
        .duration_since(wall)
        .unwrap_or(Duration::ZERO);
    let life = life.min(LONGEST);
    if life <= MARGIN {
        let left = life.as_secs();
        let why = format!("CreateSession gave a session with {left}s left");
        return Err(ObjectStoreError::Protocol(why));
    }
    let session = Session {
        keys: Arc::new(created.keys),
        ends: now + life,
    };
    Ok((session, life - RENEW_BEFORE.min(life / 2)))
}

impl Conn {
    /// Sends one CreateSession (module docs), as an idempotent request, limited as a whole to
    /// `request_timeout`, and reads the session of its answer.
    ///
    /// # Errors
    /// As the request fails; the store's error for an answer that is not 200;
    /// [`ObjectStoreError::Protocol`] for an answer that gives no session.
    pub(super) async fn create_session(&self) -> Result<Created, ObjectStoreError> {
        let query = [("session", String::new())];
        let timeout = self.request_timeout;
        let scheme = Scheme::CreateSession;
        let sent = self.failing_over_as(scheme, RequestOp::Session, true, |keys, target| {
            let (method, payload) = (Method::GET, EMPTY_SHA256);
            let req = self.signed_as(scheme, &keys, target, method, None, &query, vec![], payload);
            let req = req.timeout(timeout);
            async move { req.send().await.map_err(failed) }
        });
        let resp = sent.await.map_err(|failed| failed.error)?;
        if resp.status() != StatusCode::OK {
            return Err(failure(resp).await);
        }
        created(&self.read_body_within(resp, ANSWER_LIMIT).await?)
    }
}

/// The session of the answer `body` of a CreateSession. No key, token or body is put in an error.
///
/// # Errors
/// [`ObjectStoreError::Protocol`] naming what the answer lacks.
fn created(body: &[u8]) -> Result<Created, ObjectStoreError> {
    let refused = |what: &str| ObjectStoreError::Protocol(format!("CreateSession answered {what}"));
    let text = std::str::from_utf8(body).map_err(|_| refused("what is not UTF-8"))?;
    let doc = roxmltree::Document::parse(text).map_err(|_| refused("what is not XML"))?;
    let node = doc
        .descendants()
        .find(|node| node.has_tag_name("Credentials"));
    let node = node.ok_or_else(|| refused("no Credentials"))?;
    let field = |name: &str| {
        let child = node.children().find(|child| child.has_tag_name(name));
        let text = child.and_then(|child| child.text()).map(str::trim);
        let text = text.filter(|text| !text.is_empty()).map(str::to_owned);
        text.ok_or_else(|| refused(&format!("no {name}")))
    };
    let keys = Keys {
        access_key_id: field("AccessKeyId")?,
        secret_access_key: field("SecretAccessKey")?,
        session_token: Some(field("SessionToken")?),
    };
    let millis = iso8601_millis(&field("Expiration")?);
    let millis = millis.ok_or_else(|| refused("an Expiration that is not a UTC time"))?;
    let expires = UNIX_EPOCH + Duration::from_millis(millis);
    Ok(Created { keys, expires })
}

#[cfg(test)]
#[path = "express_tests.rs"]
mod tests;
