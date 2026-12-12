//! The barriers of the S3 front and the flush call (`docs/design/ack-levels.md` 5.2 and 5.3): a
//! node laid out as a table that commits by writing a manifest, its data under `tbl/data/` (open
//! to write-behind) and its commits under `tbl/_v/` (not open), both in the order group `t`, and
//! `other/` open in its own group; over an upstream that holds the create-only copies on the
//! test's word, and a sleeper that the test ticks for the deadlines.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use hyper::StatusCode;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::behind_tests::{CREATE, DISK, Node, PAGE, Spec, node_on, rig};
use crate::outbox_copier::{Kept, KeptRecord, Seq, Waits};
use crate::server::local_cache::AckLevel;
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::outbox::node::barrier::{GaveUp, Why};
use crate::server::outbox::node::{OpenPrefix, Ordered};
use crate::server::testing::{BUCKET, NOW, Reply, checksum, texts};
use crate::{Backend as _, Sleeper};

/// The path of the flush call.
const FLUSH: &str = "/_tierstore/v1/flush";

/// The path of the call that drops a kept record.
const DROP: &str = "/_tierstore/v1/outbox/drop";

/// A sleeper whose sleeps end only when the test ticks it, and that counts them.
#[derive(Default)]
struct Ticks {
    tick: Notify,
    slept: AtomicUsize,
}

impl Ticks {
    fn slept(&self) -> usize {
        self.slept.load(Ordering::SeqCst)
    }

    /// Ends the sleeps under way.
    fn tick(&self) {
        self.tick.notify_waiters();
    }
}

#[async_trait]
impl Sleeper for Ticks {
    async fn sleep(&self, _duration: Duration) {
        self.slept.fetch_add(1, Ordering::SeqCst);
        self.tick.notified().await;
    }
}

fn open(prefix: &str, order: Option<&str>) -> OpenPrefix {
    OpenPrefix {
        prefix: prefix.to_owned(),
        order: order.map(str::to_owned),
        claim_segments: None,
    }
}

fn ordered(prefix: &str, order: Option<&str>) -> Ordered {
    Ordered {
        prefix: prefix.to_owned(),
        order: order.map(str::to_owned),
    }
}

/// The table's layout: see the module.
fn table() -> Spec {
    Spec {
        open: vec![open("tbl/data/", Some("t")), open("other/", None)],
        ordered: vec![
            ordered("tbl/data/", Some("t")),
            ordered("tbl/_v/", Some("t")),
            ordered("other/", None),
        ],
        ..Spec::new()
    }
}

/// The same, with the sleeps of `ticks`.
fn ticked(ticks: &Arc<Ticks>) -> Spec {
    Spec {
        sleeper: ticks.clone(),
        ..table()
    }
}

fn object(key: &str) -> String {
    format!("/{BUCKET}/{key}")
}

/// The JSON of an answer.
fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("JSON: {}", reply.body))
}

/// The message of an error document.
fn message(reply: &Reply) -> String {
    texts(&reply.body, "Message").concat()
}

impl Node {
    /// A flush with `body`, answered.
    async fn flush(&self, body: &str) -> Reply {
        self.later("POST", FLUSH, &[], body.as_bytes())
            .await
            .unwrap()
    }

    /// A drop of the kept record `seq`, answered.
    async fn drop_kept(&self, seq: u64) -> Reply {
        let body = format!(r#"{{"seq": {seq}}}"#);
        self.later("POST", DROP, &[], body.as_bytes())
            .await
            .unwrap()
    }
}

/// Waits, a bounded number of turns of the scheduler, until the upstream no longer holds `key`.
async fn gone(rig: &Rig, key: &str) {
    for _ in 0..10_000 {
        if rig.tamper.memory.head(key).await.is_err() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the upstream still holds {key}");
}

/// The document of a DeleteObjects of `keys`, and its Content-MD5.
fn delete_doc(keys: &[&str]) -> (String, String) {
    let objects: String = keys
        .iter()
        .map(|key| format!("<Object><Key>{key}</Key></Object>"))
        .collect();
    let doc = format!("<Delete>{objects}</Delete>");
    let md5 = checksum("content-md5", doc.as_bytes());
    (doc, md5)
}

/// With the copy of data put A held upstream, a commit C at no level, of A's group, reaches the
/// upstream only once A's copy is released; a put of another group and the abort of an upload of
/// C's key (a multipart write, no barrier) are answered meanwhile, and a data put committed after
/// C's arrival does not hold C: C lands while that one's copy is still held.
#[tokio::test]
async fn a_commit_at_hot_is_not_sent_until_earlier_records_of_its_group_pass() {
    let rig = rig("tsbarrier-commit");
    let gate = rig.tamper.hold_puts();
    let node = node_on(&rig, &rig.cache, table());
    let data = node.put("tbl/data/a", &[DISK, CREATE], b"a").await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.body);
    wait_until("the copy of a waits upstream", || rig.tamper.at_puts() == 1).await;
    let commit = node.later("PUT", &object("tbl/_v/1"), &[], b"commit");
    wait_until("the commit waits", || node.outbox.barriers() == 1).await;

    let other = node.put("other/x", &[], b"x").await;
    assert_eq!(other.status, StatusCode::OK, "{}", other.body);
    assert_eq!(rig.tamper.memory.get("other/x", None).await.unwrap(), "x");
    let abort = node
        .call("DELETE", "/tbl/_v/1?uploadId=none", &[], b"")
        .await;
    assert_eq!(abort.code(), "NoSuchUpload", "{}", abort.body);
    let after = node.put("tbl/data/b", &[PAGE, CREATE], b"b").await;
    assert_eq!(after.status, StatusCode::OK, "{}", after.body);
    assert!(rig.tamper.memory.head("tbl/_v/1").await.is_err());
    assert_eq!(node.outbox.barriers(), 1);

    gate.add_permits(1);
    let commit = commit.await.unwrap();
    assert_eq!(commit.status, StatusCode::OK, "{}", commit.body);
    assert_eq!(commit.header("x-tierstore-ack"), "");
    let landed = rig.tamper.memory.get("tbl/_v/1", None).await.unwrap();
    assert_eq!(landed, "commit");
    assert_eq!(
        rig.tamper.memory.get("tbl/data/a", None).await.unwrap(),
        "a"
    );
    assert!(rig.tamper.memory.head("tbl/data/b").await.is_err());
    assert_eq!(node.counts().created, 1);
    assert_eq!(node.outbox.barriers(), 0);
    gate.add_permits(1);
    node.copied().await;
    assert_eq!(
        rig.tamper.memory.get("tbl/data/b", None).await.unwrap(),
        "b"
    );
    node.stop().await;
}

/// With a data record of the group kept as a conflict, a commit at no level, a DeleteObjects of a
/// commit and a flush of the group are each refused at once, naming the kept key and the count
/// they waited for; nothing of them is stored or deleted. A write of another group goes through.
/// Once the operator drops the kept record (`outbox drop`), the next commit passes and is stored,
/// the DeleteObjects deletes its commit, the flush is answered, the drop is counted lost as
/// dropped, and the key keeps the bytes the upstream had.
#[tokio::test]
async fn a_barrier_behind_a_kept_record_is_503_naming_it() {
    let rig = rig("tsbarrier-kept");
    rig.put("tbl/data/k", b"other bytes").await;
    rig.put("tbl/_v/0", b"old commit").await;
    let node = node_on(&rig, &rig.cache, table());
    let data = node.put("tbl/data/k", &[DISK, CREATE], b"mine").await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.body);
    wait_until("the record is kept", || {
        node.outbox.copier().kept().len() == 1
    })
    .await;

    let commit = node.put("tbl/_v/1", &[], b"commit").await;
    assert_eq!(
        commit.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        commit.body
    );
    assert_eq!(commit.code(), "SlowDown");
    assert_eq!(commit.header("retry-after"), "1");
    assert_eq!(
        message(&commit),
        "the write of tbl/_v/1 waits for 1 earlier writes that have not reached the upstream, and 1 of them will not until the operator drops them: kept tbl/data/k"
    );
    assert!(rig.tamper.memory.head("tbl/_v/1").await.is_err());

    let (doc, md5) = delete_doc(&["tbl/_v/0"]);
    let deleted = node
        .call("POST", "?delete", &[("content-md5", &md5)], doc.as_bytes())
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(texts(&deleted.body, "Code"), ["SlowDown"]);
    assert_eq!(
        texts(&deleted.body, "Message"),
        [
            "the write of tbl/_v/0 waits for 1 earlier writes that have not reached the upstream, and 1 of them will not until the operator drops them: kept tbl/data/k"
        ]
    );
    assert!(rig.tamper.memory.head("tbl/_v/0").await.is_ok());

    let flush = node.flush(r#"{"group":"t"}"#).await;
    assert_eq!(flush.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(flush.header("content-type"), "application/json");
    assert_eq!(flush.header("retry-after"), "1");
    let wanted = json!({
        "level": "hot",
        "through": 1,
        "waiting": 1,
        "kept_records": 1,
        "kept": ["tbl/data/k"],
        "message": "the flush waits for 1 earlier writes that have not reached the upstream, and 1 of them will not until the operator drops them: kept tbl/data/k",
    });
    assert_eq!(json_of(&flush), wanted);

    let other = node.put("other/x", &[], b"x").await;
    assert_eq!(other.status, StatusCode::OK, "{}", other.body);
    assert_eq!(node.outbox.barriers(), 0);

    let seq = node.outbox.copier().kept()[0].seq.0;
    let dropped = node.drop_kept(seq).await;
    assert_eq!(dropped.status, StatusCode::OK, "{}", dropped.body);
    let entry = json!({
        "seq": seq,
        "key": "tbl/data/k",
        "why": "conflict",
        "detail": "a create-only copy found other bytes under its key upstream",
    });
    assert_eq!(json_of(&dropped), json!({"dropped": entry}));
    assert_eq!(node.outbox.metrics().lost, [0, 0, 0, 1, 0]);
    assert_eq!(node.outbox.unpassed(), 0);

    let commit = node.put("tbl/_v/1", &[], b"commit").await;
    assert_eq!(commit.status, StatusCode::OK, "{}", commit.body);
    let landed = rig.tamper.memory.get("tbl/_v/1", None).await.unwrap();
    assert_eq!(landed, "commit");
    let deleted = node
        .call("POST", "?delete", &[("content-md5", &md5)], doc.as_bytes())
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(texts(&deleted.body, "Code"), Vec::<String>::new());
    assert_eq!(texts(&deleted.body, "Key"), ["tbl/_v/0"]);
    assert!(rig.tamper.memory.head("tbl/_v/0").await.is_err());
    let flush = node.flush(r#"{"group":"t"}"#).await;
    assert_eq!(flush.status, StatusCode::OK, "{}", flush.body);
    assert_eq!(json_of(&flush), json!({"level": "hot", "through": seq}));
    let theirs = rig.tamper.memory.get("tbl/data/k", None).await.unwrap();
    assert_eq!(theirs, "other bytes");
    assert_eq!(node.outbox.metrics().lost, [0, 0, 0, 1, 0]);
    node.stop().await;
}

/// With a data record of the group held upstream, a commit waits until the clock is moved to
/// `barrier_wait` after its arrival: a millisecond before, it still waits; at it, it is 503
/// naming the count it waited for, and nothing of it is stored.
#[tokio::test]
async fn a_barrier_past_barrier_wait_is_503() {
    let rig = rig("tsbarrier-deadline");
    let gate = rig.tamper.hold_puts();
    let ticks = Arc::new(Ticks::default());
    let node = node_on(&rig, &rig.cache, ticked(&ticks));
    let data = node.put("tbl/data/a", &[DISK, CREATE], b"a").await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.body);
    wait_until("the copy of a waits upstream", || rig.tamper.at_puts() == 1).await;
    let commit = node.later("PUT", &object("tbl/_v/1"), &[], b"commit");
    wait_until("the commit sleeps", || ticks.slept() == 1).await;

    rig.clock.set(NOW + 29_999);
    ticks.tick();
    wait_until("the commit sleeps again", || ticks.slept() == 2).await;
    assert_eq!(node.outbox.barriers(), 1);

    rig.clock.set(NOW + 30_000);
    ticks.tick();
    let commit = commit.await.unwrap();
    assert_eq!(
        commit.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        commit.body
    );
    assert_eq!(commit.code(), "SlowDown");
    assert_eq!(
        message(&commit),
        "the write of tbl/_v/1 waited 30000 ms for 1 earlier writes that have not reached the upstream yet; retry"
    );
    assert!(rig.tamper.memory.head("tbl/_v/1").await.is_err());
    assert_eq!(node.outbox.barriers(), 0);
    gate.add_permits(1);
    node.copied().await;
    node.stop().await;
}

/// A flush of a group is answered once every record of the group before it has passed, and the
/// upstream has each of them then; a record of another group does not hold it. A flush of `{}`
/// and a flush of a prefix wait for the other group's record; a flush with nothing before it is
/// answered at once, at the node's level for a `page` ask, and a field it does not know is
/// ignored.
#[tokio::test]
async fn a_flush_answers_when_every_earlier_record_passes() {
    let rig = rig("tsbarrier-flush");
    let gate = rig.tamper.hold_puts();
    let node = node_on(&rig, &rig.cache, table());
    for key in ["tbl/data/a", "other/b"] {
        let reply = node.put(key, &[DISK, CREATE], key.as_bytes()).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }
    wait_until("the copy of a waits upstream", || rig.tamper.at_puts() == 1).await;
    let group = node.later("POST", FLUSH, &[], br#"{"group":"t"}"#);
    wait_until("the flush of t waits", || node.outbox.barriers() == 1).await;
    gate.add_permits(1);
    let group = group.await.unwrap();
    assert_eq!(group.status, StatusCode::OK, "{}", group.body);
    assert_eq!(group.header("content-type"), "application/json");
    assert_eq!(json_of(&group), json!({"level": "hot", "through": 2}));
    let landed = rig.tamper.memory.get("tbl/data/a", None).await.unwrap();
    assert_eq!(landed, "tbl/data/a");
    assert!(rig.tamper.memory.head("other/b").await.is_err());

    wait_until("the copy of b waits upstream", || rig.tamper.at_puts() == 1).await;
    let all = node.later("POST", FLUSH, &[], b"{}");
    let prefix = node.later("POST", FLUSH, &[], br#"{"prefix":"other/"}"#);
    wait_until("both flushes wait", || node.outbox.barriers() == 2).await;
    gate.add_permits(1);
    for flush in [all, prefix] {
        let flush = flush.await.unwrap();
        assert_eq!(flush.status, StatusCode::OK, "{}", flush.body);
        assert_eq!(json_of(&flush), json!({"level": "hot", "through": 2}));
    }
    assert_eq!(
        rig.tamper.memory.get("other/b", None).await.unwrap(),
        "other/b"
    );

    let idle = node
        .flush(r#"{"prefix":"tbl/_v/1","level":"page","later":true}"#)
        .await;
    assert_eq!(idle.status, StatusCode::OK, "{}", idle.body);
    assert_eq!(json_of(&idle), json!({"level": "hot", "through": 2}));
    node.stop().await;
}

/// A flush whose `deadline_ms` passes before a held record does is 503 with the count still
/// waiting, no kept record, and the number it waited for; a millisecond before, it still waits.
#[tokio::test]
async fn a_flush_past_its_deadline_answers_503_with_what_waits() {
    let rig = rig("tsbarrier-flush-deadline");
    let gate = rig.tamper.hold_puts();
    let ticks = Arc::new(Ticks::default());
    let node = node_on(&rig, &rig.cache, ticked(&ticks));
    let data = node.put("tbl/data/a", &[DISK, CREATE], b"a").await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.body);
    wait_until("the copy of a waits upstream", || rig.tamper.at_puts() == 1).await;
    let flush = node.later("POST", FLUSH, &[], br#"{"deadline_ms":1000}"#);
    wait_until("the flush sleeps", || ticks.slept() == 1).await;
    rig.clock.set(NOW + 999);
    ticks.tick();
    wait_until("the flush sleeps again", || ticks.slept() == 2).await;
    rig.clock.set(NOW + 1000);
    ticks.tick();
    let flush = flush.await.unwrap();
    assert_eq!(flush.status, StatusCode::SERVICE_UNAVAILABLE);
    let wanted = json!({
        "level": "hot",
        "through": 1,
        "waiting": 1,
        "kept_records": 0,
        "kept": [],
        "message": "the flush waited 1000 ms for 1 earlier writes that have not reached the upstream yet; retry",
    });
    assert_eq!(json_of(&flush), wanted);
    gate.add_permits(1);
    node.copied().await;
    node.stop().await;
}

/// A flush may wait at most the outbox's `barrier_wait`: a `deadline_ms` at it, or of 0, is taken,
/// and one a millisecond above it is 400 naming both numbers, at once, also while a record it
/// would wait for is held upstream, so no caller holds a connection longer than the node allows.
#[tokio::test]
async fn a_flush_deadline_above_barrier_wait_is_refused_and_one_at_it_is_taken() {
    let rig = rig("tsbarrier-flush-cap");
    let gate = rig.tamper.hold_puts();
    let spec = Spec {
        barrier_wait: Duration::from_secs(2),
        ..table()
    };
    let node = node_on(&rig, &rig.cache, spec);
    let refusal = "deadline_ms 2001 is more than this node waits: a flush waits at most the \
                   outbox's barrier_wait, 2000 ms";
    for body in [r#"{"deadline_ms":2000}"#, r#"{"deadline_ms":0}"#] {
        let idle = node.flush(body).await;
        assert_eq!(idle.status, StatusCode::OK, "{body}: {}", idle.body);
        assert_eq!(json_of(&idle), json!({"level": "hot", "through": 0}));
    }
    let over = node.flush(r#"{"deadline_ms":2001}"#).await;
    assert_eq!(over.status, StatusCode::BAD_REQUEST, "{}", over.body);
    assert_eq!(over.code(), "InvalidArgument");
    assert_eq!(message(&over), refusal);

    let data = node.put("tbl/data/a", &[DISK, CREATE], b"a").await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.body);
    wait_until("the copy of a waits upstream", || rig.tamper.at_puts() == 1).await;
    let held = node.flush(r#"{"group":"t","deadline_ms":2001}"#).await;
    assert_eq!(held.status, StatusCode::BAD_REQUEST, "{}", held.body);
    assert_eq!(message(&held), refusal);
    assert_eq!(node.outbox.barriers(), 0);
    gate.add_permits(1);
    node.copied().await;
    node.stop().await;
}

/// A flush whose body is not the shape, names a group no policy names or a prefix no policy
/// holds, gives both a group and a prefix, or names a level that is not one is 400; a level above
/// the node's own is 501. Each names what is wrong, and none waits.
#[tokio::test]
async fn a_flush_that_cannot_be_taken_is_refused_by_name() {
    let rig = rig("tsbarrier-flush-refused");
    let node = node_on(&rig, &rig.cache, table());
    let cases = [
        (
            "not json",
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            "The body must be a JSON object with, optionally, \"group\" or \"prefix\" (a string, not both), \"level\" (a string) and \"deadline_ms\" (a number).",
        ),
        (
            r#"{"group":"t","prefix":"tbl/"}"#,
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "give \"group\" or \"prefix\", not both",
        ),
        (
            r#"{"group":"nope"}"#,
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "no [[policy]] names the order group \"nope\"",
        ),
        (
            r#"{"prefix":"elsewhere/"}"#,
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "no [[policy]] holds the keys under \"elsewhere/\"",
        ),
        (
            r#"{"level":"warm"}"#,
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "level must be one of page, disk, hot and cold",
        ),
        (
            r#"{"level":"cold"}"#,
            StatusCode::NOT_IMPLEMENTED,
            "NotImplemented",
            "a flush to cold is more than this node confirms; its writes are answered at hot",
        ),
    ];
    for (body, status, code, text) in cases {
        let reply = node.flush(body).await;
        assert_eq!(reply.status, status, "{body}: {}", reply.body);
        assert_eq!(reply.code(), code, "{body}");
        assert_eq!(message(&reply), text, "{body}");
    }
    assert_eq!(node.outbox.barriers(), 0);
    node.stop().await;
}

/// DeleteObjects deletes a commit at no level only once the records of its group before the call
/// have passed, and a key of another group with nothing before it at once.
#[tokio::test]
async fn delete_objects_waits_at_the_barrier_of_each_key() {
    let rig = rig("tsbarrier-deletes");
    rig.put("tbl/_v/0", b"old commit").await;
    rig.put("other/y", b"y").await;
    let gate = rig.tamper.hold_puts();
    let node = node_on(&rig, &rig.cache, table());
    let data = node.put("tbl/data/a", &[DISK, CREATE], b"a").await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.body);
    wait_until("the copy of a waits upstream", || rig.tamper.at_puts() == 1).await;
    let (doc, md5) = delete_doc(&["tbl/_v/0", "other/y"]);
    let uri = format!("/{BUCKET}?delete");
    let deleted = node.later("POST", &uri, &[("content-md5", &md5)], doc.as_bytes());
    wait_until("the commit's delete waits", || node.outbox.barriers() == 1).await;
    gone(&rig, "other/y").await;
    assert!(rig.tamper.memory.head("tbl/_v/0").await.is_ok());
    gate.add_permits(1);
    let deleted = deleted.await.unwrap();
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert!(texts(&deleted.body, "Code").is_empty(), "{}", deleted.body);
    assert_eq!(texts(&deleted.body, "Key"), ["tbl/_v/0", "other/y"]);
    for key in ["tbl/_v/0", "other/y"] {
        assert!(rig.tamper.memory.head(key).await.is_err(), "{key}");
    }
    node.stop().await;
}

/// A record replayed under a prefix no longer open to write-behind, whose policy sets `disk`:
/// a put of its key at `disk` and a DeleteObjects of it go through, not behind, and are no
/// barrier (they name nothing), so they are 503 while the record has not passed, and the put is
/// taken once it has.
#[tokio::test]
async fn a_write_at_disk_that_goes_through_is_503_while_its_key_has_a_record() {
    let rig = Rig::with("tsbarrier-replayed", |config| {
        config.write_through = true;
        config.acks = vec![("wb/".to_owned(), Some(AckLevel::Disk))];
    });
    rig.clock.set(NOW);
    let gate = rig.tamper.hold_puts();
    let first = node_on(&rig, &rig.cache, Spec::new());
    let reply = first.put("wb/x", &[DISK, CREATE], b"x").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk", "{}", reply.body);
    first.kill().await;

    let cache = rig.reopen();
    let closed = Spec {
        open: Vec::new(),
        ..Spec::new()
    };
    let second = node_on(&rig, &cache, closed);
    let put = second.put("wb/x", &[DISK], b"y").await;
    assert_eq!(put.status, StatusCode::SERVICE_UNAVAILABLE, "{}", put.body);
    assert_eq!(put.code(), "SlowDown");
    let (doc, md5) = delete_doc(&["wb/x"]);
    let deleted = second
        .call("POST", "?delete", &[("content-md5", &md5)], doc.as_bytes())
        .await;
    assert_eq!(
        texts(&deleted.body, "Code"),
        ["SlowDown"],
        "{}",
        deleted.body
    );
    assert_eq!(second.outbox.barriers(), 0);
    gate.add_permits(1);
    second.copied().await;
    let put = second.put("wb/x", &[DISK], b"y").await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    assert_eq!(put.header("x-tierstore-ack"), "hot");
    assert_eq!(rig.tamper.memory.get("wb/x", None).await.unwrap(), "y");
    second.stop().await;
}

/// A refusal names the keys of the first hundred kept records it waited for and counts the rest,
/// so that its message stays bounded however many are kept.
#[test]
fn a_refusal_names_the_first_hundred_kept_keys_and_counts_the_rest() {
    let kept: Vec<KeptRecord> = (0..101_u64)
        .map(|n| KeptRecord {
            seq: Seq(n + 1),
            key: format!("k{n}"),
            why: Kept::Conflict,
        })
        .collect();
    let gave = GaveUp {
        through: Seq(102),
        waits: Waits {
            unpassed: 102,
            kept,
        },
        why: Why::Kept,
    };
    let named: Vec<String> = (0..100).map(|n| format!("k{n}")).collect();
    let wanted = format!(
        "the flush waits for 102 earlier writes that have not reached the upstream, and 101 of them will not until the operator drops them: kept {} and 1 more",
        named.join(", ")
    );
    assert_eq!(gave.text("the flush", Duration::ZERO), wanted);
}
