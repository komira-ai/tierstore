//! `/readyz` of a server made with a ready check (`ready.rs`): the check's reason is the body of a
//! 503 while it gives one, the check is asked at every probe, and the drain still answers
//! `draining` first. The check is a flag the test sets; nothing waits.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use http_body_util::BodyExt as _;
use hyper::{Request, StatusCode};

use super::super::{Server, ServerConfig};
use super::ReadyCheck;
use crate::{MemoryBackend, SystemClock};

/// The reason the check gives while its flag says the mount is gone.
const GONE: &str = "not mounted: /private/var/tierstore/fs";

/// A server over an empty store whose ready check gives [`GONE`] while `gone` is set.
fn server(gone: &Arc<AtomicBool>) -> Arc<Server> {
    let gone = Arc::clone(gone);
    let check: ReadyCheck = Arc::new(move || gone.load(Ordering::SeqCst).then(|| GONE.to_owned()));
    let config = ServerConfig::new("bucket", "key", "secret", Arc::new(SystemClock));
    Server::with_ready_check(
        Arc::new(MemoryBackend::new()),
        config,
        Some(check),
        super::super::process::Source::None,
    )
}

/// The status and body of a GET of `path`.
async fn get(server: &Server, path: &str) -> (StatusCode, String) {
    let (parts, ()) = Request::get(path).body(()).unwrap().into_parts();
    let answer = server.probe(&parts).await.unwrap();
    let status = answer.status();
    let body: Bytes = answer.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

/// Asserts that `/readyz` is 200 `ready` while the check gives no reason, 503 with the check's
/// reason as its whole body while it gives one, and 200 again once it gives none (the check is
/// asked at each probe, not once); that `/healthz` stays 200 throughout; and that a server that
/// has begun its drain answers 503 `draining` whatever the check says. Catches a `/readyz` that
/// does not ask the check, that keeps the first answer, or whose drain answer gives way to it.
#[tokio::test]
async fn readyz_answers_the_reason_of_the_ready_check_until_the_drain() {
    let gone = Arc::new(AtomicBool::new(false));
    let server = server(&gone);
    assert_eq!(
        get(&server, "/readyz").await,
        (StatusCode::OK, "ready".to_owned())
    );
    gone.store(true, Ordering::SeqCst);
    assert_eq!(
        get(&server, "/readyz").await,
        (StatusCode::SERVICE_UNAVAILABLE, GONE.to_owned())
    );
    assert_eq!(
        get(&server, "/healthz").await,
        (StatusCode::OK, "ok".to_owned())
    );
    assert!(server.is_ready());
    gone.store(false, Ordering::SeqCst);
    assert_eq!(
        get(&server, "/readyz").await,
        (StatusCode::OK, "ready".to_owned())
    );

    gone.store(true, Ordering::SeqCst);
    server.begin_drain();
    assert_eq!(
        get(&server, "/readyz").await,
        (StatusCode::SERVICE_UNAVAILABLE, "draining".to_owned())
    );
}

/// Asserts that a server made without a check (`Server::new`) is ready as before: 200 `ready`.
#[tokio::test]
async fn a_server_without_a_check_is_ready_until_the_drain() {
    let config = ServerConfig::new("bucket", "key", "secret", Arc::new(SystemClock));
    let server = Server::new(Arc::new(MemoryBackend::new()), config);
    assert_eq!(
        get(&server, "/readyz").await,
        (StatusCode::OK, "ready".to_owned())
    );
}
