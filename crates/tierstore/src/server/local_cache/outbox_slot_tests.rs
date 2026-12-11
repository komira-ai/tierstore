//! The outbox and the cache lock (`docs/design/ack-levels.md` 6.5; slice 6 of section 16): two
//! processes over one cache directory, the keys under `wb/` open to write-behind in their settings,
//! over an upstream that holds the copies on the test's word. Only the process that holds the lock
//! writes those keys; a hand-over passes the lock only once its copies in flight have answered and
//! its lane files are synced, and the process that takes it serves and copies what was left.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, StatusCode};
use tierstore_limits::Manager;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::testing::{Rig, wait_until};
use super::{CacheConfig, LocalCache, Mode, Tick};
use crate::outbox_copier::CopierConfig;
use crate::server::auth::sign;
use crate::server::lock::Received;
use crate::server::ops::ack::AckLevel;
use crate::server::ops::behind::not_owner;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::lanes::LaneConfig;
use crate::server::outbox::node::{OpenPrefix, Outbox, OutboxSettings};
use crate::server::testing::{BUCKET, KEY_ID, NOW, Reply, SECRET, checksum};
use crate::server::{Server, ServerConfig};
use crate::{Backend, Op, TokioSleeper};

const PAGE: (&str, &str) = ("x-tierstore-ack", "page");
const HOT: (&str, &str) = ("x-tierstore-ack", "hot");
const CREATE: (&str, &str) = ("if-none-match", "*");

/// The settings of an outbox beside the cache directory of `config`, `wb/` open, one copy at a
/// time.
fn with_outbox(config: &mut CacheConfig) {
    config.write_through = true;
    let path = config.path.parent().unwrap().join("outbox");
    config.outbox = Some(OutboxSettings {
        path,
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
            max_records: NonZeroUsize::MIN.saturating_add(99),
        },
        open: vec![OpenPrefix {
            prefix: "wb/".to_owned(),
            order: None,
        }],
        barrier_wait: OutboxSettings::BARRIER_WAIT,
        ordered: Vec::new(),
        state_prefix: None,
        report_interval: OutboxSettings::REPORT_INTERVAL,
        report_keys: OutboxSettings::REPORT_KEYS,
    });
}

/// A rig whose cache settings have that outbox, at the test's time.
fn rig(name: &str) -> Rig {
    let rig = Rig::with(name, with_outbox);
    rig.clock.set(NOW);
    rig
}

/// The S3 front of one process over `cache`, and the loop of its outbox.
struct Front {
    server: Arc<Server>,
    config: ServerConfig,
    cache: LocalCache,
    halt: Arc<Notify>,
    running: JoinHandle<()>,
}

impl Front {
    /// The front over `cache`, with its outbox opened as a start opens it, and its loop running.
    async fn of(rig: &Rig, cache: &LocalCache) -> Self {
        cache.open_outbox(Manager::unlimited()).await.unwrap();
        let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, rig.clock.clone());
        config.rate_clock = rig.clock.clone();
        config.cache = Some(cache.clone());
        config.cache_writes = true;
        let server = Server::new(Arc::new(cache.clone()), config.clone());
        let halt = Arc::new(Notify::new());
        let running = tokio::spawn({
            let (cache, halt) = (cache.clone(), Arc::clone(&halt));
            async move { cache.run_outbox(&halt, &Manager::unlimited()).await }
        });
        Self {
            server,
            config,
            cache: cache.clone(),
            halt,
            running,
        }
    }

    /// A call on `uri` (the path after the bucket), signed with the full key.
    async fn call(&self, method: &str, uri: &str, extra: &[(&str, &str)], body: &[u8]) -> Reply {
        self.call_on(method, &format!("/{BUCKET}{uri}"), extra, body)
            .await
    }

    /// A flush of every record, waiting at most a millisecond.
    async fn flush(&self) -> Reply {
        let body = br#"{"deadline_ms":1}"#;
        self.call_on("POST", "/_tierstore/v1/flush", &[], body)
            .await
    }

    /// A call on the path `uri`, signed with the full key.
    async fn call_on(&self, method: &str, uri: &str, extra: &[(&str, &str)], body: &[u8]) -> Reply {
        let request: Request<Full<Bytes>> = sign(&self.config, method, uri, extra, body);
        let response = self.server.handle(request).await;
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn put(&self, key: &str, extra: &[(&str, &str)], body: &[u8]) -> Reply {
        self.call("PUT", &format!("/{key}"), extra, body).await
    }

    async fn get(&self, key: &str) -> Reply {
        self.call("GET", &format!("/{key}"), &[], b"").await
    }

    /// The records of its outbox not yet passed; none without an outbox.
    fn unpassed(&self) -> usize {
        self.cache.outbox().map_or(0, |outbox| outbox.unpassed())
    }

    /// Halts the loop of its outbox and waits for its end.
    async fn stop(self) {
        self.halt.notify_one();
        self.running.await.unwrap();
    }
}

/// Asserts the answer is `503 SlowDown` with the store's text for it: the client is told to
/// retry, and the reason (the key is under an open prefix this process does not write) is for the
/// log alone, as for every `SlowDown`.
fn refused(reply: &Reply, what: &str) {
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{what}: {}",
        reply.body
    );
    assert!(
        reply.body.contains("<Code>SlowDown</Code>"),
        "{what}: {}",
        reply.body
    );
    let text = "<Message>The key is being changed by another request; retry.</Message>";
    assert!(reply.body.contains(text), "{what}: {}", reply.body);
}

/// A process that waits read-only for the cache lock opens no outbox and writes no key under the
/// open prefix: a `page` or `disk` put, a delete behind, a put at `hot` or with no level, a copy to
/// such a key and a DeleteObjects of one are `503 SlowDown`, and nothing reaches the upstream or
/// the outbox directory. A key under no open prefix is written through as before, and a read
/// under the prefix goes to the upstream. Once the process takes the lock and opens the outbox,
/// the same put goes behind. Catches a process that writes behind into an outbox another process
/// orders, or writes through around a record that process holds.
#[tokio::test]
async fn a_write_behind_put_without_the_cache_lock_is_503() {
    let rig = rig("tsoutbox-read-only");
    rig.put("wb/up", b"upstream").await;
    let holder = rig.locked();
    let reader = rig.locked();
    assert_eq!(reader.mode(), Mode::ReadOnly);
    let front = Front::of(&rig, &reader).await;
    assert!(
        reader.outbox().is_none(),
        "a read-only cache opens no outbox"
    );
    // A process halted while it waits for the lock ends its outbox's loop with nothing opened.
    let waiter = rig.locked();
    Front::of(&rig, &waiter).await.stop().await;
    assert!(waiter.outbox().is_none());
    let puts = rig.calls(Op::Put);
    let deletes = rig.calls(Op::Delete);

    refused(&front.put("wb/k", &[PAGE, CREATE], b"behind").await, "page");
    let disk = [("x-tierstore-ack", "disk")];
    refused(&front.put("wb/k", &disk, b"behind").await, "disk");
    refused(&front.put("wb/k", &[HOT], b"through").await, "hot");
    refused(&front.put("wb/k", &[], b"through").await, "no level");
    let deleted = front.call("DELETE", "/wb/up", &[PAGE], b"").await;
    refused(&deleted, "a delete behind");
    let source = format!("/{BUCKET}/other/src");
    let copy = [("x-amz-copy-source", source.as_str())];
    refused(&front.put("wb/copy", &copy, b"").await, "a copy to it");
    let doc = "<Delete><Object><Key>wb/up</Key></Object></Delete>";
    let sum = checksum("content-md5", doc.as_bytes());
    let md5 = [("content-md5", sum.as_str())];
    let many = front.call("POST", "?delete", &md5, doc.as_bytes()).await;
    assert_eq!(many.status, StatusCode::OK, "{}", many.body);
    assert!(many.body.contains("<Code>SlowDown</Code>"), "{}", many.body);
    assert_eq!(rig.calls(Op::Put), puts, "no put reached the upstream");
    assert_eq!(
        rig.calls(Op::Delete),
        deletes,
        "no delete reached the upstream"
    );
    assert!(rig.tamper.memory.head("wb/k").await.is_err());
    let outbox_dir = rig.config.outbox.as_ref().unwrap().path.clone();
    assert!(!outbox_dir.exists(), "nothing was written behind");

    let other = front.put("other/k", &[PAGE], b"through").await;
    assert_eq!(other.status, StatusCode::OK, "{}", other.body);
    assert_eq!(other.header("x-tierstore-ack"), "hot");
    assert_eq!(
        rig.tamper.memory.get("other/k", None).await.unwrap(),
        b"through"[..]
    );
    let read = front.get("wb/up").await;
    assert_eq!(
        (read.status, read.body.as_str()),
        (StatusCode::OK, "upstream")
    );

    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    wait_until("the outbox is opened", || reader.owned_outbox().is_some()).await;
    let behind = front.put("wb/k", &[PAGE, CREATE], b"behind").await;
    assert_eq!(behind.status, StatusCode::OK, "{}", behind.body);
    assert_eq!(behind.header("x-tierstore-ack"), "page");
    front.stop().await;
}

/// A hand-over of the cache lock with `page` records not yet copied, one of them in flight: at
/// `ready` the old process takes no write behind, and its `written` (the end of its writes) waits
/// for the copy in flight to answer and starts no other; the process that takes the lock then
/// opens the outbox, serves every `page` record from its lane, and copies each that was not
/// copied, once. Catches a hand-over that passes the lock while a copy is in flight (two
/// processes copying one outbox), loses a `page` record, or copies one twice.
#[tokio::test]
async fn a_hand_over_loses_no_page_write_and_waits_for_copies_in_flight() {
    let rig = rig("tsoutbox-hand-over");
    let gate = rig.tamper.hold_puts();
    let old = rig.locked();
    let new = rig.locked();
    assert_eq!((old.mode(), new.mode()), (Mode::ReadWrite, Mode::ReadOnly));
    let old_front = Front::of(&rig, &old).await;
    let new_front = Front::of(&rig, &new).await;
    let keys = ["wb/p0", "wb/p1", "wb/p2", "wb/p3"];
    for (i, key) in keys.iter().enumerate() {
        let reply = old_front
            .put(key, &[PAGE, CREATE], &[b'a' + i as u8; 10])
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.header("x-tierstore-ack"), "page");
    }
    wait_until("one copy is held", || rig.tamper.at_puts() == 1).await;
    refused(
        &new_front.put("wb/n", &[PAGE], b"new").await,
        "before the hand-over",
    );

    let (path, fd) = old.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    old.hand_writes();
    refused(
        &old_front.put("wb/q", &[PAGE], b"late").await,
        "after ready",
    );
    let ending = tokio::spawn({
        let old = old.clone();
        async move { old.writes_ended().await }
    });
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert!(!ending.is_finished(), "a copy is in flight");
    gate.add_permits(1);
    ending.await.unwrap();
    assert_eq!(rig.tamper.at_puts(), 0, "no other copy started");
    assert_eq!(old_front.unpassed(), 3);
    old_front.running.await.unwrap();

    assert_eq!(new.take_handed(received).unwrap(), Tick::Took);
    wait_until("the outbox is opened", || new.owned_outbox().is_some()).await;
    assert_eq!(new_front.unpassed(), 3, "the copied record is not replayed");
    for (i, key) in keys.iter().enumerate() {
        let reply = new_front.get(key).await;
        assert_eq!(reply.status, StatusCode::OK, "{key}");
        assert_eq!(reply.body.as_bytes(), [b'a' + i as u8; 10], "{key}");
    }
    gate.add_permits(10);
    wait_until("every record passed", || new_front.unpassed() == 0).await;
    for (i, key) in keys.iter().enumerate() {
        let held = rig.tamper.memory.get(key, None).await.unwrap();
        assert_eq!(held.as_ref(), [b'a' + i as u8; 10], "{key}");
        assert_eq!(rig.calls_on(Op::Put, key), 1, "{key} is copied once");
    }
    let behind = new_front.put("wb/n", &[PAGE], b"new").await;
    assert_eq!(behind.status, StatusCode::OK, "{}", behind.body);
    new_front.stop().await;
}

/// A cache that loses its lock (its lock file replaced) stops its outbox for the rest of the
/// process: it takes no write behind, writes no key under the open prefix, and starts no copy;
/// the copy in flight answers, and nothing of its passing is written to a directory another
/// process may hold now: the records stay for the process that takes the lock. A flush there is
/// answered as where the outbox is not open, and waits for none of the records it no longer
/// orders. Catches two processes copying one outbox after a lost lock, and a flush or barrier
/// that waits on records no copier of the process will pass.
#[tokio::test]
async fn a_cache_that_loses_its_lock_stops_its_outbox() {
    let rig = rig("tsoutbox-lost");
    let gate = rig.tamper.hold_puts();
    let cache = rig.locked();
    let front = Front::of(&rig, &cache).await;
    for key in ["wb/a", "wb/b"] {
        let reply = front.put(key, &[PAGE, CREATE], b"behind").await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }
    wait_until("one copy is held", || rig.tamper.at_puts() == 1).await;
    let lock = rig.config.path.join(".lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::write(&lock, b"").unwrap();
    assert_eq!(cache.tick().unwrap(), Tick::Lost);
    wait_until("the outbox is stopped", || {
        cache.outbox().is_some_and(|outbox| !outbox.takes_writes())
    })
    .await;
    let floor = cache.outbox().unwrap().floor();
    refused(&front.put("wb/c", &[PAGE], b"late").await, "after the loss");
    // A flush waits for no record the process no longer orders.
    let flushed = front.flush().await;
    assert_eq!(
        flushed.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        flushed.body
    );
    let text = "This tierstore does not hold the lock of its cache directory now, so its outbox \
                is not open; retry after a moment.";
    assert!(flushed.body.contains(text), "{}", flushed.body);
    gate.add_permits(10);
    front.running.await.unwrap();
    assert_eq!(
        rig.calls_on(Op::Put, "wb/a"),
        1,
        "the copy in flight answered"
    );
    assert_eq!(rig.calls_on(Op::Put, "wb/b"), 0, "no copy started");
    let outbox = cache.outbox().unwrap();
    assert_eq!(outbox.unpassed(), 2, "nothing is settled");
    assert_eq!(outbox.floor(), floor, "no floor is written");
}

/// An outbox whose directory cannot be read (its path is a file) fails the open at start, and
/// the loop of a cache that holds the lock says so and ends: no outbox is attached, and every
/// write under the open prefix is `503 SlowDown` rather than written through around records the
/// outbox may hold. Catches a node that writes through under an open prefix when its outbox
/// failed to open.
#[tokio::test]
async fn an_outbox_that_does_not_open_leaves_its_prefixes_unwritten() {
    let rig = rig("tsoutbox-unopened");
    let path = rig.config.outbox.as_ref().unwrap().path.clone();
    std::fs::write(&path, b"not a directory").unwrap();
    let cache = rig.locked();
    assert_eq!(cache.mode(), Mode::ReadWrite);
    assert!(cache.open_outbox(Manager::unlimited()).await.is_err());
    let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, rig.clock.clone());
    config.rate_clock = rig.clock.clone();
    config.cache = Some(cache.clone());
    config.cache_writes = true;
    let mut front = Front {
        server: Server::new(Arc::new(cache.clone()), config.clone()),
        config,
        cache: cache.clone(),
        halt: Arc::new(Notify::new()),
        running: tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .run_outbox(&Notify::new(), &Manager::unlimited())
                    .await
            }
        }),
    };
    (&mut front.running).await.unwrap();
    assert!(cache.outbox().is_none());
    refused(&front.put("wb/k", &[PAGE], b"behind").await, "page");
    refused(&front.put("wb/k", &[HOT], b"through").await, "hot");
    let other = front.put("other/k", &[], b"through").await;
    assert_eq!(other.status, StatusCode::OK, "{}", other.body);
}

/// An outbox whose open ends after the cache handed its lock over, or while it does not hold it,
/// is not attached: the attach is judged under the cache's standing, so an outbox is either
/// attached before the hand-over's `ready` (which stops it) or not at all. A cache that holds the
/// lock (here one that takes none) attaches one outbox only. Catches a late open that runs a
/// copier, and writes a floor, in a directory the next process holds.
#[tokio::test]
async fn an_outbox_opened_after_its_cache_let_the_lock_go_is_not_attached() {
    let rig = rig("tsoutbox-late");
    let settings = rig.config.outbox.clone().unwrap();
    let open = |cache: &LocalCache| {
        let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
        let upstream: Arc<dyn Backend> = Arc::new(cache.clone());
        let clock = rig.clock.clone();
        let sleeper = Arc::new(TokioSleeper);
        let opened = Outbox::open(
            files,
            &settings,
            upstream,
            clock,
            sleeper,
            Manager::unlimited(),
        );
        Arc::new(opened.unwrap())
    };
    let handed = rig.locked();
    handed.hand_writes();
    assert!(!handed.attach_outbox(open(&handed)));
    assert!(handed.outbox().is_none());

    let waiting = rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    assert!(!waiting.attach_outbox(open(&waiting)));
    let lockless = rig.reopen();
    let first = open(&lockless);
    assert!(lockless.attach_outbox(Arc::clone(&first)));
    assert!(!lockless.attach_outbox(open(&lockless)), "one outbox only");
    assert!(Arc::ptr_eq(lockless.outbox().unwrap(), &first));
}

/// A write that finds the outbox stopped while the cache still says it holds the lock (the moment
/// of a hand-over's `ready` between the stop of the outbox and the change of the mode) is refused
/// the same, by the outbox itself: a put behind, a delete behind and a DeleteObjects are
/// `503 SlowDown`, and nothing reaches the upstream. Catches a write that slips into an outbox
/// whose hand-over has begun.
#[tokio::test]
async fn a_write_into_a_stopped_outbox_is_503() {
    let rig = rig("tsoutbox-stopped");
    rig.put("wb/up", b"upstream").await;
    // A DeleteObjects names no level: the prefix's own is `page`.
    let page = Some(AckLevel::Page);
    let cache = rig.locked_with(|config| config.acks.push(("wb/".to_owned(), page)));
    let front = Front::of(&rig, &cache).await;
    cache.outbox().unwrap().stop();
    assert_eq!(cache.mode(), Mode::ReadWrite);
    let puts = rig.calls(Op::Put);
    let deletes = rig.calls(Op::Delete);
    refused(&front.put("wb/k", &[PAGE], b"behind").await, "page");
    let deleted = front.call("DELETE", "/wb/up", &[PAGE], b"").await;
    refused(&deleted, "a delete behind");
    let doc = "<Delete><Object><Key>wb/up</Key></Object></Delete>";
    let sum = checksum("content-md5", doc.as_bytes());
    let md5 = [("content-md5", sum.as_str())];
    let many = front.call("POST", "?delete", &md5, doc.as_bytes()).await;
    assert_eq!(many.status, StatusCode::OK, "{}", many.body);
    assert!(many.body.contains("<Code>SlowDown</Code>"), "{}", many.body);
    assert_eq!(rig.calls(Op::Put), puts, "no put reached the upstream");
    assert_eq!(
        rig.calls(Op::Delete),
        deletes,
        "no delete reached the upstream"
    );
    front.stop().await;
}

/// The reason a write under an open prefix is refused in a process that does not hold the cache
/// lock, as the log says it (the client is told only to retry): the key, the prefix and the lock.
#[test]
fn the_refusal_without_the_lock_names_the_key_the_prefix_and_the_lock() {
    assert_eq!(
        not_owner("wb/k", "wb/").to_string(),
        "busy: wb/k is under wb/, which only the process that holds the cache lock writes; \
         this one does not hold it"
    );
}
