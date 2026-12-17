//! The S3 front's writes behind and its reads of the outbox (`docs/design/ack-levels.md`, 6.4, 7.5
//! and 8.1): a node whose cache has an outbox, the keys under `wb/` open to it, over an upstream
//! that holds the copies on the test's word. The node and its calls serve the barrier tests too
//! (`barrier_tests`).

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, StatusCode};
use sha2::{Digest as _, Sha256};
use tierstore_limits::Manager;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::outbox_copier::{CopierConfig, Counts};
use crate::server::auth::sign;
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::local_cache::{AckLevel, LocalCache};
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::lanes::LaneConfig;
use crate::server::outbox::node::{
    OpenPrefix, Ordered, Outbox, OutboxSettings, PeerSettings, Through,
};
use crate::server::testing::{BUCKET, KEY_ID, NOW, Reply, SECRET, checksum, texts};
use crate::server::{Server, ServerConfig};
use crate::{Backend, Op, Sleeper, TokioSleeper};

pub(super) const DISK: (&str, &str) = ("x-tierstore-ack", "disk");
pub(super) const PAGE: (&str, &str) = ("x-tierstore-ack", "page");
pub(super) const CREATE: (&str, &str) = ("if-none-match", "*");

/// The front of a node and its outbox, whose copier runs until the node is stopped or killed.
pub(super) struct Node {
    server: Arc<Server>,
    config: ServerConfig,
    pub(super) outbox: Arc<Outbox>,
    halt: Arc<Notify>,
    running: JoinHandle<()>,
}

/// What a node's outbox is opened with.
pub(super) struct Spec {
    /// The most records not yet passed.
    pub(super) max_records: usize,
    /// The prefixes open to write-behind.
    pub(super) open: Vec<OpenPrefix>,
    /// Every policy's prefix and order group.
    pub(super) ordered: Vec<Ordered>,
    /// The most a barrier waits.
    pub(super) barrier_wait: Duration,
    /// What the copier's retries and the barriers wait through.
    pub(super) sleeper: Arc<dyn Sleeper>,
    /// A change to the outbox's settings past these (its bounds: a budget of 1 GiB, 80 percent,
    /// 60 s).
    pub(super) change: fn(&mut OutboxSettings),
}

impl Spec {
    /// `wb/` open, in its own group, 100 records, barriers of 30 s, on the runtime's timer.
    pub(super) fn new() -> Self {
        let wb = "wb/".to_owned();
        Self {
            max_records: 100,
            open: vec![OpenPrefix {
                prefix: wb.clone(),
                order: None,
                claim_segments: None,
            }],
            ordered: vec![Ordered {
                prefix: wb,
                order: None,
            }],
            barrier_wait: OutboxSettings::BARRIER_WAIT,
            sleeper: Arc::new(TokioSleeper),
            change: |_| {},
        }
    }
}

/// The node over `cache`, its outbox in the rig's directory, opened as a start opens it.
fn node(rig: &Rig, cache: &LocalCache) -> Node {
    node_with(rig, cache, 100)
}

/// The same, with at most `max_records` records not yet passed.
fn node_with(rig: &Rig, cache: &LocalCache, max_records: usize) -> Node {
    let spec = Spec {
        max_records,
        ..Spec::new()
    };
    node_on(rig, cache, spec)
}

/// The same, with the settings `change` makes past those of [`Spec::new`].
fn node_set(rig: &Rig, cache: &LocalCache, change: fn(&mut OutboxSettings)) -> Node {
    let spec = Spec {
        change,
        ..Spec::new()
    };
    node_on(rig, cache, spec)
}

/// The node over `cache`, its outbox opened as `spec` says.
pub(super) fn node_on(rig: &Rig, cache: &LocalCache, spec: Spec) -> Node {
    let Spec {
        max_records,
        open,
        ordered,
        barrier_wait,
        sleeper,
        change,
    } = spec;
    let mut settings = OutboxSettings {
        path: rig.dir.path().join("outbox"),
        budget: 1 << 30,
        high_water: 80,
        max_age: Duration::from_secs(60),
        lanes: LaneConfig {
            lanes: NonZeroUsize::MIN.saturating_add(1),
            lane_bytes: 1 << 20,
        },
        copier: CopierConfig {
            copy_parallel: NonZeroUsize::MIN,
            retry_min: Duration::from_millis(1),
            retry_max: Duration::from_millis(1),
            max_records: NonZeroUsize::new(max_records).unwrap(),
        },
        open,
        barrier_wait,
        ordered,
        state_prefix: None,
        report_interval: OutboxSettings::REPORT_INTERVAL,
        report_keys: OutboxSettings::REPORT_KEYS,
        earlier_max: OutboxSettings::EARLIER_MAX,
        peer: PeerSettings::default(),
    };
    change(&mut settings);
    let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
    let upstream: Arc<dyn Backend> = Arc::new(cache.clone());
    let clock = rig.clock.clone();
    let opened = Outbox::open(
        files,
        &settings,
        upstream,
        clock,
        sleeper,
        Manager::unlimited(),
    );
    let outbox = Arc::new(opened.unwrap());
    assert!(cache.attach_outbox(Arc::clone(&outbox)));
    let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, rig.clock.clone());
    config.rate_clock = rig.clock.clone();
    config.cache = Some(cache.clone());
    config.cache_writes = true;
    let server = Server::new(Arc::new(cache.clone()), config.clone());
    let halt = Arc::new(Notify::new());
    let running = tokio::spawn({
        let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
        async move { outbox.run(&halt).await }
    });
    Node {
        server,
        config,
        outbox,
        halt,
        running,
    }
}

/// A rig whose cache writes through, at the test's time.
pub(super) fn rig(name: &str) -> Rig {
    let rig = Rig::writing(name);
    rig.clock.set(NOW);
    rig
}

/// What `server` answers to `request`.
async fn answer_of(server: &Server, request: Request<Full<Bytes>>) -> Reply {
    let response = server.handle(request).await;
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

impl Node {
    async fn answer(&self, request: Request<Full<Bytes>>) -> Reply {
        answer_of(&self.server, request).await
    }

    /// A call on `uri` (the path after the bucket), signed with the full key.
    pub(super) async fn call(
        &self,
        method: &str,
        uri: &str,
        extra: &[(&str, &str)],
        body: &[u8],
    ) -> Reply {
        let uri = format!("/{BUCKET}{uri}");
        self.answer(sign(&self.config, method, &uri, extra, body))
            .await
    }

    /// A call on the whole path `path`, signed with the full key, sent on a task of its own: the
    /// test reads its answer from the handle.
    pub(super) fn later(
        &self,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: &[u8],
    ) -> JoinHandle<Reply> {
        let request = sign(&self.config, method, path, extra, body);
        let server = Arc::clone(&self.server);
        tokio::spawn(async move { answer_of(&server, request).await })
    }

    pub(super) async fn put(&self, key: &str, extra: &[(&str, &str)], body: &[u8]) -> Reply {
        self.call("PUT", &format!("/{key}"), extra, body).await
    }

    pub(super) async fn get(&self, key: &str, extra: &[(&str, &str)]) -> Reply {
        self.call("GET", &format!("/{key}"), extra, b"").await
    }

    /// The keys of a listing of `wb/` with the query `more` besides.
    async fn listed(&self, more: &str) -> Vec<String> {
        let reply = self
            .call("GET", &format!("?list-type=2&prefix=wb%2F{more}"), &[], b"")
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        texts(&reply.body, "Key")
    }

    /// Waits until every record has passed, and its passing is settled.
    pub(super) async fn copied(&self) {
        wait_until("every record passed", || self.outbox.unpassed() == 0).await;
    }

    pub(super) fn counts(&self) -> Counts {
        self.outbox.copier().counts()
    }

    /// Stops the copier as a kill does, its copies in flight cut, and drops the node.
    pub(super) async fn kill(self) {
        self.running.abort();
        let _ = self.running.await;
    }

    /// Stops the copier as a stop does.
    pub(super) async fn stop(self) {
        self.halt.notify_one();
        self.running.await.unwrap();
    }
}

/// `n` bytes of text that differ from one place to the next.
pub(super) fn text(seed: usize, n: usize) -> Vec<u8> {
    (0..n).map(|i| b'a' + ((i + seed) % 26) as u8).collect()
}

fn sha(bytes: &[u8]) -> String {
    format!("\"{}\"", hex::encode(Sha256::digest(bytes)))
}

/// With the upstream holding the copies after two of four, and the third's copy landed upstream
/// before its passing was written, a restart sends the last two again and not the first two: the
/// third is found the same, the fourth is created.
#[tokio::test]
async fn a_restart_copies_what_was_not_copied_and_nothing_twice() {
    let rig = rig("tsbehind-restart");
    let gate = rig.tamper.hold_puts();
    let first = node(&rig, &rig.cache);
    let keys = ["wb/k0", "wb/k1", "wb/k2", "wb/k3"];
    for (i, key) in keys.iter().enumerate() {
        let reply = first.put(key, &[DISK, CREATE], &text(i, 100)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.header("x-tierstore-ack"), "disk");
        assert_eq!(reply.header("etag"), sha(&text(i, 100)));
    }
    gate.add_permits(2);
    wait_until("two records passed", || first.outbox.floor() == 3).await;
    rig.put("wb/k2", &text(2, 100)).await;
    first.kill().await;
    let sent: Vec<u64> = keys.iter().map(|key| rig.calls_on(Op::Put, key)).collect();

    let cache = rig.reopen();
    let second = node(&rig, &cache);
    assert_eq!(second.outbox.unpassed(), 2);
    gate.add_permits(10);
    second.copied().await;
    let counts = second.counts();
    assert_eq!((counts.created, counts.same), (1, 1), "{counts:?}");
    for (i, key) in keys.iter().enumerate() {
        let more = rig.calls_on(Op::Put, key) - sent[i];
        assert_eq!(more, u64::from(i >= 2), "{key}");
        let held = rig.tamper.memory.get(key, None).await.unwrap();
        assert_eq!(held, text(i, 100), "{key}");
    }
    second.stop().await;
}

/// After `page` and `disk` puts and a kill with no sync, a restart serves every one of them from
/// its lane, and then copies each once.
#[tokio::test]
async fn a_kill_of_the_node_loses_no_page_or_disk_write_and_copies_each_once() {
    let rig = rig("tsbehind-kill");
    let gate = rig.tamper.hold_puts();
    let first = node(&rig, &rig.cache);
    let keys = ["wb/p0", "wb/p1", "wb/p2", "wb/d0", "wb/d1", "wb/d2"];
    for (i, key) in keys.iter().enumerate() {
        let level = if i < 3 { PAGE } else { DISK };
        let reply = first.put(key, &[level, CREATE], &text(i, 50)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }
    first.kill().await;

    let cache = rig.reopen();
    let second = node(&rig, &cache);
    for (i, key) in keys.iter().enumerate() {
        let reply = second.get(key, &[]).await;
        assert_eq!(reply.status, StatusCode::OK, "{key}");
        assert_eq!(reply.body.as_bytes(), text(i, 50), "{key}");
        let level = if i < 3 { "page" } else { "disk" };
        assert_eq!(reply.header("x-tierstore-ack"), level, "{key}");
    }
    gate.add_permits(10);
    second.copied().await;
    assert_eq!(second.counts().created, 6);
    for (i, key) in keys.iter().enumerate() {
        let held = rig.tamper.memory.get(key, None).await.unwrap();
        assert_eq!(held, text(i, 50), "{key}");
    }
    second.stop().await;
}

/// A create-only put of a key whose live record has not passed is answered 412 from the index,
/// and nothing of it is written.
#[tokio::test]
async fn a_create_only_put_of_a_live_indexed_key_is_412() {
    let rig = rig("tsbehind-create");
    let _gate = rig.tamper.hold_puts();
    let node = node(&rig, &rig.cache);
    let reply = node.put("wb/c", &[DISK, CREATE], b"first").await;
    assert_eq!(reply.status, StatusCode::OK);
    let again = node.put("wb/c", &[DISK, CREATE], b"second").await;
    assert_eq!(
        again.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        again.body
    );
    assert_eq!(node.outbox.unpassed(), 1);
    assert_eq!(node.get("wb/c", &[]).await.body, "first");
    node.stop().await;
}

/// A delete behind is answered 204 at once; with its upstream delete held, the key reads as
/// absent on the node though the upstream still holds it, and after the delete lands as well.
#[tokio::test]
async fn a_deleted_key_is_not_served_from_the_upstream_before_its_delete_lands() {
    let rig = rig("tsbehind-delete");
    rig.put("wb/d", b"old").await;
    let gate = rig.tamper.hold_deletes();
    let node = node(&rig, &rig.cache);
    let reply = node.call("DELETE", "/wb/d", &[DISK], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(reply.header("x-tierstore-ack"), "disk");
    assert_eq!(node.get("wb/d", &[]).await.status, StatusCode::NOT_FOUND);
    let head = node.call("HEAD", "/wb/d", &[], b"").await;
    assert_eq!(head.status, StatusCode::NOT_FOUND);
    assert!(rig.tamper.memory.head("wb/d").await.is_ok());
    gate.add_permits(1);
    node.copied().await;
    assert!(rig.tamper.memory.head("wb/d").await.is_err());
    assert_eq!(node.get("wb/d", &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(node.counts().deleted, 1);
    node.stop().await;
}

/// A listing on the node merges the records not yet copied into the upstream's keys, in key
/// order, and leaves out a key deleted behind; across pages too.
#[tokio::test]
async fn a_listing_on_the_writing_node_shows_its_own_writes() {
    let rig = rig("tsbehind-list");
    for key in ["wb/a", "wb/c", "wb/e", "wb/f", "wb/g", "other/x"] {
        rig.put(key, b"up").await;
    }
    let _puts = rig.tamper.hold_puts();
    let _deletes = rig.tamper.hold_deletes();
    let node = node(&rig, &rig.cache);
    for key in ["wb/b", "wb/d"] {
        let reply = node.put(key, &[PAGE, CREATE], b"behind").await;
        assert_eq!(reply.status, StatusCode::OK);
    }
    let reply = node.call("DELETE", "/wb/c", &[PAGE], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let all = ["wb/a", "wb/b", "wb/d", "wb/e", "wb/f", "wb/g"];
    assert_eq!(node.listed("").await, all);
    assert_eq!(node.listed("&max-keys=1").await, ["wb/a"]);
    assert_eq!(node.listed("&max-keys=2").await, ["wb/a", "wb/b"]);
    let rest = node.listed("&max-keys=2&start-after=wb%2Fb").await;
    assert_eq!(rest, ["wb/d", "wb/e"]);
    assert_eq!(
        node.listed("&max-keys=1&start-after=wb%2Fb").await,
        ["wb/d"]
    );
    // A page of the upstream's that the outbox takes nothing from fills the listing by itself.
    let upstream_only = node.listed("&max-keys=1&start-after=wb%2Fd").await;
    assert_eq!(upstream_only, ["wb/e"]);
    // Past the last key, the upstream's page is empty and so is the listing.
    assert!(node.listed("&start-after=wb%2Fz").await.is_empty());
    node.stop().await;
}

/// A record is read from its lane: whole, by a range across its chunks, or its headers alone,
/// with its SHA-256 as the tag that its conditions are judged against.
#[tokio::test]
async fn a_record_is_read_from_its_lane_whole_by_range_and_under_conditions() {
    let rig = rig("tsbehind-read");
    let _gate = rig.tamper.hold_puts();
    let node = node(&rig, &rig.cache);
    let body = text(3, (1 << 20) * 2 + 100);
    let reply = node.put("wb/r", &[PAGE, CREATE], &body).await;
    assert_eq!(reply.status, StatusCode::OK);
    let tag = sha(&body);

    let whole = node.get("wb/r", &[]).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(whole.body.as_bytes(), body);
    assert_eq!(whole.header("etag"), tag.as_str());
    assert_eq!(whole.header("x-tierstore-ack"), "page");

    let (first, last) = ((1 << 20) - 5, (1 << 20) + 10);
    let range = format!("bytes={first}-{last}");
    let part = node.get("wb/r", &[("range", &range)]).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body.as_bytes(), &body[first..=last]);
    let total = format!("bytes {first}-{last}/{}", body.len());
    assert_eq!(part.header("content-range"), total.as_str());

    let head = node.call("HEAD", "/wb/r", &[], b"").await;
    assert_eq!(head.status, StatusCode::OK);
    let len = body.len().to_string();
    assert_eq!(head.header("content-length"), len.as_str());
    assert_eq!(head.header("etag"), tag.as_str());

    let same = node.get("wb/r", &[("if-none-match", &tag)]).await;
    assert_eq!(same.status, StatusCode::NOT_MODIFIED);
    let other = node.get("wb/r", &[("if-match", "\"other\"")]).await;
    assert_eq!(other.status, StatusCode::PRECONDITION_FAILED);
    let past = node.get("wb/r", &[("range", "bytes=99999999-")]).await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
    node.stop().await;
}

/// A write through of a key with a record not yet passed would go around it upstream: a plain
/// put and a delete at no level are barriers, which wait until the records of their group before
/// them pass and then land; a copy from the key and the completion of an upload of it are 503
/// until the record passes.
#[tokio::test]
async fn a_write_through_of_a_key_with_a_record_not_yet_passed_waits_or_is_503() {
    let rig = rig("tsbehind-overtake");
    let gate = rig.tamper.hold_puts();
    let node = node(&rig, &rig.cache);
    for key in ["wb/o", "wb/d"] {
        let reply = node.put(key, &[DISK, CREATE], b"behind").await;
        assert_eq!(reply.status, StatusCode::OK);
    }
    let plain = node.later("PUT", &format!("/{BUCKET}/wb/o"), &[], b"through");
    let delete = node.later("DELETE", &format!("/{BUCKET}/wb/d"), &[], b"");
    wait_until("two barriers wait", || node.outbox.barriers() == 2).await;
    assert!(rig.tamper.memory.head("wb/o").await.is_err());
    let source = format!("/{BUCKET}/wb/o");
    let copy = node
        .put("other/copy", &[("x-amz-copy-source", &source)], b"")
        .await;
    assert_eq!(copy.status, StatusCode::SERVICE_UNAVAILABLE);
    let complete = node.call("POST", "/wb/o?uploadId=u1", &[], b"").await;
    assert_eq!(complete.status, StatusCode::SERVICE_UNAVAILABLE);
    rig.put("other/plain", b"plain").await;
    let plain_source = format!("/{BUCKET}/other/plain");
    let free = node
        .put("other/copy", &[("x-amz-copy-source", &plain_source)], b"")
        .await;
    assert_eq!(free.status, StatusCode::OK, "{}", free.body);
    let bad = node
        .put("other/bad", &[("x-amz-copy-source", "no-bucket-here")], b"")
        .await;
    assert!(bad.status.is_client_error(), "{} {}", bad.status, bad.body);
    gate.add_permits(2);
    let plain = plain.await.unwrap();
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);
    assert_eq!(plain.header("x-tierstore-ack"), "");
    let delete = delete.await.unwrap();
    assert_eq!(delete.status, StatusCode::NO_CONTENT, "{}", delete.body);
    node.copied().await;
    assert_eq!(
        rig.tamper.memory.get("wb/o", None).await.unwrap(),
        "through"
    );
    assert!(rig.tamper.memory.head("wb/d").await.is_err());
    assert_eq!(node.counts().created, 2);
    let later = node.put("wb/o", &[], b"again").await;
    assert_eq!(later.status, StatusCode::OK, "{}", later.body);
    assert_eq!(later.header("x-tierstore-ack"), "");
    node.stop().await;
}

/// Past `max_records`, a write behind of a key with a record not yet passed is 503, one of another
/// key goes through and is answered at the upstream's level; and DeleteObjects deletes through a
/// key under no policy level, which has no record, and answers SlowDown for a key whose policy
/// sets `disk` and that has a record the outbox cannot take another behind.
#[tokio::test]
async fn past_the_bound_a_write_goes_through_or_is_503_by_its_key() {
    let rig = Rig::with("tsbehind-bound", |config| {
        config.write_through = true;
        config.acks = vec![("wb/".to_owned(), Some(AckLevel::Disk))];
    });
    rig.clock.set(NOW);
    rig.put("other/x", b"up").await;
    let _gate = rig.tamper.hold_puts();
    let node = node_with(&rig, &rig.cache, 1);
    let reply = node.put("wb/a", &[DISK, CREATE], b"first").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk");
    let again = node.put("wb/a", &[DISK], b"second").await;
    assert_eq!(
        again.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        again.body
    );
    assert_eq!(again.code(), "SlowDown");
    let other = node.put("wb/b", &[DISK], b"through").await;
    assert_eq!(other.status, StatusCode::OK, "{}", other.body);
    assert_eq!(other.header("x-tierstore-ack"), "hot");
    assert_eq!(
        rig.tamper.memory.get("wb/b", None).await.unwrap(),
        "through"
    );
    let doc =
        "<Delete><Object><Key>wb/a</Key></Object><Object><Key>other/x</Key></Object></Delete>";
    let md5 = checksum("content-md5", doc.as_bytes());
    let deleted = node
        .call("POST", "?delete", &[("content-md5", &md5)], doc.as_bytes())
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(
        texts(&deleted.body, "Code"),
        ["SlowDown"],
        "{}",
        deleted.body
    );
    assert!(rig.tamper.memory.head("other/x").await.is_err());
    assert_eq!(node.outbox.unpassed(), 1);
    node.stop().await;
}

/// A put behind whose body its Content-MD5 refuses is answered BadDigest and leaves no record:
/// its slot is free for the next write of the key, and a create-only put of the key is taken.
/// Both are create-only, so the copier's put waits at the gate.
#[tokio::test]
async fn a_put_behind_whose_body_is_refused_leaves_no_record() {
    let rig = rig("tsbehind-refused");
    let _gate = rig.tamper.hold_puts();
    let node = node_with(&rig, &rig.cache, 1);
    let wrong = checksum("content-md5", b"another body");
    let refused = node
        .put(
            "wb/m",
            &[DISK, CREATE, ("content-md5", &wrong)],
            b"the body",
        )
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(refused.code(), "BadDigest");
    assert_eq!(node.outbox.unpassed(), 0);
    assert_eq!(node.get("wb/m", &[]).await.status, StatusCode::NOT_FOUND);
    let reply = node.put("wb/m", &[DISK, CREATE], b"the body").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk", "{}", reply.body);
    assert_eq!(node.outbox.unpassed(), 1);
    node.stop().await;
}

/// DeleteObjects deletes behind each key whose policy sets `disk`: each is deleted, and reads as
/// absent while the upstream still holds it.
#[tokio::test]
async fn delete_objects_deletes_behind_each_key_of_a_write_behind_policy() {
    let rig = Rig::with("tsbehind-deletes", |config| {
        config.write_through = true;
        config.acks = vec![("wb/".to_owned(), Some(AckLevel::Disk))];
    });
    rig.clock.set(NOW);
    for key in ["wb/x", "wb/y"] {
        rig.put(key, b"up").await;
    }
    let _gate = rig.tamper.hold_deletes();
    let node = node(&rig, &rig.cache);
    let doc = "<Delete><Object><Key>wb/x</Key></Object><Object><Key>wb/y</Key></Object></Delete>";
    let md5 = checksum("content-md5", doc.as_bytes());
    let reply = node
        .call("POST", "?delete", &[("content-md5", &md5)], doc.as_bytes())
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(texts(&reply.body, "Key"), ["wb/x", "wb/y"]);
    assert!(texts(&reply.body, "Code").is_empty(), "{}", reply.body);
    for key in ["wb/x", "wb/y"] {
        assert_eq!(node.get(key, &[]).await.status, StatusCode::NOT_FOUND);
        assert!(rig.tamper.memory.head(key).await.is_ok());
    }
    assert_eq!(node.outbox.unpassed(), 2);
    node.stop().await;
}

/// A put that asks for no level, on a node with an outbox, is today's put: answered once the
/// upstream has it, with no level named, and no outbox directory is made.
#[tokio::test]
async fn a_put_with_no_level_on_a_node_with_an_outbox_is_todays_put() {
    let rig = rig("tsbehind-none");
    let node = node(&rig, &rig.cache);
    let reply = node.put("wb/n", &[], b"through").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.header("x-tierstore-ack"), "");
    assert!(rig.tamper.memory.head("wb/n").await.is_ok());
    assert!(!rig.dir.path().join("outbox").exists());
    let other = node.put("other/n", &[DISK], b"through").await;
    assert_eq!(other.header("x-tierstore-ack"), "hot");
    assert!(!rig.dir.path().join("outbox").exists());
    node.stop().await;
}

/// A bound of the outbox a test reaches: its name, the reason a write past it is counted for, and
/// the settings that make the first record reach it.
struct Bound {
    name: &'static str,
    reason: Through,
    set: fn(&mut OutboxSettings),
}

/// Past each bound of the outbox, a write behind of a key with no record not yet passed goes
/// through: answered at the upstream's level (`hot`), the upstream holding it, counted by the
/// bound's reason, and not a barrier: it is answered while the records before it wait for their
/// copies. The bounds: the lane files past `high_water` percent of the budget (`bytes`), the
/// records at `max_records` (`records`), the oldest record older than `max_age` (`age`).
#[tokio::test]
async fn a_write_behind_put_past_each_bound_is_written_through() {
    let first = text(0, 2000);
    let bounds = [
        Bound {
            name: "bytes",
            reason: Through::Bytes,
            set: |settings| (settings.budget, settings.high_water) = (100_000, 1),
        },
        Bound {
            name: "records",
            reason: Through::Records,
            set: |settings| settings.copier.max_records = NonZeroUsize::MIN,
        },
        Bound {
            name: "age",
            reason: Through::Age,
            set: |_| {},
        },
    ];
    for Bound { name, reason, set } in bounds {
        let rig = rig(&format!("tsbehind-past-{name}"));
        let _gate = rig.tamper.hold_puts();
        let node = node_set(&rig, &rig.cache, set);
        let reply = node.put("wb/a", &[DISK, CREATE], &first).await;
        assert_eq!(
            reply.header("x-tierstore-ack"),
            "disk",
            "{name}: {}",
            reply.body
        );
        if reason == Through::Age {
            rig.clock.advance(61_000);
        }
        let unpassed = node.outbox.unpassed();
        let through = node.put("wb/c", &[DISK], b"through").await;
        assert_eq!(through.status, StatusCode::OK, "{name}: {}", through.body);
        assert_eq!(through.header("x-tierstore-ack"), "hot", "{name}");
        assert_eq!(
            rig.tamper.memory.get("wb/c", None).await.unwrap(),
            "through"
        );
        assert_eq!(node.outbox.unpassed(), unpassed, "{name}: not a barrier");
        assert!(!node.outbox.has_record("wb/c"), "{name}");
        for other in [Through::Bytes, Through::Records, Through::Age] {
            let counted = node.outbox.written_through(other);
            assert_eq!(counted, u64::from(other == reason), "{name}: {other:?}");
        }
        node.kill().await;
    }
}

/// Past a bound, a write of a key with a record not yet passed does not go through around it: it
/// is written behind as asked while the outbox has room below its budget, and the upstream ends
/// with the later bytes once the copies land, while a write of another key goes through.
#[tokio::test]
async fn a_put_past_a_bound_does_not_overtake_its_own_key() {
    let rig = rig("tsbehind-overtake");
    let gate = rig.tamper.hold_puts();
    let node = node_set(&rig, &rig.cache, |settings| {
        (settings.budget, settings.high_water) = (100_000, 1);
    });
    let reply = node.put("wb/a", &[DISK, CREATE], &text(0, 2000)).await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk", "{}", reply.body);
    let again = node.put("wb/a", &[DISK], b"second").await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.header("x-tierstore-ack"), "disk");
    let other = node.put("wb/b", &[DISK], b"other").await;
    assert_eq!(other.header("x-tierstore-ack"), "hot");
    assert_eq!(node.outbox.written_through(Through::Bytes), 1);
    assert_eq!(node.outbox.unpassed(), 2);
    gate.add_permits(1);
    node.copied().await;
    assert_eq!(rig.tamper.memory.get("wb/a", None).await.unwrap(), "second");
    node.stop().await;
}

/// At the budget (here `max_records`), while the upstream refuses the copies, a write behind of
/// a key with no record is `503 SlowDown` with `Retry-After`, naming the limit; nothing of it is
/// stored, in the outbox or upstream. Once the upstream takes the copies again, the next write
/// goes through.
#[tokio::test]
async fn a_put_at_the_budget_with_the_upstream_down_is_503() {
    let rig = rig("tsbehind-down");
    let node = node_with(&rig, &rig.cache, 1);
    rig.upstream.set_down(true);
    let reply = node.put("wb/a", &[DISK], b"first").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk", "{}", reply.body);
    wait_until("the upstream refuses", || node.outbox.copier().refusing()).await;
    let refused = node.put("wb/b", &[DISK], b"refused").await;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.body
    );
    assert_eq!(refused.code(), "SlowDown");
    assert_eq!(refused.header("retry-after"), "1");
    assert_eq!(
        texts(&refused.body, "Message"),
        [
            "the outbox is full and the upstream refuses its copies: outbox_records: budget 1, \
             held 1 (1 in use), needed 1: every item that holds it is in use"
        ],
        "{}",
        refused.body
    );
    assert!(!node.outbox.has_record("wb/b"));
    assert!(rig.tamper.memory.get("wb/b", None).await.is_err());
    assert_eq!(node.outbox.written_through(Through::Records), 0);
    rig.upstream.set_down(false);
    // The copier times its retries by the rig's clock, which only the test moves: past the
    // retry of the refused copy (1 ms), its record is copied again.
    rig.clock.advance(1);
    node.copied().await;
    wait_until("the upstream takes", || !node.outbox.copier().refusing()).await;
    let through = node.put("wb/b", &[DISK], b"through").await;
    assert_eq!(through.status, StatusCode::OK, "{}", through.body);
    assert_eq!(through.header("x-tierstore-ack"), "disk");
    node.stop().await;
}
