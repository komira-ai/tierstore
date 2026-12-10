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

use crate::server::auth::sign;
use crate::server::config::settings_from_text;
use crate::server::config_testing::DEFAULTS;
use crate::server::local_cache::testing::{Rig, never_expires};
use crate::server::outbox::node::{Ordered, OutboxSettings};
use crate::server::testing::{BUCKET, KEY_ID, NOW, Reply, Rig as StorageRig, SECRET, texts};
use crate::server::{Server, ServerConfig};
use crate::{Backend, Op};

/// The header of the levels.
const ACK: &str = "x-tierstore-ack";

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
