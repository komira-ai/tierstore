//! The levels of acknowledgement at the S3 front: the header `x-tierstore-ack` of a `PUT` or a
//! `DELETE`, the level a node's writes reach, and the answer that names it, on a cache node made
//! from its file and on a storage node.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body_util::BodyExt as _;
use hyper::body::{Body, Frame};
use hyper::header::HeaderValue;
use hyper::{Request, StatusCode};

use super::is_object_write;
use crate::server::auth::sign;
use crate::server::config::settings_from_text;
use crate::server::config_testing::DEFAULTS;
use crate::server::local_cache::AckLevel;
use crate::server::local_cache::testing::{Rig, never_expires, wait_until};
use crate::server::ops::behind_tests::{
    CREATE, DISK, Node, PAGE, Spec, node_on, rig as writing_rig, text,
};
use crate::server::outbox::node::{Ordered, OutboxSettings, Through};
use crate::server::request::Target;
use crate::server::testing::{
    BUCKET, KEY_ID, NOW, Reply, Rig as StorageRig, SECRET, checksum, texts,
};
use crate::server::{Server, ServerConfig};
use crate::{Backend, Op};

/// The header of the levels.
const ACK: &str = "x-tierstore-ack";

/// The header that asks for `hot`.
const HOT: (&str, &str) = (ACK, "hot");

/// The refusal of a header that is not a level.
const NOT_A_LEVEL: &str = "x-tierstore-ack must be one of page, disk, hot and cold, given once";

/// The refusal of `cold` on a node whose writes reach `hot`.
const NOT_CONFIRMED: &str =
    "x-tierstore-ack: cold is more than this node confirms; its writes are answered at hot";

/// A cache node's file that writes through and keeps `cas/`, with `cache_extra` in
/// `[local_cache]` and the tables `more` after it.
fn cache_node(cache_extra: &str, more: &str) -> String {
    format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path          = "/c"
budget        = "1MiB"
write_through = true
{cache_extra}

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
{more}
"#
    )
}

/// A request body that records whether the server asked it for a byte.
struct Watched {
    polled: Arc<AtomicBool>,
    bytes: Option<Bytes>,
}

impl Body for Watched {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        this.polled.store(true, Ordering::SeqCst);
        Poll::Ready(this.bytes.take().map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// The answer of `server` to `request`, read whole.
async fn answer<B>(server: &Server, request: Request<B>) -> Reply
where
    B: Body + Send,
    B::Data: Send,
    B::Error: Into<crate::server::request::BoxError>,
{
    let response = server.handle(request).await;
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// The request of `method` for `key`, signed with the full key of `config` and the headers
/// `extra`, then given the headers `unsigned`, which the signature does not cover.
fn request(
    config: &ServerConfig,
    (method, key): (&str, &str),
    extra: &[(&str, &str)],
    unsigned: &[HeaderValue],
    body: &[u8],
) -> Request<Watched> {
    let uri = format!("/{BUCKET}/{key}");
    let (mut parts, _) = sign(config, method, &uri, extra, body).into_parts();
    for value in unsigned {
        parts.headers.append(ACK, value.clone());
    }
    let polled = Arc::new(AtomicBool::new(false));
    let bytes = Some(Bytes::copy_from_slice(body));
    Request::from_parts(parts, Watched { polled, bytes })
}

/// The answer to `request`, and whether its body was asked for a byte.
async fn sent(server: &Server, request: Request<Watched>) -> (Reply, bool) {
    let polled = Arc::clone(&request.body().polled);
    let reply = answer(server, request).await;
    (reply, polled.load(Ordering::SeqCst))
}

/// The status, the error code and the message of an answer.
fn refusal(reply: &Reply) -> (u16, String, String) {
    let message = texts(&reply.body, "Message").concat();
    (reply.status.as_u16(), reply.code(), message)
}

/// A server in front of the cache of a cache node made from `text`.
struct Front {
    rig: Rig,
    server: Arc<Server>,
    config: ServerConfig,
}

impl Front {
    /// The front of the cache the file `text` makes, in a scratch directory called `name`, over
    /// an upstream in memory.
    fn of(name: &str, text: &str) -> Self {
        let settings = settings_from_text(text, DEFAULTS).unwrap();
        let made = settings.into_cache().unwrap().cache;
        let rig = Rig::with(name, |config| {
            let path = config.path.clone();
            *config = made;
            config.path = path;
            never_expires(config);
        });
        rig.clock.set(NOW);
        let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, rig.clock.clone());
        config.rate_clock = rig.clock.clone();
        config.cache = Some(rig.cache.clone());
        config.cache_writes = rig.config.write_through;
        let backend: Arc<dyn Backend> = Arc::new(rig.cache.clone());
        let server = Server::new(backend, config.clone());
        Self {
            rig,
            server,
            config,
        }
    }

    /// The answer to `method` of `key` with the signed headers `extra`, and whether the body was
    /// read.
    async fn send(
        &self,
        method: &str,
        key: &str,
        extra: &[(&str, &str)],
        body: &[u8],
    ) -> (Reply, bool) {
        let request = request(&self.config, (method, key), extra, &[], body);
        sent(&self.server, request).await
    }

    /// The same, with the values `values` of the header of the levels added unsigned.
    async fn send_unsigned(
        &self,
        method: &str,
        key: &str,
        values: &[HeaderValue],
    ) -> (Reply, bool) {
        let request = request(&self.config, (method, key), &[], values, b"a body");
        sent(&self.server, request).await
    }

    /// Whether the upstream holds `key`, read behind the cache.
    async fn upstream_holds(&self, key: &str) -> bool {
        self.rig.tamper.memory.head(key).await.is_ok()
    }

    /// The calls the upstream has had, of every kind.
    fn upstream_calls(&self) -> u64 {
        let ops = [
            Op::AbortUpload,
            Op::CompleteUpload,
            Op::CreateUpload,
            Op::Delete,
            Op::DeleteIfMatch,
            Op::Get,
            Op::Head,
            Op::List,
            Op::ListParts,
            Op::ListUploads,
            Op::Put,
            Op::PutIfMatch,
            Op::UploadPart,
        ];
        ops.iter().map(|op| self.rig.calls(*op)).sum()
    }
}

/// Asserts that a `page` or `disk` header under a prefix that is not open to write-behind (no
/// policy says `writers = "node"`; none can in this release) is answered at the level the node's
/// writes reach, `hot`: the object is at the upstream when the answer comes, and the answer's
/// `x-tierstore-ack` says `hot`, under a prefix with no policy level and under one whose policy
/// sets `ack = "hot"` alike; and that a delete that asks for `page` is answered the same way.
#[tokio::test]
async fn a_write_behind_put_outside_an_open_prefix_is_answered_at_the_policy_level() {
    let text = cache_node("", "[[policy]]\nprefix = \"tables/\"\nack = \"hot\"\n");
    let front = Front::of("ack-outside-open", &text);
    for (key, level) in [
        ("cas/a", "disk"),
        ("cas/b", "page"),
        ("tables/a", "disk"),
        ("tables/b", "page"),
    ] {
        let extra = [("if-none-match", "*"), (ACK, level)];
        let (reply, _) = front.send("PUT", key, &extra, b"behind").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        assert_eq!(reply.header(ACK), "hot", "{key}");
        assert!(front.upstream_holds(key).await, "{key}");
    }
    let (reply, _) = front.send("DELETE", "cas/a", &[(ACK, "page")], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(reply.header(ACK), "hot");
    assert!(!front.upstream_holds("cas/a").await);
}

/// Asserts that a `cold` header on a node whose writes reach `hot` is refused 501 `NotImplemented`
/// naming both levels, before the body is read and before any call of the upstream, so nothing
/// is stored; that a delete is refused the same way and the object stays; and that a storage
/// node, which has no local cache and answers when its hot tier has a write, refuses it too.
#[tokio::test]
async fn a_cold_request_the_node_cannot_confirm_is_501_before_the_body() {
    let front = Front::of("ack-cold-501", &cache_node("", ""));
    let before = front.upstream_calls();
    let extra = [("if-none-match", "*"), (ACK, "cold")];
    let (reply, read) = front.send("PUT", "cas/a", &extra, b"never read").await;
    let wanted = (501, "NotImplemented".to_owned(), NOT_CONFIRMED.to_owned());
    assert_eq!(refusal(&reply), wanted);
    assert!(!read, "the body was read");
    assert_eq!(reply.header(ACK), "");
    assert_eq!(front.upstream_calls(), before);
    assert!(!front.upstream_holds("cas/a").await);

    front.rig.put("cas/kept", b"kept").await;
    let (reply, _) = front
        .send("DELETE", "cas/kept", &[(ACK, "cold")], b"")
        .await;
    assert_eq!(refusal(&reply), wanted);
    assert!(front.upstream_holds("cas/kept").await);

    let storage = StorageRig::new(1 << 20).await;
    let puts = storage.hot.calls(Op::Put) + storage.cold.calls(Op::Put);
    let request = request(&storage.config, ("PUT", "k"), &extra, &[], b"never read");
    let (reply, read) = sent(&storage.server, request).await;
    assert_eq!(refusal(&reply), wanted);
    assert!(!read, "the body was read");
    assert_eq!(
        storage.hot.calls(Op::Put) + storage.cold.calls(Op::Put),
        puts
    );
}

/// Asserts that a header that is not one of the four levels, in any case or spacing, with
/// bytes that are not text, empty, or given twice (even twice the same level), is refused 400
/// `InvalidArgument` before the body is read, on a put and on a delete, and that nothing reaches
/// the upstream.
#[tokio::test]
async fn an_unknown_level_is_400() {
    let front = Front::of("ack-unknown-400", &cache_node("", ""));
    let wanted = (400, "InvalidArgument".to_owned(), NOT_A_LEVEL.to_owned());
    let before = front.upstream_calls();
    for value in ["warm", "HOT", "Hot", " hot", "hot,cold", "", "none"] {
        let header = HeaderValue::from_str(value).unwrap();
        for method in ["PUT", "DELETE"] {
            let (reply, read) = front
                .send_unsigned(method, "cas/a", std::slice::from_ref(&header))
                .await;
            assert_eq!(refusal(&reply), wanted, "{method} {value:?}");
            assert!(!read, "{method} {value:?}: the body was read");
        }
    }
    let raw = HeaderValue::from_bytes(b"h\xffot").unwrap();
    let twice = [
        HeaderValue::from_static("hot"),
        HeaderValue::from_static("hot"),
    ];
    for values in [vec![raw], twice.to_vec()] {
        let (reply, read) = front.send_unsigned("PUT", "cas/a", &values).await;
        assert_eq!(refusal(&reply), wanted, "{values:?}");
        assert!(!read, "{values:?}: the body was read");
    }
    assert_eq!(front.upstream_calls(), before);
}

/// Asserts that a write with no header, under no policy level, is today's write on a file with
/// and without `[local_cache.outbox]`: the same status and the same answer headers, none of them
/// `x-tierstore-ack`, the object at the upstream; the table changes nothing in the settings the
/// file makes but the outbox's own, which are its path with the outbox's defaults and the order
/// group of the file's one policy, and neither loading the file nor opening the cache makes a
/// directory of it.
#[tokio::test]
async fn a_put_with_no_level_is_exactly_todays_put() {
    let scratch = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "ack-outbox-dir");
    let outbox = scratch.path().join("outbox");
    let table = format!(
        "\n[local_cache.outbox]\npath = \"{}\"\nbudget = \"1GiB\"\n",
        outbox.display()
    );
    let with = cache_node("", &table);
    let without = cache_node("", "");
    let made = |text: &str| {
        let settings = settings_from_text(text, DEFAULTS).unwrap();
        settings.into_cache().unwrap()
    };
    let mut kept = made(&with);
    let settings = kept.cache.outbox.take();
    let mut wanted = OutboxSettings::at(outbox.clone(), 1 << 30);
    wanted.ordered = vec![Ordered {
        prefix: "cas/".to_owned(),
        order: None,
    }];
    let wanted = Some(wanted);
    assert_eq!(format!("{settings:?}"), format!("{wanted:?}"));
    assert_eq!(format!("{kept:?}"), format!("{:?}", made(&without)));
    let mut seen = Vec::new();
    for (name, text) in [("ack-none-outbox", with), ("ack-none-plain", without)] {
        let front = Front::of(name, &text);
        let (put, _) = front
            .send("PUT", "cas/a", &[("if-none-match", "*")], b"today")
            .await;
        assert_eq!(put.status, StatusCode::OK, "{name}: {}", put.body);
        assert!(front.upstream_holds("cas/a").await, "{name}");
        let (gone, _) = front.send("DELETE", "cas/a", &[], b"").await;
        assert_eq!(gone.status, StatusCode::NO_CONTENT, "{name}");
        for reply in [&put, &gone] {
            assert!(!reply.headers.contains_key(ACK), "{name}");
        }
        let names = |reply: &Reply| {
            let mut names: Vec<String> = reply.headers.keys().map(|n| n.to_string()).collect();
            names.sort();
            names
        };
        seen.push((names(&put), names(&gone)));
    }
    assert_eq!(seen[0], seen[1]);
    assert!(!outbox.exists(), "the start made the outbox directory");
}

/// Asserts that on a cache node whose `upstream_level` says the upstream is the final store, a
/// `cold` header is taken and answered `cold`, and so is every weaker one, on a put and on a
/// delete; and that a policy with `ack = "cold"` names `cold` in the answer to a write that asks
/// nothing.
#[tokio::test]
async fn a_cold_put_through_an_upstream_that_is_the_final_store_is_answered_cold() {
    let text = cache_node(
        "upstream_level = \"cold\"",
        "[[policy]]\nprefix = \"tables/\"\nack = \"cold\"\n",
    );
    let front = Front::of("ack-cold-final", &text);
    for (key, level) in [("cas/a", "cold"), ("cas/b", "hot"), ("cas/c", "page")] {
        let extra = [("if-none-match", "*"), (ACK, level)];
        let (reply, _) = front.send("PUT", key, &extra, b"final").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        assert_eq!(reply.header(ACK), "cold", "{key}");
        assert!(front.upstream_holds(key).await, "{key}");
    }
    let (reply, _) = front
        .send("PUT", "tables/t", &[("if-none-match", "*")], b"t")
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.header(ACK), "cold");
    let (reply, _) = front.send("DELETE", "cas/a", &[(ACK, "cold")], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(reply.header(ACK), "cold");
    assert!(!front.upstream_holds("cas/a").await);
}

/// Asserts that the level of a policy is named in the answer to a write that asks nothing, where
/// the longest prefix that holds its key sets one (the empty prefix holds every key no other
/// policy holds), and not where the longest prefix sets none; that a refused write names no
/// level; and that a read with the header is neither refused nor answered with one.
#[tokio::test]
async fn a_policy_level_is_named_by_the_longest_prefix_and_reads_ignore_the_header() {
    let text = cache_node("", "[[policy]]\nprefix = \"\"\nack = \"hot\"\n");
    let front = Front::of("ack-policy-longest", &text);
    let create = [("if-none-match", "*")];
    let (reply, _) = front.send("PUT", "other/a", &create, b"o").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.header(ACK), "hot");
    let (reply, _) = front.send("PUT", "cas/a", &create, b"c").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(!reply.headers.contains_key(ACK));
    let (reply, _) = front.send("PUT", "other/a", &create, b"o").await;
    assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED);
    assert!(!reply.headers.contains_key(ACK));
    let (reply, _) = front.send("DELETE", "other/a", &[], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(reply.header(ACK), "hot");
    for method in ["GET", "HEAD"] {
        let (reply, _) = front.send(method, "cas/a", &[(ACK, "cold")], b"").await;
        assert_eq!(reply.status, StatusCode::OK, "{method}: {}", reply.body);
        assert!(!reply.headers.contains_key(ACK), "{method}");
        let (reply, _) = front.send(method, "cas/a", &[(ACK, "warm")], b"").await;
        assert_eq!(reply.status, StatusCode::OK, "{method}: {}", reply.body);
    }
}

/// Asserts that a storage node, which has no local cache, answers a put and a delete that ask for
/// `page`, `disk` or `hot` at `hot` once its tiers have the write, and a write that asks nothing
/// as before, without the header.
#[tokio::test]
async fn a_node_without_a_cache_answers_at_hot() {
    let rig = StorageRig::new(1 << 20).await;
    for (key, level) in [("a", "page"), ("b", "disk"), ("c", "hot")] {
        let uri = format!("/{BUCKET}/{key}");
        let extra = [("if-none-match", "*"), (ACK, level)];
        let reply = rig.send("PUT", &uri, &extra, b"stored").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        assert_eq!(reply.header(ACK), "hot", "{key}");
        assert!(rig.hot_mem.head(key).await.is_ok(), "{key}");
    }
    let reply = rig.put("d", b"plain").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(!reply.headers.contains_key(ACK));
    let uri = format!("/{BUCKET}/a");
    let reply = rig.send("DELETE", &uri, &[(ACK, "disk")], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(reply.header(ACK), "hot");
}

/// The value of the series `series` (its name and its labels) in the `/metricz` text `metricz`.
fn series(metricz: &str, series: &str) -> String {
    let found = metricz
        .lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '));
    found
        .unwrap_or_else(|| panic!("no {series} in\n{metricz}"))
        .to_owned()
}

/// The node of a rig that writes through, its outbox open to `wb/` alone.
fn counting_node(name: &str) -> (Rig, Node) {
    let rig = writing_rig(name);
    let node = node_on(&rig, &rig.cache, Spec::new());
    (rig, node)
}

/// The answer to the put of `key` through `node`, which is a 200.
async fn put_ok(node: &Node, key: &str, extra: &[(&str, &str)]) -> Reply {
    let reply = node.put(key, extra, b"body").await;
    assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
    reply
}

/// The bytes of the lane files in the outbox directory of `rig`.
fn lane_bytes_on_disk(rig: &Rig) -> u64 {
    let files = std::fs::read_dir(rig.dir.path().join("outbox")).unwrap();
    let lanes = files
        .map(|file| file.unwrap())
        .filter(|file| file.path().extension().is_some_and(|ext| ext == "lane"));
    lanes.map(|file| file.metadata().unwrap().len()).sum()
}

/// Asserts that each gauge of section 10 on `/metricz` equals the state after each step of a node
/// whose upstream holds its copies on the test's word: nothing held; three records written behind
/// (their records, their bytes, the bytes of the lane files, and the age of the oldest on the
/// injected clock); one copied, one found the same upstream and one a conflict kept for the
/// operator (the gauges of what is left, the kept record, the copy times and the failed
/// attempt); and the kept record dropped (everything back at 0, and the loss counted).
#[tokio::test]
async fn the_outbox_gauges_match_the_records() {
    let rig = writing_rig("tsack-gauges");
    rig.put("wb/same", &text(1, 10)).await;
    rig.put("wb/conf", b"theirs").await;
    let gate = rig.tamper.hold_puts();
    let node = node_on(&rig, &rig.cache, Spec::new());
    let read = || {
        let metricz = rig.cache.metrics();
        [
            "tierstore_outbox_unpassed_records",
            "tierstore_outbox_unpassed_bytes",
            "tierstore_outbox_lane_bytes",
            "tierstore_outbox_oldest_unpassed_seconds",
            "tierstore_outbox_kept_records",
        ]
        .map(|name| series(&metricz, name))
    };
    assert_eq!(read(), ["0", "0", "0", "0", "0"]);

    let written = [
        ("wb/a", DISK, text(0, 10)),
        ("wb/same", PAGE, text(1, 10)),
        ("wb/conf", DISK, text(2, 20)),
    ];
    for (key, level, body) in &written {
        let reply = node.put(key, &[*level, CREATE], body).await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
    }
    let lanes = lane_bytes_on_disk(&rig).to_string();
    assert_eq!(read(), ["3", "40", lanes.as_str(), "0", "0"]);
    let metricz = rig.cache.metrics();
    assert_eq!(
        series(&metricz, "tierstore_outbox_acks_total{level=\"page\"}"),
        "1"
    );
    assert_eq!(
        series(&metricz, "tierstore_outbox_acks_total{level=\"disk\"}"),
        "2"
    );

    rig.clock.advance(1500);
    assert_eq!(read()[3], "1.5");
    gate.add_permits(3);
    wait_until("one record is kept and the others passed", || {
        let metrics = node.outbox.metrics();
        metrics.unpassed_records == 1 && metrics.kept_records == 1
    })
    .await;
    let [records, bytes, lanes, oldest, kept] = read();
    assert_eq!((records.as_str(), bytes.as_str()), ("1", "20"));
    assert!(lanes.parse::<u64>().unwrap() >= 20, "{lanes}");
    assert_eq!((oldest.as_str(), kept.as_str()), ("1.5", "1"));
    let metricz = rig.cache.metrics();
    let expected = [
        ("tierstore_outbox_passed_total{outcome=\"created\"}", "1"),
        ("tierstore_outbox_passed_total{outcome=\"same\"}", "1"),
        (
            "tierstore_outbox_copy_failures_total{reason=\"exists\"}",
            "1",
        ),
        ("tierstore_outbox_copy_seconds_bucket{le=\"1\"}", "0"),
        ("tierstore_outbox_copy_seconds_bucket{le=\"2.5\"}", "2"),
        ("tierstore_outbox_copy_seconds_bucket{le=\"+Inf\"}", "2"),
        ("tierstore_outbox_copy_seconds_sum", "3"),
        ("tierstore_outbox_copy_seconds_count", "2"),
        ("tierstore_outbox_lost_records_total{why=\"dropped\"}", "0"),
    ];
    for (name, value) in expected {
        assert_eq!(series(&metricz, name), value, "{name}");
    }

    let kept = node.outbox.kept();
    assert_eq!(kept.len(), 1);
    node.outbox.drop_kept(kept[0].seq.0).unwrap();
    wait_until("the dropped record left", || {
        node.outbox.metrics().unpassed_records == 0
    })
    .await;
    let [records, bytes, _, oldest, kept] = read();
    assert_eq!(
        (
            records.as_str(),
            bytes.as_str(),
            oldest.as_str(),
            kept.as_str()
        ),
        ("0", "0", "0", "0")
    );
    let metricz = rig.cache.metrics();
    let dropped = series(
        &metricz,
        "tierstore_outbox_lost_records_total{why=\"dropped\"}",
    );
    assert_eq!(dropped, "1");
    node.stop().await;
}

/// Asserts that a node with an outbox counts each `PUT` and `DELETE` of an object it answers
/// 2xx, by the level its answer names, or the level its writes reach (`hot`) when the answer
/// names none; and counts no read, no put refused 412, and no request that is not a `PUT` or
/// `DELETE` of an object. The count is on `/metricz`.
#[tokio::test]
async fn the_answers_of_a_node_with_an_outbox_are_counted_by_their_level() {
    let (rig, node) = counting_node("tsack-acks");
    assert_eq!(
        put_ok(&node, "wb/a", &[DISK, CREATE]).await.header(ACK),
        "disk"
    );
    assert_eq!(put_ok(&node, "wb/b", &[PAGE]).await.header(ACK), "page");
    node.copied().await;
    assert_eq!(put_ok(&node, "wb/c", &[]).await.header(ACK), "");
    assert_eq!(put_ok(&node, "other/h", &[HOT]).await.header(ACK), "hot");
    assert_eq!(put_ok(&node, "other/d", &[DISK]).await.header(ACK), "hot");
    assert_eq!(put_ok(&node, "other/p", &[PAGE]).await.header(ACK), "hot");
    let deleted = node.call("DELETE", "/wb/a", &[DISK], b"").await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(deleted.header(ACK), "disk");
    let deleted = node.call("DELETE", "/other/h", &[], b"").await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(node.outbox.metrics().acks, [1, 2, 5, 0]);

    let again = node.put("wb/c", &[CREATE], b"body").await;
    assert_eq!(again.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(node.get("wb/c", &[]).await.status, StatusCode::OK);
    let list = node.call("GET", "?list-type=2", &[], b"").await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    assert_eq!(node.outbox.metrics().acks, [1, 2, 5, 0]);
    node.copied().await;
    let metricz = rig.cache.metrics();
    for (level, count) in [("page", "1"), ("disk", "2"), ("hot", "5"), ("cold", "0")] {
        let name = format!("tierstore_outbox_acks_total{{level=\"{level}\"}}");
        assert_eq!(series(&metricz, &name), count, "{level}");
    }
    node.stop().await;
}

/// Asserts that DeleteObjects counts each key it deletes as an answer: the keys of a policy that
/// writes behind at `disk` as `disk`, and the keys deleted through, after a barrier or for a key
/// under a policy at `page` that no open prefix holds, as `hot`; and counts a key it refuses
/// (`_journal/` is the proxy's) not at all. The key outside every open prefix is counted written
/// through as `not_open`.
#[tokio::test]
async fn delete_objects_counts_each_key_it_deletes() {
    let rig = Rig::with("tsack-delete-objects", |config| {
        config.write_through = true;
        config.acks = vec![
            ("wb/".to_owned(), Some(AckLevel::Disk)),
            ("tables/".to_owned(), Some(AckLevel::Page)),
        ];
    });
    rig.clock.set(NOW);
    for key in ["wb/x", "wb/y", "other/z", "tables/t"] {
        rig.put(key, b"up").await;
    }
    let node = node_on(&rig, &rig.cache, Spec::new());
    let keys = ["wb/x", "wb/y", "other/z", "tables/t", "_journal/k"];
    let objects: String = keys
        .iter()
        .map(|key| format!("<Object><Key>{key}</Key></Object>"))
        .collect();
    let doc = format!("<Delete>{objects}</Delete>");
    let md5 = checksum("content-md5", doc.as_bytes());
    let reply = node
        .call("POST", "?delete", &[("content-md5", &md5)], doc.as_bytes())
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        texts(&reply.body, "Code"),
        ["AccessDenied"],
        "{}",
        reply.body
    );
    let metrics = node.outbox.metrics();
    assert_eq!(metrics.acks, [0, 2, 2, 0]);
    assert_eq!(node.outbox.written_through(Through::NotOpen), 1);
    node.copied().await;
    node.stop().await;
}

/// Asserts that a write that asks for `page` or `disk` of a key under no open prefix, in the
/// header or by the key's policy, is answered at `hot` and counted written through as `not_open`
/// once; and that a write behind under the open prefix, a write at `hot` and a write that asks
/// nothing are not counted so. The count is on `/metricz`.
#[tokio::test]
async fn a_page_or_disk_write_under_no_open_prefix_is_counted_as_not_open() {
    let (rig, node) = counting_node("tsack-not-open");
    for (key, level) in [("other/a", DISK), ("other/b", PAGE)] {
        let reply = node.put(key, &[level], b"through").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        assert_eq!(reply.header(ACK), "hot", "{key}");
    }
    let deleted = node.call("DELETE", "/other/a", &[PAGE], b"").await;
    assert_eq!(deleted.header(ACK), "hot");
    assert_eq!(node.outbox.written_through(Through::NotOpen), 3);

    for (key, extra) in [("wb/c", [DISK, CREATE]), ("other/c", [HOT, CREATE])] {
        let reply = node.put(key, &extra, b"x").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
    }
    let reply = node.put("other/d", &[], b"x").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(node.outbox.written_through(Through::NotOpen), 3);
    for why in Through::ALL.iter().filter(|why| **why != Through::NotOpen) {
        assert_eq!(node.outbox.written_through(*why), 0, "{}", why.label());
    }
    let metricz = rig.cache.metrics();
    let name = "tierstore_outbox_written_through_total{reason=\"not_open\"}";
    assert_eq!(series(&metricz, name), "3");
    node.copied().await;
    node.stop().await;
}

/// Asserts which requests are the whole write of an object that an answer is counted for: a `PUT`
/// or `DELETE` of an object, with or without a query that is no part of a multipart upload; and
/// not a part of an upload, the abort of one, its start, a read, or a request of the bucket.
#[test]
fn only_the_whole_write_of_an_object_is_an_answer_to_count() {
    let parts = |method: &str, uri: &str| {
        let request = Request::builder().method(method).uri(uri).body(()).unwrap();
        request.into_parts().0
    };
    let object = Target::Object("k".to_owned());
    for (method, uri, counted) in [
        ("PUT", "/b/k", true),
        ("DELETE", "/b/k", true),
        ("PUT", "/b/k?x-id=PutObject", true),
        ("PUT", "/b/k?partNumber=1&uploadId=u", false),
        ("DELETE", "/b/k?uploadId=u", false),
        ("PUT", "/b/k?uploads", false),
        ("GET", "/b/k", false),
        ("POST", "/b/k", false),
    ] {
        let found = is_object_write(&parts(method, uri), &object);
        assert_eq!(found, counted, "{method} {uri}");
    }
    let bucket = is_object_write(&parts("PUT", "/b"), &Target::Bucket);
    assert!(!bucket);
}
