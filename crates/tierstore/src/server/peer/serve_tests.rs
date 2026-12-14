//! The serving side of the peer channel over a real loopback socket: who may ask, what is
//! answered for a record, a delete and nothing, and what a process that does not own the outbox
//! or a request of another shape is answered.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::header::HeaderMap;
use hyper::http::request::Parts;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use super::respond;
use crate::Op;
use crate::server::ServerConfig;
use crate::server::auth::{Signer, UNRESERVED, encode, sign};
use crate::server::local_cache::testing::Rig;
use crate::server::ops::outbox_calls::testing::{DISK, Node, PEER_KEY};
use crate::server::peer::{ANSWER, PATH, REGION};
use crate::server::testing::{BUCKET, Never};

const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// What the channel answered.
struct Got {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Got {
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    }
}

/// A request of `method` for `uri` signed with `key` for the host `host`, with `extra` headers.
fn signed(
    host: &str,
    key: (&str, &str),
    method: &str,
    uri: &str,
    extra: &[(&str, &str)],
    now: u64,
) -> Request<Full<Bytes>> {
    let signer = Signer {
        host,
        region: REGION,
        key,
    };
    signer
        .request(now, (method, uri), extra, EMPTY, b"")
        .unwrap()
}

/// Sends `request` to `at` and collects the answer.
async fn send(at: std::net::SocketAddr, request: Request<Full<Bytes>>) -> Got {
    let stream = TcpStream::connect(at).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    let driving = tokio::spawn(async move {
        let _ = connection.await;
    });
    let response = sender.send_request(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let body = body.collect().await.unwrap().to_bytes();
    driving.abort();
    Got {
        status: parts.status,
        headers: parts.headers,
        body,
    }
}

/// The peer path of `key`.
fn path_of(key: &str) -> String {
    format!("{PATH}{}", encode(key, UNRESERVED))
}

/// A node serving its peer channel, with its time `now` and the address.
fn serving(dir: &str) -> (Node, std::net::SocketAddr, u64) {
    let node = Node::peering(Rig::writing(dir), Arc::new(Never), |_| {}, None);
    let at = node.peer.unwrap();
    let now = node.rig.clock.now();
    (node, at, now)
}

/// Asserts that a call without a signature, or signed with another key, is `403` and never reads
/// the outbox, and one signed with the peer key is answered.
#[tokio::test]
async fn a_peer_call_without_the_peer_key_is_403() {
    let (node, at, now) = serving("peer-serve-403");
    let host = at.to_string();
    let uri = path_of("wb/k");
    let unsigned = Request::builder()
        .uri(&uri)
        .header("host", &host)
        .body(Full::new(Bytes::new()))
        .unwrap();
    assert_eq!(send(at, unsigned).await.status, StatusCode::FORBIDDEN);
    let other = signed(
        &host,
        ("AKIDOTHER", "other-secret-0123456789"),
        "GET",
        &uri,
        &[],
        now,
    );
    assert_eq!(send(at, other).await.status, StatusCode::FORBIDDEN);
    // The full key of the S3 front is not the peer key.
    let full = signed(
        &host,
        (
            crate::server::testing::KEY_ID,
            crate::server::testing::SECRET,
        ),
        "GET",
        &uri,
        &[],
        now,
    );
    assert_eq!(send(at, full).await.status, StatusCode::FORBIDDEN);
    let right = signed(&host, PEER_KEY, "GET", &uri, &[], now);
    let got = send(at, right).await;
    assert_eq!(got.status, StatusCode::NOT_FOUND);
    assert_eq!(got.header(ANSWER), "none");
    node.stop().await;
}

/// Asserts the answers for a record not yet copied: `200` with the front's headers and the level,
/// a `HEAD` with the size and no body, `206` for a range with its `content-range`, `416` for one
/// past the end; for a delete not yet copied `404` `tombstone`, and for a key with no record
/// `404` `none`; and that a key with a slash is found by its encoded path.
#[tokio::test]
async fn a_record_a_delete_and_nothing_are_answered_from_the_outbox() {
    let (node, at, now) = serving("peer-serve-answers");
    let host = at.to_string();
    node.rig.put("wb/t1/gone", b"old").await;
    // The copies to the upstream do not end in the test: the records stay in the outbox.
    let held = Some(Duration::from_secs(24 * 3600));
    for op in [Op::Put, Op::Delete, Op::DeleteIfMatch] {
        node.rig.upstream.set_delay(op, held);
    }
    node.put("wb/t1/a/b", &[DISK], b"0123456789").await;
    let uri = format!("/{BUCKET}/wb/t1/gone");
    let reply = node
        .answer(sign(&node.config, "DELETE", &uri, &[DISK], b""))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);

    let get = |key: &str, extra: &[(&str, &str)]| {
        signed(&host, PEER_KEY, "GET", &path_of(key), extra, now)
    };
    let whole = send(at, get("wb/t1/a/b", &[])).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(whole.body, "0123456789");
    assert_eq!(whole.header("x-tierstore-ack"), "disk");
    assert_eq!(whole.header("content-length"), "10");
    assert!(whole.header("etag").starts_with('"'));
    assert!(!whole.header("last-modified").is_empty());

    let head = signed(&host, PEER_KEY, "HEAD", &path_of("wb/t1/a/b"), &[], now);
    let head = send(at, head).await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(head.header("content-length"), "10");
    assert_eq!(head.header("etag"), whole.header("etag"));
    assert!(head.body.is_empty());

    let part = send(at, get("wb/t1/a/b", &[("range", "bytes=2-4")])).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body, "234");
    assert_eq!(part.header("content-range"), "bytes 2-4/10");
    let past = send(at, get("wb/t1/a/b", &[("range", "bytes=10-")])).await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(past.header("content-range"), "bytes */10");

    let gone = send(at, get("wb/t1/gone", &[])).await;
    assert_eq!(
        (gone.status, gone.header(ANSWER)),
        (StatusCode::NOT_FOUND, "tombstone")
    );
    let none = send(at, get("wb/t1/none", &[])).await;
    assert_eq!(
        (none.status, none.header(ANSWER)),
        (StatusCode::NOT_FOUND, "none")
    );
    node.stop().await;
}

/// The parts of a request signed with the peer key.
fn parts_of(method: &str, uri: &str) -> (Parts, ServerConfig) {
    let rig = Rig::writing("peer-serve-parts");
    let config = ServerConfig::new("peer", PEER_KEY.0, PEER_KEY.1, rig.clock.clone());
    let now = rig.clock.now();
    let request = signed("127.0.0.1:1", PEER_KEY, method, uri, &[], now);
    (request.into_parts().0, config)
}

/// Asserts that a request of another method or path, or with no key in its path, is `400`, and
/// that a cache that owns no outbox answers `503` with `retry-after: 1`.
#[tokio::test]
async fn other_requests_are_400_and_a_process_without_the_outbox_is_503() {
    let rig = Rig::writing("peer-serve-unowned");
    for (method, uri) in [
        ("PUT", path_of("wb/k")),
        ("GET", "/other/wb/k".to_owned()),
        ("GET", PATH.to_owned()),
    ] {
        let (parts, config) = parts_of(method, &uri);
        let answer = respond(&rig.cache, &config, &parts, "0000000000000001");
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST, "{method} {uri}");
    }
    let (parts, config) = parts_of("GET", &path_of("wb/k"));
    let answer = respond(&rig.cache, &config, &parts, "0000000000000002");
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.headers().get("retry-after").unwrap(), "1");
}
