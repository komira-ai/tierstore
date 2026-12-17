//! Reads of keys another node has written and not yet copied (`server::ops::owner_reads`;
//! `docs/design/write-behind-ownership.md` 9): nodes in process, each serving its peer channel on
//! a loopback port the system picked, over one upstream that holds their claim objects, the
//! deadline of a read passed by hand.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hyper::StatusCode;
use serde_json::json;

use super::super::outbox_calls::claim_calls::CLAIM;
use super::super::outbox_calls::testing::{DISK, Deadline, Node};
use crate::server::auth::sign;
use crate::server::local_cache::testing::Rig;
use crate::server::outbox::claims::claim_key;
use crate::server::outbox::node::OutboxSettings;
use crate::server::testing::{BUCKET, Never, Reply};
use crate::{Backend, Clock, FaultyBackend, Mono, Op};

const MINUTE: u64 = 60_000;

/// The claimable prefix of the keys of the tests.
const PREFIX: &str = "wb/t1/";

/// The state prefix of the nodes' claim objects.
const STATE: &str = "state/";

/// The wait of a read that asks the claimants in these tests: no other wait of a node is this
/// long, so the deadline holds this one and no other.
const READ_WAIT: Duration = Duration::from_millis(1234);

fn segments(settings: &mut OutboxSettings) {
    settings.open[0].claim_segments = NonZeroU32::new(1);
    settings.peer.read_wait = READ_WAIT;
}

/// A node over `rig` that serves its peer channel, whose waits never end, with its claim objects
/// in the rig's upstream and its deadlines on `boot`.
fn writer(rig: Rig, boot: &Arc<Mono>) -> Node {
    let store: Arc<dyn Backend> = rig.upstream.clone();
    let boot: Arc<dyn Clock> = boot.clone();
    Node::peering(rig, Arc::new(Never), segments, Some((store, boot)))
}

/// The same node whose read deadline is the one `deadline` holds until it is released.
fn reader(rig: Rig, boot: &Arc<Mono>, deadline: &Arc<Deadline>) -> Node {
    let store: Arc<dyn Backend> = rig.upstream.clone();
    let boot: Arc<dyn Clock> = boot.clone();
    let sleeper = deadline.clone();
    Node::peering(rig, sleeper, segments, Some((store, boot)))
}

/// Claims `PREFIX` at `generation` on `node`: the answer must be 200.
async fn claim(node: &Node, generation: u64) {
    let body = json!({"prefix": PREFIX, "generation": generation, "valid_for_ms": MINUTE});
    let reply = node.call("POST", CLAIM, body.to_string().as_bytes()).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

/// The answer of `node`'s front to `method` on `key`.
async fn send(node: &Node, method: &str, key: &str, extra: &[(&str, &str)]) -> Reply {
    let uri = format!("/{BUCKET}/{key}");
    node.answer(sign(&node.config, method, &uri, extra, b""))
        .await
}

/// How many reads of `node` asked, by outcome: record, tombstone, none, unreachable.
fn counts(node: &Node) -> [u64; 4] {
    node.outbox.peers().reads()
}

/// Two nodes beside each other over one upstream: the one that writes, and the one that reads.
fn pair(dir: &str, deadline: &Arc<Deadline>) -> (Node, Node, Arc<Mono>) {
    let boot = Arc::new(Mono::new());
    let rig = Rig::writing(&format!("{dir}-w"));
    let beside = rig.beside(&format!("{dir}-r"));
    (writer(rig, &boot), reader(beside, &boot, deadline), boot)
}

/// Asserts that a read that misses, under a prefix whose claim is another node's, answers the
/// record that node has written and not copied: a `GET` with the bytes and the level, a `HEAD`
/// with the size, a range as `206` with its `content-range`, one past the end as `416`, the
/// conditions of the request judged on the record's tag, and the reads counted as records.
#[tokio::test]
async fn a_miss_reads_the_writers_uncopied_record() {
    let deadline = Deadline::holding(READ_WAIT);
    let (a, b, _boot) = pair("owner-reads-record", &deadline);
    claim(&a, 1).await;
    let gate = a.rig.tamper.hold_puts();
    a.put("wb/t1/k", &[DISK], b"0123456789").await;
    assert!(
        a.rig.tamper.memory.head("wb/t1/k").await.is_err(),
        "not copied"
    );

    let own = send(&a, "GET", "wb/t1/k", &[]).await;
    let got = send(&b, "GET", "wb/t1/k", &[]).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(got.body, "0123456789");
    assert_eq!(got.header("x-tierstore-ack"), "disk");
    assert_eq!(got.header("etag"), own.header("etag"));
    // The length is set on the wire (`peer::serve::tests` reads it there); the front gives the body.
    assert_eq!(got.body.len(), 10);

    let head = send(&b, "HEAD", "wb/t1/k", &[]).await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(head.header("content-length"), "10");
    assert_eq!(head.header("x-tierstore-ack"), "disk");
    assert!(head.body.is_empty());

    let part = send(&b, "GET", "wb/t1/k", &[("range", "bytes=2-4")]).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body, "234");
    assert_eq!(part.header("content-range"), "bytes 2-4/10");
    let past = send(&b, "GET", "wb/t1/k", &[("range", "bytes=10-")]).await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);

    let tag = own.header("etag").to_owned();
    let same = send(&b, "GET", "wb/t1/k", &[("if-none-match", &tag)]).await;
    assert_eq!(same.status, StatusCode::NOT_MODIFIED);
    let failed = send(&b, "GET", "wb/t1/k", &[("if-match", "\"other\"")]).await;
    assert_eq!(failed.status, StatusCode::PRECONDITION_FAILED);
    let renamed = "response-content-type=text%2Fplain";
    let uri = format!("/{BUCKET}/wb/t1/k?{renamed}");
    let typed = b.answer(sign(&b.config, "GET", &uri, &[], b"")).await;
    assert_eq!(typed.header("content-type"), "text/plain");

    assert_eq!(counts(&b), [7, 0, 0, 0]);
    gate.add_permits(100);
    a.stop().await;
    b.stop().await;
}

/// Asserts that a read asks the claimant that replaced another first and the one it replaced
/// after it: the key only the earlier claimant has is read from it, and a key both have is read
/// from the current one.
#[tokio::test]
async fn a_miss_asks_earlier_claimants_after_the_current_one() {
    let deadline = Deadline::holding(READ_WAIT);
    let boot = Arc::new(Mono::new());
    let first = Rig::writing("owner-reads-earlier-a");
    let second = first.beside("owner-reads-earlier-c");
    let third = first.beside("owner-reads-earlier-r");
    let (a, c) = (writer(first, &boot), writer(second, &boot));
    let r = reader(third, &boot, &deadline);
    claim(&a, 1).await;
    let gate = a.rig.tamper.hold_puts();
    a.put("wb/t1/only-a", &[DISK], b"from a").await;
    a.put("wb/t1/both", &[DISK], b"a's both").await;
    claim(&c, 2).await;
    c.put("wb/t1/both", &[DISK], b"c's both").await;

    let only = send(&r, "GET", "wb/t1/only-a", &[]).await;
    assert_eq!(
        (only.status, only.body.as_str()),
        (StatusCode::OK, "from a")
    );
    let both = send(&r, "GET", "wb/t1/both", &[]).await;
    assert_eq!(
        (both.status, both.body.as_str()),
        (StatusCode::OK, "c's both")
    );
    assert_eq!(counts(&r), [2, 0, 0, 0]);
    gate.add_permits(100);
    for node in [a, c, r] {
        node.stop().await;
    }
}

/// A loopback address whose connections are counted as they are taken and held unanswered until
/// `close` is set, then closed (and every later one closed as it is taken).
fn silent_claimant(close: &tokio::sync::watch::Sender<bool>) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let at = listener.local_addr().unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let taken = Arc::new(AtomicUsize::new(0));
    let (counted, mut closed) = (taken.clone(), close.subscribe());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = counted.fetch_add(1, Ordering::SeqCst);
            let _ = closed.wait_for(|closed| *closed).await;
            drop(stream);
        }
    });
    (at, taken)
}

/// A loopback address that passes its connections to `to` once it is known, counting them as
/// they are taken: the address a claimant advertises, so that a test sees it asked.
fn counted_relay() -> (
    SocketAddr,
    Arc<AtomicUsize>,
    tokio::sync::oneshot::Sender<SocketAddr>,
) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let at = listener.local_addr().unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let taken = Arc::new(AtomicUsize::new(0));
    let (target, known) = tokio::sync::oneshot::channel::<SocketAddr>();
    let counted = taken.clone();
    tokio::spawn(async move {
        let to = known.await.unwrap();
        while let Ok((mut client, _)) = listener.accept().await {
            let _ = counted.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut server = tokio::net::TcpStream::connect(to).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    (at, taken, target)
}

/// Asserts that every claimant is asked at once: the current claimant takes the connection and
/// does not answer, and the earlier one is asked while it holds it (both connections are taken
/// before either is answered, and the read is still waiting); once the current claimant's
/// connection closes, the earlier claimant's record is the answer, with no deadline passed. And
/// that the claim object is read once for the reads within `claim_cache` (it is gone from the
/// upstream and the next read still asks), and again after it (the read then finds no claim
/// object and asks no one).
#[tokio::test]
async fn a_miss_asks_claimants_at_once_and_uses_the_cached_claim() {
    let deadline = Deadline::holding(READ_WAIT);
    let boot = Arc::new(Mono::new());
    let first = Rig::writing("owner-reads-once-a");
    let second = first.beside("owner-reads-once-c");
    let third = first.beside("owner-reads-once-r");
    let (relay_at, relayed, relay_to) = counted_relay();
    let relayed_by = move |settings: &mut OutboxSettings| {
        segments(settings);
        settings.peer.advertise = Some(relay_at.to_string());
    };
    let store: Arc<dyn Backend> = first.upstream.clone();
    let boot_clock: Arc<dyn Clock> = boot.clone();
    let a = Node::peering(
        first,
        Arc::new(Never),
        relayed_by,
        Some((store, boot_clock)),
    );
    relay_to.send(a.peer.unwrap()).unwrap();
    let close = tokio::sync::watch::channel(false).0;
    let (silent_at, held) = silent_claimant(&close);
    let store: Arc<dyn Backend> = second.upstream.clone();
    let boot_clock: Arc<dyn Clock> = boot.clone();
    let hang = move |settings: &mut OutboxSettings| {
        segments(settings);
        settings.peer.advertise = Some(silent_at.to_string());
    };
    let c = Node::peering(second, Arc::new(Never), hang, Some((store, boot_clock)));
    let r = reader(third, &boot, &deadline);
    claim(&a, 1).await;
    let gate = a.rig.tamper.hold_puts();
    a.put("wb/t1/k", &[DISK], b"from a").await;
    claim(&c, 2).await;

    let upstream = r.rig.upstream.clone();
    let asked = {
        let r_front = r.server.clone();
        let config = r.config.clone();
        let uri = format!("/{BUCKET}/wb/t1/k");
        tokio::spawn(async move {
            let request = sign(&config, "GET", &uri, &[], b"");
            r_front.handle(request).await.status()
        })
    };
    crate::server::local_cache::testing::wait_until("both claimants are asked", || {
        held.load(Ordering::SeqCst) == 1 && relayed.load(Ordering::SeqCst) == 1
    })
    .await;
    assert!(!asked.is_finished(), "the current claimant holds the read");
    close.send_replace(true);
    assert_eq!(asked.await.unwrap(), StatusCode::OK);
    assert_eq!(counts(&r), [1, 0, 0, 0]);

    // The claim object is gone from the upstream: a read within `claim_cache` still asks.
    upstream.delete(&claim_key(STATE, PREFIX)).await.unwrap();
    let again = send(&r, "GET", "wb/t1/k", &[]).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(relayed.load(Ordering::SeqCst), 2);
    // After it, the object is read again: it is not there, so nobody is asked.
    r.rig.clock.advance(2_000);
    let later = send(&r, "GET", "wb/t1/k", &[]).await;
    assert_eq!(later.status, StatusCode::NOT_FOUND);
    assert_eq!(later.code(), "NoSuchKey");
    assert_eq!(counts(&r), [2, 0, 1, 0]);
    assert_eq!(relayed.load(Ordering::SeqCst), 2, "nobody asked");
    gate.add_permits(100);
    for node in [a, c, r] {
        node.stop().await;
    }
}

/// Asserts that a read whose claimants cannot give the key is the upstream's `404 NoSuchKey`, and
/// is counted by why: a claimant that does not answer by the deadline (unreachable), a claimant
/// that has a delete not yet copied (tombstone), a claimant with no record (none), and a claim
/// object that does not read (unreachable, and nobody is asked).
#[tokio::test]
async fn a_miss_whose_claimants_do_not_answer_is_the_upstreams_404() {
    let deadline = Deadline::holding(READ_WAIT);
    let boot = Arc::new(Mono::new());
    let rig = Rig::writing("owner-reads-404-a");
    let beside = rig.beside("owner-reads-404-r");
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent_at = silent.local_addr().unwrap();
    let store: Arc<dyn Backend> = rig.upstream.clone();
    let boot_clock: Arc<dyn Clock> = boot.clone();
    let hang = move |settings: &mut OutboxSettings| {
        segments(settings);
        settings.peer.advertise = Some(silent_at.to_string());
    };
    let a = Node::peering(rig, Arc::new(Never), hang, Some((store, boot_clock)));
    let r = reader(beside, &boot, &deadline);
    claim(&a, 1).await;

    // Nothing answers: the deadline passes and the claimant counts as failed.
    let silent_read = {
        let (front, config) = (r.server.clone(), r.config.clone());
        let uri = format!("/{BUCKET}/wb/t1/waits");
        tokio::spawn(async move {
            front
                .handle(sign(&config, "GET", &uri, &[], b""))
                .await
                .status()
        })
    };
    silent.set_nonblocking(true).unwrap();
    let mut taken = Vec::new();
    crate::server::local_cache::testing::wait_until("the claimant is asked", || {
        if let Ok((stream, _)) = silent.accept() {
            taken.push(stream);
        }
        taken.len() == 1 && deadline.begun() == 1
    })
    .await;
    deadline.release();
    assert_eq!(silent_read.await.unwrap(), StatusCode::NOT_FOUND);
    assert_eq!(counts(&r), [0, 0, 0, 1]);
    drop(silent);
    a.stop().await;

    // A claimant that answers: a delete not yet copied, and a key it has nothing of. The read
    // deadline is held again, so that the answers are what decide.
    deadline.hold();
    let rig = Rig::writing("owner-reads-404-answers-w");
    let beside = rig.beside("owner-reads-404-answers-r");
    // The writer's claims go through a link of its own, so that its copies can be held there.
    let link = Arc::new(FaultyBackend::new(rig.upstream.clone()));
    let store: Arc<dyn Backend> = link.clone();
    let boot_clock: Arc<dyn Clock> = boot.clone();
    let a = Node::peering(rig, Arc::new(Never), segments, Some((store, boot_clock)));
    let r2 = reader(beside, &boot, &deadline);
    claim(&a, 1).await;
    // A delete's copy reads the key's tag first: held, the delete's record stays in the outbox.
    link.set_delay(Op::Head, Some(Duration::from_secs(24 * 3600)));
    let uri = format!("/{BUCKET}/wb/t1/deleted");
    let sent = a
        .answer(sign(&a.config, "DELETE", &uri, &[DISK], b""))
        .await;
    assert_eq!(sent.status, StatusCode::NO_CONTENT);
    let deleted = send(&r2, "GET", "wb/t1/deleted", &[]).await;
    assert_eq!(
        (deleted.status, deleted.code().as_str()),
        (StatusCode::NOT_FOUND, "NoSuchKey")
    );
    let head = send(&r2, "HEAD", "wb/t1/never", &[]).await;
    assert_eq!(head.status, StatusCode::NOT_FOUND);
    assert_eq!(counts(&r2), [0, 1, 1, 0]);

    // A claim object that does not read: counted unreachable, nobody asked.
    let key = claim_key(STATE, PREFIX);
    let memory = &a.rig.tamper.memory;
    memory.delete(&key).await.unwrap();
    let garbled = bytes::Bytes::from_static(b"not json");
    memory.put(&key, garbled).await.unwrap();
    r2.rig.clock.advance(2_000);
    let unreadable = send(&r2, "GET", "wb/t1/never", &[]).await;
    assert_eq!(unreadable.status, StatusCode::NOT_FOUND);
    assert_eq!(counts(&r2), [0, 1, 1, 1]);
    a.stop().await;
    r2.stop().await;
}

/// A loopback address bound and not listened on, kept bound by the socket returned so no other
/// test takes its port: that of a claimant between its old process and its new one, whose
/// connections are refused at once.
fn restarting_claimant() -> (tokio::net::TcpSocket, SocketAddr) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let at = socket.local_addr().unwrap();
    (socket, at)
}

/// Asserts that a miss whose claimants all restart at once (the current one and the one it
/// replaced, each advertising an address that refuses its connection, as when every node of a
/// rollout restarts together) is the upstream's `404` as soon as the refusals come, counted
/// unreachable, with the read's deadline begun and never passed: the read does not wait
/// `peer_read_wait` for a claimant that refused it.
#[tokio::test]
async fn a_miss_whose_claimants_all_restart_is_answered_without_the_deadline() {
    let deadline = Deadline::holding(READ_WAIT);
    let boot = Arc::new(Mono::new());
    let first = Rig::writing("owner-reads-restart-a");
    let second = first.beside("owner-reads-restart-c");
    let third = first.beside("owner-reads-restart-r");
    let mut bound = Vec::new();
    let mut restarting = |rig: Rig| {
        let (socket, at) = restarting_claimant();
        bound.push(socket);
        let store: Arc<dyn Backend> = rig.upstream.clone();
        let boot_clock: Arc<dyn Clock> = boot.clone();
        let down = move |settings: &mut OutboxSettings| {
            segments(settings);
            settings.peer.advertise = Some(at.to_string());
        };
        Node::peering(rig, Arc::new(Never), down, Some((store, boot_clock)))
    };
    let (a, c) = (restarting(first), restarting(second));
    let r = reader(third, &boot, &deadline);
    claim(&a, 1).await;
    claim(&c, 2).await;

    let read = {
        let (front, config) = (r.server.clone(), r.config.clone());
        let uri = format!("/{BUCKET}/wb/t1/k");
        tokio::spawn(async move {
            front
                .handle(sign(&config, "GET", &uri, &[], b""))
                .await
                .status()
        })
    };
    crate::server::local_cache::testing::wait_until("the read is answered", || read.is_finished())
        .await;
    assert_eq!(
        deadline.begun(),
        1,
        "the deadline began and was never passed"
    );
    assert_eq!(read.await.unwrap(), StatusCode::NOT_FOUND);
    assert_eq!(counts(&r), [0, 0, 0, 1]);
    for node in [a, c, r] {
        node.stop().await;
    }
    drop(bound);
}

/// Asserts that a node with no peer key asks no one and counts nothing, a claimant with no peer
/// address is left out, and the node's own claim is not asked: each read is the upstream's
/// `404`, and the claimants with an address are the only ones counted as asked (none).
#[tokio::test]
async fn a_miss_asks_no_one_without_a_key_an_address_or_another_node() {
    let boot = Arc::new(Mono::new());
    let rig = Rig::writing("owner-reads-none-w");
    let beside = rig.beside("owner-reads-none-r");
    let store: Arc<dyn Backend> = rig.upstream.clone();
    let boot_clock: Arc<dyn Clock> = boot.clone();
    // A claimant that serves no channel claims with an empty peer.
    let mute = Node::claiming(rig, Arc::new(Never), segments, Some((store, boot_clock)));
    claim(&mute, 1).await;
    let reader_boot = boot.clone();
    let asker = reader(beside, &reader_boot, &Deadline::holding(READ_WAIT));
    let missing = send(&asker, "GET", "wb/t1/k", &[]).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(counts(&asker), [0, 0, 1, 0], "no address to ask: nothing");

    // A node with no key asks no one, whatever the claim object says.
    let own = send(&mute, "GET", "wb/t1/k", &[]).await;
    assert_eq!(own.status, StatusCode::NOT_FOUND);
    assert_eq!(counts(&mute), [0; 4], "a node without a key counts nothing");
    mute.stop().await;
    asker.stop().await;

    // A node with a key whose claim is its own: nothing to ask.
    let boot = Arc::new(Mono::new());
    let solo = writer(Rig::writing("owner-reads-none-solo"), &boot);
    claim(&solo, 1).await;
    let alone = send(&solo, "GET", "wb/t1/k", &[]).await;
    assert_eq!(alone.status, StatusCode::NOT_FOUND);
    assert_eq!(counts(&solo), [0, 0, 1, 0]);
    // A key outside every claimable prefix is not asked about.
    let outside = send(&solo, "GET", "other/k", &[]).await;
    assert_eq!(outside.status, StatusCode::NOT_FOUND);
    let shallow = send(&solo, "GET", "wb/k", &[]).await;
    assert_eq!(shallow.status, StatusCode::NOT_FOUND);
    assert_eq!(counts(&solo), [0, 0, 1, 0]);
    solo.stop().await;
}

/// Asserts that the claim object's read is within the read's deadline: a read whose claim object
/// has not come when the deadline passes is the upstream's `404`, counted unreachable, and asks
/// no one.
#[tokio::test]
async fn a_claim_object_not_read_by_the_deadline_is_unreachable() {
    let deadline = Deadline::holding(READ_WAIT);
    let boot = Arc::new(Mono::new());
    let rig = Rig::writing("owner-reads-late-w");
    let beside = rig.beside("owner-reads-late-r");
    let a = writer(rig, &boot);
    claim(&a, 1).await;
    // The reader's claim objects come from a store whose reads do not end in the test.
    let slow = Arc::new(FaultyBackend::new(beside.upstream.clone()));
    let store: Arc<dyn Backend> = slow.clone();
    let boot_clock: Arc<dyn Clock> = boot.clone();
    let sleeper = deadline.clone();
    let r = Node::peering(beside, sleeper, segments, Some((store, boot_clock)));
    slow.set_delay(Op::Get, Some(Duration::from_secs(24 * 3600)));
    let object = claim_key(STATE, PREFIX);
    let read = {
        let (front, config) = (r.server.clone(), r.config.clone());
        let uri = format!("/{BUCKET}/wb/t1/k");
        tokio::spawn(async move {
            let request = sign(&config, "GET", &uri, &[], b"");
            front.handle(request).await.status()
        })
    };
    crate::server::local_cache::testing::wait_until("the claim object is asked for", || {
        slow.calls_on(Op::Get, &object) == 1 && deadline.begun() == 1
    })
    .await;
    assert!(!read.is_finished(), "the claim object holds the read");
    deadline.release();
    assert_eq!(read.await.unwrap(), StatusCode::NOT_FOUND);
    assert_eq!(counts(&r), [0, 0, 0, 1]);
    a.stop().await;
    r.stop().await;
}

/// Asserts that a claim object the store fails to give (not a `404`: the store is down) is the
/// upstream's `404` for the read, counted unreachable, and asks no one.
#[tokio::test]
async fn a_claim_object_the_store_fails_to_give_is_unreachable() {
    let deadline = Deadline::holding(READ_WAIT);
    let boot = Arc::new(Mono::new());
    let rig = Rig::writing("owner-reads-down-w");
    let beside = rig.beside("owner-reads-down-r");
    let a = writer(rig, &boot);
    claim(&a, 1).await;
    let down = Arc::new(FaultyBackend::new(beside.upstream.clone()));
    let store: Arc<dyn Backend> = down.clone();
    let boot_clock: Arc<dyn Clock> = boot.clone();
    let r = Node::peering(
        beside,
        deadline.clone(),
        segments,
        Some((store, boot_clock)),
    );
    down.set_down(true);
    let request = sign(&r.config, "GET", &format!("/{BUCKET}/wb/t1/k"), &[], b"");
    assert_eq!(
        r.server.handle(request).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(counts(&r), [0, 0, 0, 1]);
    a.stop().await;
    r.stop().await;
}
