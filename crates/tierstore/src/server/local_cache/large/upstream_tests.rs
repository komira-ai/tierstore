//! The upstream of the read path over an S3 cold store ([`S3Upstream`]) against the loopback S3
//! service, which refuses a read with another entity tag (`412`) as S3 does and keeps every read
//! it took with its `Range` and its `If-Match`: what `LOCATE` finds, the condition every part
//! carries, the tag the front shows, and what each failure of the store is to the engine. A
//! hand-written loopback service stands for a store whose answer to a part has no `ETag`, or the
//! `ETag` of another object.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::fake::{Failure, FakeRead, FakeS3, Serving};
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store, S3Tuning};
use objstore_s3::{Capabilities, ObjectKey, ObjectStore as _};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::ids::{ByteRange as PackRange, Class, ClientId, PackKey, Rank};
use tierstore_fetch_api::upstream::{
    DriveSignals, GetRequest, Located, Location, PartResponse, Report, Sent, Source, SourceKind,
    Upstream, UpstreamError,
};
use tierstore_format::ids::Generation;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::upstream::{RETRY_AFTER_MS, S3Upstream, STORE, generation_of};
use crate::S3Backend;

const CONDITIONAL: Capabilities = Capabilities {
    conditional_put: true,
    object_lock: false,
};

/// A backend over the bucket of `s3`, signing with `key_id` and `secret`.
fn backend_as(s3: &FakeS3, key_id: &str, secret: &str) -> Arc<S3Backend> {
    backend_at(s3.endpoint(), key_id, secret)
}

/// A backend over the bucket of the service at `endpoint`, signing with `key_id` and `secret`.
fn backend_at(endpoint: &str, key_id: &str, secret: &str) -> Arc<S3Backend> {
    Arc::new(S3Backend::new(config_at(endpoint, key_id, secret)).unwrap())
}

/// The configuration of a backend over the bucket of the service at `endpoint`, signing with
/// `key_id` and `secret`.
fn config_at(endpoint: &str, key_id: &str, secret: &str) -> S3Config {
    S3Config {
        endpoint: endpoint.to_owned(),
        region: "us-east-1".to_owned(),
        bucket: "tier-test".to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new(key_id, secret),
        capabilities: Capabilities::default(),
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(60),
        min_body_rate: None,
    }
}

/// A backend over the bucket of `s3` whose one endpoint has one connection and a queue of eight
/// requests of each class waiting for it.
fn backend_of_one_connection(s3: &FakeS3) -> Arc<S3Backend> {
    let tuning = S3Tuning {
        connections_per_endpoint: 1,
        requests_waiting: 8,
        ..S3Tuning::default()
    };
    let config = config_at(s3.endpoint(), "test-key", "test-secret");
    Arc::new(S3Backend::new_tuned(config, tuning).unwrap())
}

/// The upstream over the bucket of `s3`.
fn upstream(s3: &FakeS3) -> S3Upstream {
    S3Upstream::new(backend_as(s3, "test-key", "test-secret"))
}

fn object(name: &str) -> ObjectKey {
    ObjectKey::new(name).unwrap()
}

fn pack(name: &str) -> PackKey {
    PackKey(name.to_owned())
}

/// A service holding `bytes` under `name`, a store on it, and the object's entity tag.
async fn holding(name: &str, bytes: &'static [u8]) -> (FakeS3, S3Store, String) {
    let s3 = FakeS3::start().await;
    let store = s3.store(CONDITIONAL);
    let key = object(name);
    store
        .put_new(&key, Bytes::from_static(bytes), None)
        .await
        .unwrap();
    let etag = store.head(&key).await.unwrap().etag;
    (s3, store, etag)
}

/// The location `LOCATE` found, or a panic.
fn found(located: Located) -> Location {
    match located {
        Located::Found(location) => location,
        other => panic!("not found: {other:?}"),
    }
}

/// A part of `name` at `generation`: `len` bytes from `offset`.
fn part(name: &str, generation: Generation, offset: u64, len: u64) -> GetRequest {
    GetRequest {
        key: pack(name),
        source: Source {
            device: STORE,
            kind: SourceKind::Hot {
                file: "s3".to_owned(),
                offset: 0,
            },
            extent: PackRange { offset: 0, len: 8 },
        },
        range: PackRange { offset, len },
        generation,
        class: Class::Demand,
        client: ClientId(1),
        rank: Rank(0),
    }
}

/// Every byte of a part, or its first error.
async fn bytes_of(response: PartResponse) -> Result<Vec<u8>, UpstreamError> {
    let mut body = response.body;
    let mut bytes = Vec::new();
    while let Some(piece) = body.next().await {
        bytes.extend_from_slice(&piece?);
    }
    Ok(bytes)
}

/// The HEADs the service took.
fn heads(s3: &FakeS3) -> usize {
    s3.requests()
        .iter()
        .filter(|request| request.starts_with("HEAD "))
        .count()
}

/// Asserts that `LOCATE` of a stored object names the generation its entity tag spells, its size,
/// and one source: the store's copy of the whole object.
#[tokio::test]
async fn locate_names_the_generation_of_the_entity_tag_and_one_whole_source() {
    let (s3, _store, etag) = holding("cas/a", b"abcdefgh").await;
    let location = found(upstream(&s3).locate(&pack("cas/a")).await.unwrap());
    let hex = etag.trim_matches('"');
    assert_eq!(hex.len(), 32);
    assert_eq!(location.generation.to_string(), hex);
    assert_eq!(location.size, Some(8));
    assert_eq!(
        location.sources,
        vec![Source {
            device: STORE,
            kind: SourceKind::Hot {
                file: "s3".to_owned(),
                offset: 0,
            },
            extent: PackRange { offset: 0, len: 8 },
        }]
    );
    assert!(location.conflicts.is_empty());
}

/// Asserts that `LOCATE` of a key the store holds no object under is a definitive miss.
#[tokio::test]
async fn locate_of_a_key_with_no_object_is_a_definitive_miss() {
    let s3 = FakeS3::start().await;
    let located = upstream(&s3).locate(&pack("cas/none")).await.unwrap();
    assert_eq!(located, Located::DefinitiveMiss);
}

/// Asserts that every part of an object carries `If-Match` with the tag `LOCATE` found, as the
/// store sent it, and the range of the part, and gives exactly the bytes of the range with the
/// generation of the answer; a second `LOCATE` of the same object changes nothing.
#[tokio::test]
async fn every_part_carries_if_match_with_the_tag_locate_found() {
    let (s3, _store, etag) = holding("cas/b", b"abcdefgh").await;
    let up = upstream(&s3);
    let g = found(up.locate(&pack("cas/b")).await.unwrap()).generation;
    assert_eq!(
        found(up.locate(&pack("cas/b")).await.unwrap()).generation,
        g
    );
    let first = up.get(part("cas/b", g, 0, 3)).await.unwrap();
    assert_eq!(first.generation, g);
    assert_eq!(first.signals, DriveSignals::default());
    assert_eq!(bytes_of(first).await.unwrap(), b"abc");
    let second = up.get(part("cas/b", g, 3, 5)).await.unwrap();
    assert_eq!(bytes_of(second).await.unwrap(), b"defgh");
    let read = |range: &str| FakeRead {
        key: "cas/b".to_owned(),
        range: Some(range.to_owned()),
        if_match: Some(etag.clone()),
    };
    assert_eq!(s3.reads(), vec![read("bytes=0-2"), read("bytes=3-7")]);
}

/// Asserts that a part of an object overwritten since `LOCATE` is refused as `412`, naming the
/// store, and that no byte of the new object is given.
#[tokio::test]
async fn a_part_of_an_object_overwritten_since_locate_is_precondition_failed() {
    let (s3, store, etag) = holding("cas/c", b"abcdefgh").await;
    let up = upstream(&s3);
    let g = found(up.locate(&pack("cas/c")).await.unwrap()).generation;
    let body = Bytes::from_static(b"ABCDEFGH");
    store
        .put_if_match(&object("cas/c"), body, &etag)
        .await
        .unwrap();
    let refused = up.get(part("cas/c", g, 0, 8)).await.unwrap_err();
    assert_eq!(
        refused,
        UpstreamError::PreconditionFailed {
            key: pack("cas/c"),
            device: STORE,
            actual: None,
        }
    );
}

/// Asserts that a part of an object deleted since `LOCATE` is not found at the store.
#[tokio::test]
async fn a_part_of_an_object_deleted_since_locate_is_not_found() {
    let (s3, store, etag) = holding("cas/d", b"abcdefgh").await;
    let up = upstream(&s3);
    let g = found(up.locate(&pack("cas/d")).await.unwrap()).generation;
    store
        .delete_if_match(&object("cas/d"), &etag)
        .await
        .unwrap();
    let refused = up.get(part("cas/d", g, 0, 8)).await.unwrap_err();
    assert_eq!(
        refused,
        UpstreamError::NotFound {
            key: pack("cas/d"),
            device: STORE,
        }
    );
}

/// Asserts that a part of a generation the upstream does not remember (an entry restored by the
/// journal after a restart) first asks HEAD, and is sent with the object's tag when the object is
/// still at that generation; and that one whose object moved to another generation is refused
/// as `412` naming the generation the store holds, with no GET sent.
#[tokio::test]
async fn a_part_of_a_generation_not_remembered_asks_head_first() {
    let (s3, store, etag) = holding("cas/e", b"abcdefgh").await;
    let g = generation_of(&etag);
    let fresh = upstream(&s3);
    let served = fresh.get(part("cas/e", g, 1, 2)).await.unwrap();
    assert_eq!(bytes_of(served).await.unwrap(), b"bc");
    assert_eq!(heads(&s3), 2);
    let moved = store
        .put_if_match(&object("cas/e"), Bytes::from_static(b"12345678"), &etag)
        .await
        .unwrap();
    let reads = s3.reads().len();
    let refused = upstream(&s3).get(part("cas/e", g, 0, 8)).await.unwrap_err();
    assert_eq!(
        refused,
        UpstreamError::PreconditionFailed {
            key: pack("cas/e"),
            device: STORE,
            actual: Some(generation_of(&moved)),
        }
    );
    assert_eq!(s3.reads().len(), reads);
}

/// Asserts that the tags of at most the limit of objects are remembered, the oldest forgotten
/// first: with room for one, a part of the first object located asks HEAD again, and one of the
/// last does not.
#[tokio::test]
async fn the_oldest_tag_is_forgotten_past_the_limit() {
    let (s3, store, _) = holding("cas/f", b"abcdefgh").await;
    let other = Bytes::from_static(b"other!!!");
    store.put_new(&object("cas/g"), other, None).await.unwrap();
    let up = S3Upstream::with_limit(backend_as(&s3, "test-key", "test-secret"), 1);
    let f = found(up.locate(&pack("cas/f")).await.unwrap()).generation;
    let g = found(up.locate(&pack("cas/g")).await.unwrap()).generation;
    let before = heads(&s3);
    bytes_of(up.get(part("cas/g", g, 0, 8)).await.unwrap())
        .await
        .unwrap();
    assert_eq!(heads(&s3), before);
    bytes_of(up.get(part("cas/f", f, 0, 8)).await.unwrap())
        .await
        .unwrap();
    assert_eq!(heads(&s3), before + 1);
}

/// Asserts that a store that answers `500` is unavailable to the engine, to be asked again
/// after [`RETRY_AFTER_MS`].
#[tokio::test]
async fn an_answer_of_the_5xx_class_is_unavailable() {
    let (s3, _store, _) = holding("cas/h", b"abcdefgh").await;
    s3.fail(Failure::Head(1));
    let refused = upstream(&s3).locate(&pack("cas/h")).await.unwrap_err();
    assert_eq!(
        refused,
        UpstreamError::Unavailable {
            key: pack("cas/h"),
            device: STORE,
            retry_after_ms: RETRY_AFTER_MS,
            signals: DriveSignals::default(),
        }
    );
}

/// Asserts that a store that refuses the request (a key it does not take: 403) is a failure of
/// the transport that carries the store's text.
#[tokio::test]
async fn a_refused_request_is_a_transport_failure_with_the_stores_text() {
    let (s3, _store, _) = holding("cas/i", b"abcdefgh").await;
    s3.require_credentials("test-key", "test-secret");
    let up = S3Upstream::new(backend_as(&s3, "other-key", "other-secret"));
    let refused = up.locate(&pack("cas/i")).await.unwrap_err();
    let UpstreamError::Transport {
        key,
        device,
        reason,
    } = refused
    else {
        panic!("not a transport failure: {refused:?}");
    };
    assert_eq!((key, device), (pack("cas/i"), STORE));
    assert!(reason.contains("403"), "{reason}");
}

/// Asserts that a key the store's client cannot send (a `..` segment) is a failure of the
/// transport for `LOCATE` and for a part, and that a part of no bytes is one too, with nothing
/// sent to the store.
#[tokio::test]
async fn a_key_or_a_range_the_store_cannot_be_sent_is_a_transport_failure() {
    let (s3, _store, etag) = holding("cas/j", b"abcdefgh").await;
    let up = upstream(&s3);
    let bad = up.locate(&pack("cas/../j")).await.unwrap_err();
    assert!(matches!(bad, UpstreamError::Transport { .. }), "{bad:?}");
    let g = found(up.locate(&pack("cas/j")).await.unwrap()).generation;
    let requests = s3.requests().len();
    let empty = up.get(part("cas/j", g, 0, 0)).await.unwrap_err();
    assert!(
        matches!(empty, UpstreamError::Transport { .. }),
        "{empty:?}"
    );
    let bad_part = up
        .get(part("cas/../j", generation_of(&etag), 0, 8))
        .await
        .unwrap_err();
    assert!(
        matches!(bad_part, UpstreamError::Transport { .. }),
        "{bad_part:?}"
    );
    assert_eq!(s3.requests().len(), requests);
}

/// Asserts that a tag of 32 hex digits is read as the 16 bytes it spells, with or without its
/// quotes, and that any other tag (a multipart upload's) is named by the first 16 bytes of the
/// SHA-256 of its text: two such tags name two generations, and a tag names one generation.
#[test]
fn a_generation_is_the_hex_of_the_tag_or_the_hash_of_its_text() {
    let hex = "0123456789abcdef0123456789abcdef";
    assert_eq!(generation_of(&format!("\"{hex}\"")).to_string(), hex);
    assert_eq!(generation_of(hex).to_string(), hex);
    let parts = generation_of("\"0123456789abcdef0123456789abcdef-3\"");
    assert_eq!(parts.to_string(), "bef743256b772bd6e5d1bbc6827eccab");
    assert_ne!(parts, generation_of("0123456789abcdef0123456789abcdef-4"));
    assert_eq!(parts, generation_of("0123456789abcdef0123456789abcdef-3"));
}

/// Asserts that the tag of a generation `LOCATE` found is the store's entity tag without its
/// quotes, as a HEAD of the key shows it, and that a generation not met has none.
#[tokio::test]
async fn the_tag_of_a_located_generation_is_the_stores_without_quotes() {
    let (s3, _store, etag) = holding("cas/t", b"abcdefgh").await;
    let up = upstream(&s3);
    let g = found(up.locate(&pack("cas/t")).await.unwrap()).generation;
    assert!(etag.starts_with('"'), "{etag}");
    assert_eq!(up.tag("cas/t", g).as_deref(), Some(etag.trim_matches('"')));
    assert_eq!(up.tag("cas/t", Generation([3; 16])), None);
    assert_eq!(up.tag("cas/other", g), None);
}

/// The tag the hand-written service of [`scripted`] gives its one object on a HEAD.
const TAGLESS: &str = "00112233445566778899aabbccddeeff";

/// A service on loopback that answers a HEAD of any key with an object of 10 bytes whose tag is
/// [`TAGLESS`], and any other request with the first 4 bytes of an object and the `ETag` `part`,
/// or none: a store whose answer to a part cannot say which object its bytes are of, or says
/// that they are of another object than the one asked for. Its endpoint.
async fn scripted(part: Option<&'static str>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    while let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = seen.starts_with(b"HEAD ");
                        seen.drain(..end + 4);
                        let answer = if head {
                            format!(
                                "HTTP/1.1 200 OK\r\nETag: \"{TAGLESS}\"\r\nContent-Length: 10\r\n\
                                 Last-Modified: Wed, 21 Oct 2026 07:28:00 GMT\r\n\r\n"
                            )
                        } else {
                            let tag = part.map(|tag| format!("ETag: \"{tag}\"\r\n"));
                            format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/10\r\n\
                                 {}Content-Length: 4\r\n\r\nabcd",
                                tag.unwrap_or_default()
                            )
                        };
                        if sock.write_all(answer.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    format!("http://{at}")
}

/// Asserts that a part whose answer has no `ETag` is refused as a failure of the transport that
/// says so, though the store answered with bytes: nothing says they are of the object `LOCATE`
/// found, whether or not the store kept the `If-Match` of the part.
#[tokio::test]
async fn a_part_whose_answer_has_no_etag_is_refused() {
    let up = S3Upstream::new(backend_at(&scripted(None).await, "test-key", "test-secret"));
    let location = found(up.locate(&pack("cas/u")).await.unwrap());
    assert_eq!(location.generation, generation_of(TAGLESS));
    let refused = up.get(part("cas/u", location.generation, 0, 4)).await;
    let UpstreamError::Transport {
        key,
        device,
        reason,
    } = refused.err().unwrap()
    else {
        panic!("not a transport failure");
    };
    assert_eq!((key, device), (pack("cas/u"), STORE));
    assert_eq!(
        reason,
        "the store's answer to the part has no ETag: which object its bytes are of cannot be told"
    );
}

/// Asserts that a part answered with the `ETag` of another object than the one asked for (a store
/// that did not keep the part's `If-Match`) answers with the generation that tag names, not the
/// one asked for, so the engine refuses its bytes as of another generation.
#[tokio::test]
async fn a_part_answered_with_another_objects_etag_names_that_generation() {
    const OTHER: &str = "ffeeddccbbaa99887766554433221100";
    let up = S3Upstream::new(backend_at(
        &scripted(Some(OTHER)).await,
        "test-key",
        "test-secret",
    ));
    let location = found(up.locate(&pack("cas/v")).await.unwrap());
    let answered = up.get(part("cas/v", location.generation, 0, 4)).await;
    let answered = answered.ok().unwrap();
    assert_eq!(answered.generation, generation_of(OTHER));
    assert_ne!(answered.generation, location.generation);
}

/// Asserts that a report of a bad cell sends nothing to the store.
#[tokio::test]
async fn a_report_sends_nothing_to_the_store() {
    let s3 = FakeS3::start().await;
    let up = upstream(&s3);
    let source = part("cas/k", Generation([1; 16]), 0, 1).source;
    let range = PackRange { offset: 0, len: 1 };
    up.report(&pack("cas/k"), &source, range, Report::Bitrot)
        .await;
    assert!(s3.requests().is_empty());
}

/// Asserts that the read path of a node with a mount provider finds the update check's objects in
/// no store: over a cold store that holds nothing of the check, its `LOCATE` of each tree's list
/// and of the pack is found with the object's size, the manifest of the tree without one is a
/// definitive miss, and the pack's parts are its bytes, with no request to the store; that a job's
/// pack is still the cold store's (located and read from it); and that the read path of a node
/// without a provider asks the cold store for the check's objects too, and finds them nowhere.
/// Catches a node whose read path asks the cold store for the check's objects: no store holds
/// them, so the cache finds no list of the check's trees and the tree placed from its manifest
/// reads as an I/O error through the mount, and `verify` fails every release on that node.
#[tokio::test]
async fn the_read_path_of_a_node_with_a_mount_provider_finds_the_check_objects_in_no_store() {
    use super::stack::read_upstream;
    use crate::server::provider::check::{TREES, WITHOUT_SIDECAR, pack as check_pack, pack_key};

    let (s3, _store, _) = holding("cas/job", b"abcdefgh").await;
    let (before, heads_before) = (s3.requests(), heads(&s3));
    let with = read_upstream(
        Arc::new(upstream(&s3)),
        Some(&crate::ContentAddressed::default()),
    );
    for tree in TREES {
        let list = found(with.locate(&pack(&tree.key())).await.unwrap());
        assert_eq!(list.size, Some(tree.list.len() as u64));
    }
    let absent = with.locate(&pack(&WITHOUT_SIDECAR.sidecar_key())).await;
    assert_eq!(absent.unwrap(), Located::DefinitiveMiss);
    let bytes = check_pack();
    let size = bytes.len() as u64;
    let location = found(with.locate(&pack(&pack_key())).await.unwrap());
    assert_eq!(location.size, Some(size));
    let read = with.get(part(&pack_key(), location.generation, 0, size));
    assert_eq!(bytes_of(read.await.unwrap()).await.unwrap(), bytes);
    assert_eq!(s3.requests(), before);

    let job = found(with.locate(&pack("cas/job")).await.unwrap());
    let read = with.get(part("cas/job", job.generation, 2, 3));
    assert_eq!(bytes_of(read.await.unwrap()).await.unwrap(), b"cde");
    assert_eq!(heads(&s3), heads_before + 1);

    let without = read_upstream(Arc::new(upstream(&s3)), None);
    for key in [pack_key(), TREES[0].key()] {
        let located = without.locate(&pack(&key)).await.unwrap();
        assert_eq!(located, Located::DefinitiveMiss, "{key}");
    }
    assert_eq!(heads(&s3), heads_before + 3);
}

/// Asserts that `LOCATE` asks the store as of the engine's class: with the one connection of the
/// store held by a `LOCATE` the service stalls, and a background, a prepare and a demand `LOCATE`
/// queued in that order, the service takes their HEADs demand first, then prepare, then
/// background, each answered, none refused. Catches an upstream that sends every request of the
/// engine as of one class, so that the store's queue serves them in the order they came.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locate_asks_the_store_as_of_the_engines_class() {
    let s3 = FakeS3::start().await;
    let backend = backend_of_one_connection(&s3);
    let up = Arc::new(S3Upstream::new(Arc::clone(&backend)));
    s3.serve_as(Serving::Stalled {
        prefix: "held/".to_owned(),
    });
    let ask = |name: &'static str, class: Class| {
        let up = Arc::clone(&up);
        tokio::spawn(async move { up.locate_as(&pack(name), class).await })
    };
    let mut asked = vec![ask("held/k", Class::Demand)];
    while s3.stalled_requests() != 1 {
        tokio::task::yield_now().await;
    }
    let counts = || backend.store.connection_counts();
    for (n, (name, class)) in [
        ("wait/background", Class::Background),
        ("wait/prepare", Class::Prepare),
        ("wait/demand", Class::Demand),
    ]
    .into_iter()
    .enumerate()
    {
        asked.push(ask(name, class));
        while counts().waiting != n + 1 {
            tokio::task::yield_now().await;
        }
    }
    s3.serve_as(Serving::All);
    for located in asked {
        assert_eq!(located.await.unwrap().unwrap(), Located::DefinitiveMiss);
    }
    let sent: Vec<String> = s3
        .requests()
        .into_iter()
        .filter(|line| line.contains("/wait/"))
        .collect();
    // `HEAD /<bucket>/wait/<name>`: the name.
    let order: Vec<&str> = sent
        .iter()
        .filter_map(|line| line.rsplit('/').next()?.split('?').next())
        .collect();
    assert_eq!(order, ["demand", "prepare", "background"], "{sent:?}");
    assert_eq!(counts().queue_full, 0);
}

/// Asserts that a part is asked of the store as of its class: with the one connection of the
/// store held by a `LOCATE` the service stalls, and a background, a prepare and a demand part
/// queued in that order (their generations remembered, so each is one GET), the service takes
/// their GETs demand first, then prepare, then background, each giving the bytes of its object,
/// none refused. Catches an upstream that sends the engine's parts as of one class, so that a pack
/// fill of the background is sent ahead of the part a job waits for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_part_asks_the_store_as_of_its_class() {
    let s3 = FakeS3::start().await;
    let store = s3.store(CONDITIONAL);
    let parts = [
        ("wait/background", Class::Background, &b"background"[..]),
        ("wait/prepare", Class::Prepare, &b"prepare"[..]),
        ("wait/demand", Class::Demand, &b"demand"[..]),
    ];
    for (name, _, bytes) in parts {
        let body = Bytes::copy_from_slice(bytes);
        store.put_new(&object(name), body, None).await.unwrap();
    }
    let backend = backend_of_one_connection(&s3);
    let up = Arc::new(S3Upstream::new(Arc::clone(&backend)));
    let mut generations = Vec::new();
    for (name, _, _) in parts {
        generations.push(found(up.locate(&pack(name)).await.unwrap()).generation);
    }
    s3.serve_as(Serving::Stalled {
        prefix: "held/".to_owned(),
    });
    let held = {
        let up = Arc::clone(&up);
        tokio::spawn(async move { up.locate(&pack("held/k")).await })
    };
    while s3.stalled_requests() != 1 {
        tokio::task::yield_now().await;
    }
    let counts = || backend.store.connection_counts();
    let mut asked = Vec::new();
    for (n, ((name, class, _), g)) in parts.into_iter().zip(generations).enumerate() {
        let request = GetRequest {
            class,
            ..part(name, g, 0, 4)
        };
        let up = Arc::clone(&up);
        // Each body is read in its own task: a part holds its connection until its body ends.
        asked.push(tokio::spawn(async move {
            bytes_of(up.get(request).await?).await
        }));
        while counts().waiting != n + 1 {
            tokio::task::yield_now().await;
        }
    }
    s3.serve_as(Serving::All);
    assert_eq!(held.await.unwrap().unwrap(), Located::DefinitiveMiss);
    for (served, (_, _, bytes)) in asked.into_iter().zip(parts) {
        assert_eq!(served.await.unwrap().unwrap(), bytes[..4]);
    }
    let order: Vec<String> = s3
        .reads()
        .into_iter()
        .map(|read| read.key)
        .filter(|key| key.starts_with("wait/"))
        .collect();
    assert_eq!(order, ["wait/demand", "wait/prepare", "wait/background"]);
    assert_eq!(counts().queue_full, 0);
}

/// Asserts that a part is out of the process only once its GET takes a connection of the store's
/// pool: with the one place held by an answer whose body is unread, the part's `Sent` reads
/// waiting (its wait is the node's own, not the store's); once the place is free, 10 s later on
/// the engine's clock, the part is sent, its `Sent` reads that time, and it gives its bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_is_out_only_once_its_get_takes_a_connection_of_the_store() {
    let (s3, _store, _etag) = holding("cas/pooled", b"abcdefgh").await;
    let tuning = S3Tuning {
        connections_per_endpoint: 1,
        ..S3Tuning::default()
    };
    let config = config_at(s3.endpoint(), "test-key", "test-secret");
    let backend = Arc::new(S3Backend::new_tuned(config, tuning).unwrap());
    let upstream = Arc::new(S3Upstream::new(backend.clone()));
    let located = found(upstream.locate(&pack("cas/pooled")).await.unwrap());
    let held = backend
        .store
        .get_stream(&object("cas/pooled"), None)
        .await
        .unwrap();
    let clock = ManualClock::new();
    clock.advance(7);
    let sent = Arc::new(Sent::new(Arc::new(clock.clone())));

    let get = tokio::spawn({
        let (upstream, sent) = (upstream.clone(), sent.clone());
        let part = part("cas/pooled", located.generation, 2, 3);
        async move { upstream.get_sent(part, &sent).await }
    });
    while backend.store.connection_counts().waiting == 0 && !get.is_finished() {
        tokio::task::yield_now().await;
    }
    assert_eq!(sent.at(), None);
    clock.advance(10_000);
    drop(held);
    let response = get.await.unwrap().unwrap();
    assert_eq!(sent.at(), Some(10_007));
    assert_eq!(bytes_of(response).await.unwrap(), b"cde");
}
