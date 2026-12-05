//! The loopback S3 service of `s3::fake` as a directory bucket of S3 Express One Zone
//! ([`FakeS3::require_sessions`]): a CreateSession that carries a session token or is not signed for
//! `s3express`, and any other request without the token of a session the service gave, or not
//! signed with that session's keys, is refused and does nothing.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use bytes::Bytes;
use objstore_s3::s3::S3Store;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::{Capabilities, ObjectKey, ObjectStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DATE: &str = "20260901T000000Z";
const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// An `Authorization` header for the service `service` that no key pair makes.
fn authorization(service: &str) -> String {
    format!(
        "AWS4-HMAC-SHA256 Credential=fake-key/20260901/us-east-1/{service}/aws4_request, \
         SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=00"
    )
}

/// Sends one request `method target` with `headers` and no body, and returns the status line and
/// the response body.
async fn send(
    s3: &FakeS3,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> (String, String) {
    let addr = s3.endpoint().trim_start_matches("http://").to_owned();
    let mut sock = TcpStream::connect(&addr).await.unwrap();
    let mut request = format!("{method} {target} HTTP/1.1\r\nhost: {addr}\r\n");
    request.push_str(&format!(
        "x-amz-date: {DATE}\r\nx-amz-content-sha256: {EMPTY_SHA}\r\n"
    ));
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("content-length: 0\r\n\r\n");
    sock.write_all(request.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before the answer");
        got.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&got).into_owned();
        let Some(end) = text.find("\r\n\r\n") else {
            continue;
        };
        let length = text[..end]
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .map_or(0, |v| v.parse::<usize>().unwrap());
        if got.len() >= end + 4 + length {
            let status = text.lines().next().unwrap().to_owned();
            return (status, text[end + 4..].to_owned());
        }
    }
}

/// Asserts that `answer` is the refusal `status` with the S3 error code `code`.
fn refused(answer: &(String, String), status: &str, code: &str) {
    assert_eq!(answer.0, format!("HTTP/1.1 {status}"));
    assert!(
        answer.1.contains(&format!("<Code>{code}</Code>")),
        "{}",
        answer.1
    );
}

/// Asserts that a write that carries no session token is refused `403 AccessDenied` and stores
/// nothing, however it is signed.
#[tokio::test]
async fn a_request_without_a_session_token_is_refused() {
    let s3 = FakeS3::start().await;
    s3.require_sessions();
    for service in ["s3", "s3express"] {
        let auth = authorization(service);
        let headers = [("authorization", auth.as_str())];
        let answer = send(&s3, "PUT", "/tierstore-fake/obj", &headers).await;
        refused(&answer, "403 Forbidden", "AccessDenied");
    }
    assert!(s3.keys().is_empty());
}

/// Asserts that a CreateSession that carries a session token is refused `403 AccessDenied`, and
/// that one not signed for `s3express` (signed for `s3`, with no `Authorization`, or with one that
/// names no scope) is refused `403 SignatureDoesNotMatch`; no session is given.
#[tokio::test]
async fn a_create_session_with_a_token_or_not_signed_for_s3express_is_refused() {
    let s3 = FakeS3::start().await;
    s3.require_sessions();
    let express = authorization("s3express");
    let with_token = [
        ("authorization", express.as_str()),
        ("x-amz-s3session-token", "fake-session-token-1"),
    ];
    let answer = send(&s3, "GET", "/tierstore-fake?session=", &with_token).await;
    refused(&answer, "403 Forbidden", "AccessDenied");
    let plain = authorization("s3");
    for headers in [
        vec![("authorization", plain.as_str())],
        vec![],
        vec![("authorization", "AWS4-HMAC-SHA256 Signature=00")],
    ] {
        let answer = send(&s3, "GET", "/tierstore-fake?session=", &headers).await;
        refused(&answer, "403 Forbidden", "SignatureDoesNotMatch");
    }
    assert_eq!(s3.sessions_given(), 0);
}

/// Asserts that a request with a token the service never gave is refused `403 AccessDenied`, and
/// one with a token it gave but not signed with that session's keys is refused
/// `403 SignatureDoesNotMatch`; neither stores anything.
#[tokio::test]
async fn a_request_with_an_unknown_token_or_another_signature_is_refused() {
    let s3 = FakeS3::start().await;
    s3.require_sessions();
    let mut config = s3.config(Capabilities::default());
    config.bucket = "tierstore-fake--x-s3".to_owned();
    let store = S3Store::new(config).unwrap();
    let object = ObjectKey::new("given").unwrap();
    store
        .put_new(&object, Bytes::from_static(b"a"), None)
        .await
        .unwrap();
    assert_eq!(s3.sessions_given(), 1);
    let auth = authorization("s3express");
    for (token, status, code) in [
        ("fake-session-token-9", "403 Forbidden", "AccessDenied"),
        (
            "fake-session-token-1",
            "403 Forbidden",
            "SignatureDoesNotMatch",
        ),
    ] {
        let headers = [
            ("authorization", auth.as_str()),
            ("x-amz-s3session-token", token),
        ];
        let answer = send(&s3, "PUT", "/tierstore-fake/obj", &headers).await;
        refused(&answer, status, code);
    }
    assert_eq!(s3.keys(), ["given"]);
}
