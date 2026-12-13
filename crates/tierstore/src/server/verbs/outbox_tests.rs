//! The verb `tierstore outbox list` and `drop` against a node served on a loopback port, and
//! against nodes that answer otherwise: what they print, the status they exit with, the node
//! files they refuse and the calls that fail.

use std::fs::Permissions;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use serde_json::{Value, json};
use tierstore_testkit::port::dead_addr;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::{Listing, Only, address, escaped, lines, refusal};
use crate::faulty::Op;
use crate::outbox_copier::Kept;
use crate::server::auth::sign;
use crate::server::config_testing::GOLDEN;
use crate::server::local_cache::testing::{Rig as CacheRig, wait_until};
use crate::server::ops::outbox_calls::LIST;
use crate::server::ops::outbox_calls::claim_calls::RENEW;
use crate::server::ops::outbox_calls::testing::{CREATE, DISK, Node};
use crate::server::outbox::claims::{Asked, Claims};
use crate::server::outbox::node::{LostRecord, LostWhy, OutboxSettings};
use crate::server::testing::{BUCKET, Never};
use crate::server::verbs::outbox_testing::{Files, Ran, verb, verb_within};
use crate::server::verbs::testing::status;
use crate::{Backend, Clock, Mono, PutCondition};
use hyper::StatusCode;

const MINUTE: u64 = 60_000;

/// A node served on a loopback port, and the file that names it.
struct Live {
    node: Node,
    /// Holds the scratch directory of the node file until the test ends.
    _files: Files,
    file: PathBuf,
    serving: JoinHandle<()>,
}

impl Live {
    async fn start(name: &str) -> Self {
        Self::of(name, Node::start(name)).await
    }

    async fn of(name: &str, node: Node) -> Self {
        let files = Files::new(name);
        let (at, serving) = node.serve().await;
        let file = files.write(at, Some("state/"));
        Self {
            node,
            _files: files,
            file,
            serving,
        }
    }

    /// The words `words` with `--config <the node file>` after the first, which names the call.
    fn words<'w>(&'w self, words: &[&'w str]) -> Vec<&'w str> {
        let mut all = vec![words[0], "--config", self.file.to_str().unwrap()];
        all.extend_from_slice(&words[1..]);
        all
    }

    async fn end(self) {
        self.serving.abort();
        self.node.stop().await;
    }
}

/// Serves each connection by reading the head of its request and answering `response`, whatever
/// it is, then closing.
async fn fake(response: String) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    at
}

/// Accepts connections and, as asked, answers none of them (held open) or closes each at once.
async fn mute(hold: bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            if hold {
                held.push(stream);
            }
        }
    });
    at
}

/// With a record kept as a conflict, `list` prints it as a line of tab-separated fields (kept,
/// number, why, key, the words) and says on standard error the counts, `list
/// --conflicts` prints the same, `drop` of its number says it dropped it and counts it lost, and
/// the next `list` prints the loss (as dropped) and, with `--conflicts`, nothing.
#[tokio::test]
async fn a_kept_conflict_is_listed_and_dropped_by_the_verb() {
    let live = Live::start("outbox-verb-conflict").await;
    let seq = live.node.conflict("wb/k").await;
    let words = "a create-only copy found other bytes under its key upstream";
    let kept = format!("kept\t{seq}\tconflict\twb/k\t{words}\n");
    let summary = "outbox: 1 records not passed, 1 kept, 0 lost named\n".to_owned();
    for list in [vec!["list"], vec!["list", "--conflicts"]] {
        let ran = verb(&live.words(&list)).await;
        let wanted = Ran {
            code: status(0),
            out: kept.clone(),
            err: summary.clone(),
        };
        assert_eq!(ran, wanted);
    }

    let number = seq.to_string();
    let ran = verb(&live.words(&["drop", &number])).await;
    let said = format!("dropped record {seq} of wb/k (kept as conflict); it is counted lost\n");
    let wanted = Ran {
        code: status(0),
        out: said,
        err: String::new(),
    };
    assert_eq!(ran, wanted);
    assert_eq!(
        live.node.outbox.metrics().lost[LostWhy::Dropped as usize],
        1
    );

    let ran = verb(&live.words(&["list"])).await;
    let lost = format!("lost\t{seq}\tdropped\twb/k\n");
    let after = "outbox: 0 records not passed, 0 kept, 1 lost named\n".to_owned();
    let wanted = Ran {
        code: status(0),
        out: lost,
        err: after.clone(),
    };
    assert_eq!(ran, wanted);
    let ran = verb(&live.words(&["list", "--conflicts"])).await;
    let wanted = Ran {
        code: status(0),
        out: String::new(),
        err: after,
    };
    assert_eq!(ran, wanted);
    live.end().await;
}

/// The refusals of the node reach the operator in the node's own words with the status they came
/// with, status 1: a drop of a number no record has, a drop of a record that waits (not kept), a
/// node that does not hold its outbox, and a key that is not the full key.
#[tokio::test]
async fn the_refusals_of_the_node_are_printed_in_its_words() {
    let rig = CacheRig::writing("outbox-verb-refused");
    let gate = rig.tamper.hold_puts();
    let live = Live::of(
        "outbox-verb-refused",
        Node::started(rig, Arc::new(Never), |settings| {
            settings.state_prefix = None
        }),
    )
    .await;
    live.node.put("wb/a", &[DISK, CREATE], b"a").await;
    wait_until("the copy waits upstream", || {
        live.node.rig.tamper.at_puts() == 1
    })
    .await;
    let ran = verb(&live.words(&["drop", "99"])).await;
    let said = "tierstore outbox drop: the node answered 404 Not Found: NoSuchRecord: no record 99 that has not passed\n";
    let wanted = Ran {
        code: status(1),
        out: String::new(),
        err: said.to_owned(),
    };
    assert_eq!(ran, wanted);
    let ran = verb(&live.words(&["drop", "1"])).await;
    let said = "tierstore outbox drop: the node answered 409 Conflict: NotKept: record 1 is not kept: only a kept record is dropped\n";
    let wanted = Ran {
        code: status(1),
        out: String::new(),
        err: said.to_owned(),
    };
    assert_eq!(ran, wanted);
    gate.add_permits(1);
    wait_until("the record passed", || live.node.outbox.unpassed() == 0).await;
    live.end().await;
}

/// A node whose cache does not hold the lock of its directory answers `list` 503 `SlowDown`: the
/// verb exits 1 with those words; a node file whose key is a read-only key is refused 403.
#[tokio::test]
async fn a_node_that_does_not_hold_its_outbox_and_a_key_that_may_not_call_are_refused() {
    use crate::server::ops::outbox_calls::testing::{READER, front_of, serve};
    use crate::server::outbox::node::OutboxSettings;
    let rig = CacheRig::with("outbox-verb-unheld", |config| {
        config.write_through = true;
        config.outbox = Some(OutboxSettings::at("/unopened-outbox".into(), 1 << 30));
    });
    rig.clock.set(crate::server::testing::NOW);
    let (server, _) = front_of(&rig);
    let (at, serving) = serve(&server).await;
    let files = Files::new("outbox-verb-unheld");
    let file = files.write(at, Some("state/"));
    let file = file.to_str().unwrap();
    let ran = verb(&["list", "--config", file]).await;
    let said = "tierstore outbox list: the node answered 503 Service Unavailable: SlowDown: This tierstore does not hold the lock of its cache directory now, so its outbox is not open; retry after a moment.\n";
    let wanted = Ran {
        code: status(1),
        out: String::new(),
        err: said.to_owned(),
    };
    assert_eq!(ran, wanted);

    let reader = files.scratch.dir.path().join("reader");
    std::fs::write(&reader, format!("{}\n{}\n", READER.0, READER.1)).unwrap();
    let node_file = std::fs::read_to_string(file).unwrap();
    let key = files.scratch.key.display().to_string();
    let as_reader = node_file.replace(&key, &reader.display().to_string());
    std::fs::set_permissions(&reader, Permissions::from_mode(0o600)).unwrap();
    std::fs::write(file, as_reader).unwrap();
    let ran = verb(&["list", "--config", file]).await;
    let said = "tierstore outbox list: the node answered 403 Forbidden: AccessDenied: Access Denied: only the full key may call the outbox: the answer names keys of the bucket.\n";
    let wanted = Ran {
        code: status(1),
        out: String::new(),
        err: said.to_owned(),
    };
    assert_eq!(ran, wanted);
    serving.abort();
}

/// A node file the verb cannot use is status 2 naming the file: one that cannot be read, one
/// that does not load, and one whose front serves HTTPS; a usage error is 2 too, and help is 0.
/// A key file that cannot be read, or whose id cannot be signed with, is 1.
#[tokio::test]
async fn a_node_file_or_a_command_line_the_verb_cannot_use_is_status_2() {
    let files = Files::new("outbox-verb-files");
    let dir = files.scratch.dir.path();
    let gone = dir.join("gone.toml");
    let ran = verb(&["list", "--config", gone.to_str().unwrap()]).await;
    assert_eq!(ran.code, status(2), "{ran:?}");
    assert!(ran.err.starts_with("tierstore outbox list: "), "{ran:?}");
    assert!(ran.err.contains("gone.toml"), "{ran:?}");
    assert_eq!(ran.out, "");

    let bad = dir.join("bad.toml");
    std::fs::write(&bad, "[server]\nbucket = 3\n").unwrap();
    let ran = verb(&["drop", "--config", bad.to_str().unwrap(), "3"]).await;
    assert_eq!(ran.code, status(2), "{ran:?}");
    assert!(ran.err.starts_with("tierstore outbox drop: "), "{ran:?}");

    let tls = dir.join("tls.toml");
    std::fs::write(&tls, GOLDEN).unwrap();
    let ran = verb(&["list", "--config", tls.to_str().unwrap()]).await;
    let said = format!(
        "tierstore outbox list: {}: the s3 interface serves HTTPS (server.tls_cert_file), and tierstore outbox sends plain HTTP to the local node\n",
        tls.display()
    );
    let wanted = Ran {
        code: status(2),
        out: String::new(),
        err: said,
    };
    assert_eq!(ran, wanted);

    for words in [&["list", "--nope"][..], &["drop", "x"], &["drop"], &[]] {
        let ran = verb(words).await;
        assert_eq!(ran.code, status(2), "{words:?}: {ran:?}");
        assert_eq!(ran.out, "");
        assert!(!ran.err.is_empty(), "{words:?}");
    }
    let ran = verb(&["--help"]).await;
    assert_eq!(ran.code, status(0), "{ran:?}");
    assert!(ran.out.contains("lost"), "{ran:?}");

    let at: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let file = files.write(at, None);
    std::fs::set_permissions(&files.scratch.key, Permissions::from_mode(0o644)).unwrap();
    let ran = verb(&["list", "--config", file.to_str().unwrap()]).await;
    assert_eq!(ran.code, status(1), "{ran:?}");
    let lead = format!(
        "tierstore outbox list: server.access_key_file {}: ",
        files.scratch.key.display()
    );
    assert!(ran.err.starts_with(&lead), "{ran:?}");

    let unsignable = r#"{"access_key_id": "bad\nid", "secret_access_key": "a-secret"}"#;
    std::fs::write(&files.scratch.key, unsignable).unwrap();
    std::fs::set_permissions(&files.scratch.key, Permissions::from_mode(0o600)).unwrap();
    let ran = verb(&["list", "--config", file.to_str().unwrap()]).await;
    assert_eq!(ran.code, status(1), "{ran:?}");
    assert!(
        ran.err
            .starts_with("tierstore outbox list: not a request: "),
        "{ran:?}"
    );
}

/// A node that cannot be reached, that takes the call and closes, or that takes it and never
/// answers fails the call, status 1, with what happened; one that answers 200 with a body that is
/// not the call's answer, or a status that is not 200 without an S3 error document, is refused with
/// that.
#[tokio::test]
async fn a_node_that_does_not_answer_the_call_fails_it_with_status_1() {
    let files = Files::new("outbox-verb-calls");
    let run = |at: SocketAddr, timeout: Duration| {
        let file = files.write(at, None);
        async move {
            let file = file.to_str().unwrap().to_owned();
            verb_within(&["list", "--config", &file], timeout).await
        }
    };
    let minute = Duration::from_secs(60);

    let dead = dead_addr();
    let ran = run(dead, minute).await;
    assert_eq!(ran.code, status(1), "{ran:?}");
    let lead = format!("tierstore outbox list: connecting to {dead}: ");
    assert!(ran.err.starts_with(&lead), "{ran:?}");

    let closing = mute(false).await;
    let ran = run(closing, minute).await;
    assert_eq!(ran.code, status(1), "{ran:?}");
    let lead = format!("tierstore outbox list: the call to {closing}: ");
    assert!(ran.err.starts_with(&lead), "{ran:?}");

    let silent = mute(true).await;
    let ran = run(silent, Duration::from_millis(20)).await;
    let said = format!("tierstore outbox list: no answer from {silent} within 20ms\n");
    let wanted = Ran {
        code: status(1),
        out: String::new(),
        err: said,
    };
    assert_eq!(ran, wanted);

    let garbled =
        fake("HTTP/1.1 200 OK\r\ncontent-length: 4\r\nconnection: close\r\n\r\nnope".to_owned())
            .await;
    let ran = run(garbled, minute).await;
    assert_eq!(ran.code, status(1), "{ran:?}");
    let lead = "tierstore outbox list: the node's answer is not what this call answers: ";
    assert!(ran.err.starts_with(lead), "{ran:?}");

    let plain = fake(
        "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            .to_owned(),
    )
    .await;
    let ran = run(plain, minute).await;
    let said = "tierstore outbox list: the node answered 500 Internal Server Error\n";
    let wanted = Ran {
        code: status(1),
        out: String::new(),
        err: said.to_owned(),
    };
    assert_eq!(ran, wanted);
}

/// A node that answers a list without the fields of a later release, or with fields this verb does
/// not know, is read all the same: what is missing is empty and what is more is ignored.
#[tokio::test]
async fn an_answer_with_fields_missing_or_unknown_is_read() {
    let files = Files::new("outbox-verb-fields");
    let body =
        r#"{"unpassed":2,"kept":[{"seq":4,"key":"k","why":"refused","later":1}],"future":true}"#;
    let length = body.len();
    let response =
        format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}");
    let at = fake(response).await;
    let file = files.write(at, None);
    let ran = verb(&["list", "--config", file.to_str().unwrap()]).await;
    let wanted = Ran {
        code: status(0),
        out: "kept\t4\trefused\tk\t\n".to_owned(),
        err: "outbox: 2 records not passed, 1 kept, 0 lost named\n".to_owned(),
    };
    assert_eq!(ran, wanted);
}

/// The lines of a list: the kept records, then the lost, each with its fields; `--conflicts` keeps
/// only the kept conflicts and no loss; the summary counts the records, and says how many more kept and
/// lost records the node cut from its lists, each only when there are some.
#[test]
fn the_lines_of_a_list_are_the_kept_then_the_lost() {
    let answer = json!({
        "unpassed": 5,
        "kept": [
            {"seq": 1, "key": "a", "why": "conflict", "detail": "other bytes"},
            {"seq": 2, "key": "b c", "why": "refused", "detail": "no"},
            {"seq": 3, "key": "d", "why": "read_back", "detail": "gone"},
        ],
        "more_kept": 2,
        "lost": [{"seq": 9, "key": "x", "why": "sync_failed"}],
        "more_lost": 4,
    });
    let listing: Listing = serde_json::from_value(answer).unwrap();
    let (out, summary) = lines(&listing, Only::All);
    let wanted = [
        "kept\t1\tconflict\ta\tother bytes",
        "kept\t2\trefused\tb c\tno",
        "kept\t3\tread_back\td\tgone",
        "lost\t9\tsync_failed\tx",
    ];
    assert_eq!(out, wanted);
    assert_eq!(
        summary,
        "outbox: 5 records not passed, 3 kept, 1 lost named, 2 more kept not named, 4 more lost not named"
    );
    let (out, summary) = lines(&listing, Only::Conflicts);
    assert_eq!(out, ["kept\t1\tconflict\ta\tother bytes"]);
    assert_eq!(
        summary,
        "outbox: 5 records not passed, 3 kept, 1 lost named, 2 more kept not named, 4 more lost not named"
    );
    let empty = Listing::default();
    let (out, summary) = lines(&empty, Only::All);
    assert!(out.is_empty());
    assert_eq!(
        summary,
        "outbox: 0 records not passed, 0 kept, 0 lost named"
    );
}

/// The words of a refusal are the status and, when the body is an S3 error document, its code and
/// message; any other body (text, an empty one, a document with no message) is the status alone.
#[test]
fn a_refusal_says_the_status_and_the_s3_error_it_came_with() {
    let xml = "<Error><Code>SlowDown</Code><Message>wait</Message></Error>";
    assert_eq!(
        refusal(StatusCode::SERVICE_UNAVAILABLE, xml.as_bytes()),
        "the node answered 503 Service Unavailable: SlowDown: wait"
    );
    for body in ["slow down", "", "<Error><Code>SlowDown</Code></Error>"] {
        assert_eq!(
            refusal(StatusCode::BAD_GATEWAY, body.as_bytes()),
            "the node answered 502 Bad Gateway"
        );
    }
}

/// The address a verb calls is the first of the node's addresses, a wildcard one as loopback; a
/// file with no address is refused naming it.
#[test]
fn the_address_called_is_the_first_one_on_loopback() {
    let path = std::path::Path::new("node.toml");
    let listen: Vec<SocketAddr> = vec![
        "0.0.0.0:9000".parse().unwrap(),
        "10.0.0.1:1".parse().unwrap(),
    ];
    assert_eq!(
        address(&listen, path),
        Ok("127.0.0.1:9000".parse().unwrap())
    );
    assert_eq!(
        address(&[], path),
        Err("node.toml: the file has no s3 interface".to_owned())
    );
}

/// A key or a text with a tab, a newline, a carriage return, a backslash or another control
/// character cannot forge a line or a field: the list, the refusal and `escaped` write each as an
/// escape, and a plain key is as it was.
#[test]
fn control_characters_in_keys_and_texts_are_escaped() {
    assert_eq!(escaped("wb/plain key"), "wb/plain key");
    assert_eq!(escaped("a\tb\nc\rd\\e\u{1}"), "a\\tb\\nc\\rd\\\\e\\u{1}");
    let answer = json!({
        "unpassed": 1,
        "kept": [{"seq": 1, "key": "k\n1\tx", "why": "refused", "detail": "no\nkept\t2"}],
        "lost": [{"seq": 9, "key": "l\nlost\t8", "why": "dropped"}],
    });
    let listing: Listing = serde_json::from_value(answer).unwrap();
    let (out, _) = lines(&listing, Only::All);
    assert_eq!(
        out,
        [
            "kept\t1\trefused\tk\\n1\\tx\tno\\nkept\\t2",
            "lost\t9\tdropped\tl\\nlost\\t8"
        ]
    );
    let xml = "<Error><Code>A\tB</Code><Message>x\ny</Message></Error>";
    assert_eq!(
        refusal(StatusCode::BAD_REQUEST, xml.as_bytes()),
        "the node answered 400 Bad Request: A\\tB: x\\ny"
    );
}

/// A node served on a loopback port whose keys under `wb/` are claimed a segment below it, and
/// which holds `wb/t1/` at generation 2. Its claim objects, its copies and its `HEAD`s are in the
/// one store, the rig's upstream. The clock of its claims is the one given back.
async fn claiming(name: &str) -> (Live, Arc<Mono>) {
    let rig = CacheRig::writing(name);
    let store: Arc<dyn Backend> = rig.tamper.clone();
    let boot = Arc::new(Mono::new());
    let clock: Arc<dyn Clock> = boot.clone();
    let change = |settings: &mut OutboxSettings| {
        settings.open[0].claim_segments = NonZeroU32::new(1);
        settings.node = "node-a".to_owned();
    };
    let node = Node::claiming(rig, Arc::new(Never), change, Some((store, clock)));
    let claims = node.outbox.claims();
    claims.claim("wb/t1/", Asked::At(2), MINUTE).await.unwrap();
    (Live::of(name, node).await, boot)
}

/// Writes `key` to the node's upstream as another node does, at `generation`.
async fn written_at(node: &Node, key: &str, bytes: &'static [u8], generation: u64) {
    let body = futures::stream::iter([Ok(Bytes::from_static(bytes))]).boxed();
    let condition = PutCondition::Absent;
    let put = node
        .rig
        .tamper
        .put_stream_generation(key, None, body, condition, generation);
    put.await.unwrap();
}

/// What a call of `path` answers, as JSON.
async fn json_of(node: &Node, method: &str, path: &str) -> Value {
    let reply = node.call(method, path, b"").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

/// A create-only record of N's at `disk`, whose key another node claimed the next generation of
/// and wrote other bytes under, is kept as a conflict when its copy lands (5.1): it is tried
/// once and never retried (the copier counts no failed attempt, and the upstream had one put of
/// the key), the store keeps the other bytes, the list call and `list --conflicts` name it, and
/// `list --fenced` does not.
#[tokio::test]
async fn a_create_only_copy_after_a_move_that_finds_other_bytes_is_a_kept_conflict() {
    let (live, boot) = claiming("outbox-verb-moved-conflict").await;
    let node = &live.node;
    let (store, clock): (Arc<dyn Backend>, Arc<dyn Clock>) = (node.rig.tamper.clone(), boot);
    let other = Claims::new("node-b".to_owned(), Some("state/".to_owned()), store, clock);
    assert_eq!(
        other.claim("wb/t1/", Asked::At(3), MINUTE).await.unwrap(),
        3
    );
    written_at(node, "wb/t1/seg", b"other", 3).await;
    let reply = node.put("wb/t1/seg", &[DISK, CREATE], b"mine").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk", "N's claim is live");
    wait_until("the record is kept", || node.outbox.kept().len() == 1).await;
    let kept = node.outbox.kept();
    assert_eq!(kept[0].why, Kept::Conflict);
    let seq = kept[0].seq.0;
    let counts = node.outbox.copier().counts();
    assert_eq!(counts.failed_attempts, 0, "kept, not retried");
    assert_eq!(counts.failures.iter().sum::<u64>(), 1);
    assert_eq!(node.rig.calls_on(Op::Put, "wb/t1/seg"), 1, "one attempt");
    let upstream = node.rig.tamper.memory.get("wb/t1/seg", None).await;
    assert_eq!(upstream.unwrap(), "other");

    let words = "a create-only copy found other bytes under its key upstream";
    let listed = json_of(node, "GET", LIST).await;
    let entry = json!({"seq": seq, "key": "wb/t1/seg", "why": "conflict", "detail": words});
    assert_eq!(listed["kept"], json!([entry]));
    assert_eq!(listed["lost"], json!([]));
    let line = format!("kept\t{seq}\tconflict\twb/t1/seg\t{words}\n");
    let summary = "outbox: 1 records not passed, 1 kept, 0 lost named\n";
    let ran = verb(&live.words(&["list", "--conflicts"])).await;
    let wanted = Ran {
        code: status(0),
        out: line,
        err: summary.to_owned(),
    };
    assert_eq!(ran, wanted);
    let ran = verb(&live.words(&["list", "--fenced"])).await;
    let wanted = Ran {
        code: status(0),
        out: String::new(),
        err: summary.to_owned(),
    };
    assert_eq!(ran, wanted);
    live.end().await;
}

/// A node whose plain put meets an object of the next generation (5.2, 5.3): the put is not
/// copied and the store keeps the other bytes; the key is not served from the outbox (a GET is the
/// upstream's); it is named in the lost list as `fenced` and counted in the lost counter; the
/// claim ends (the claims call shows the generation that superseded it, a renewal is refused, and
/// a put asking `disk` is answered `hot`); `list --fenced` shows only it; and `drop` removes it,
/// counts nothing more, and moves the floor past it.
#[tokio::test]
async fn a_superseded_nodes_fenced_records_are_named() {
    let (live, _boot) = claiming("outbox-verb-fenced").await;
    let node = &live.node;
    written_at(node, "wb/t1/k", b"newer", 3).await;
    let reply = node.put("wb/t1/k", &[DISK], b"older").await;
    assert_eq!(reply.header("x-tierstore-ack"), "disk");
    wait_until("the record is fenced", || node.outbox.kept().len() == 1).await;
    let seq = node.outbox.kept()[0].seq.0;
    let upstream = node.rig.tamper.memory.get("wb/t1/k", None).await;
    assert_eq!(upstream.unwrap(), "newer", "not copied");
    assert!(node.outbox.lookup("wb/t1/k").is_none(), "not served");
    let uri = format!("/{BUCKET}/wb/t1/k");
    let got = node.answer(sign(&node.config, "GET", &uri, &[], b"")).await;
    assert_eq!((got.status, got.body.as_str()), (StatusCode::OK, "newer"));
    let lost = LostRecord {
        seq,
        key: "wb/t1/k".to_owned(),
        why: LostWhy::Fenced,
    };
    assert_eq!(node.outbox.view(10).lost, [lost]);
    let metrics = node.outbox.metrics();
    assert_eq!(metrics.lost[LostWhy::Fenced as usize], 1);
    assert_eq!(metrics.kept_records, 1);

    let words = "an object of generation 3 is upstream, above the record's generation 2: it is not copied or read";
    let listed = json_of(node, "GET", LIST).await;
    let entry = json!({"seq": seq, "key": "wb/t1/k", "why": "fenced", "detail": words});
    assert_eq!(listed["kept"], json!([entry]));
    let loss = json!({"seq": seq, "key": "wb/t1/k", "why": "fenced"});
    assert_eq!(listed["lost"], json!([loss]));
    assert_eq!(listed["unpassed"], 1);
    let line = format!("kept\t{seq}\tfenced\twb/t1/k\t{words}\n");
    let summary = "outbox: 1 records not passed, 1 kept, 1 lost named\n";
    let ran = verb(&live.words(&["list", "--fenced"])).await;
    let wanted = Ran {
        code: status(0),
        out: line.clone(),
        err: summary.to_owned(),
    };
    assert_eq!(ran, wanted);
    let ran = verb(&live.words(&["list"])).await;
    let both = format!("{line}lost\t{seq}\tfenced\twb/t1/k\n");
    let wanted = Ran {
        code: status(0),
        out: both,
        err: summary.to_owned(),
    };
    assert_eq!(ran, wanted);
    let ran = verb(&live.words(&["list", "--conflicts"])).await;
    let wanted = Ran {
        code: status(0),
        out: String::new(),
        err: summary.to_owned(),
    };
    assert_eq!(ran, wanted);

    let claims = json_of(node, "GET", "/_tierstore/v1/claims/wb/t1/").await;
    let shown = json!({
        "prefix": "wb/t1/", "state": "released", "generation": 2, "unpassed": 1, "superseded": 3,
    });
    assert_eq!(claims, shown);
    let renew = json!({"prefix": "wb/t1/", "generation": 2, "valid_for_ms": MINUTE});
    let renewed = node.call("POST", RENEW, renew.to_string().as_bytes()).await;
    assert_eq!(renewed.status, StatusCode::CONFLICT, "{}", renewed.body);
    let through = node.put("wb/t1/z", &[DISK], b"through").await;
    assert_eq!(through.header("x-tierstore-ack"), "hot");

    let number = seq.to_string();
    let ran = verb(&live.words(&["drop", &number])).await;
    let said = format!(
        "dropped record {seq} of wb/t1/k (kept as fenced); it was counted lost when it was fenced\n"
    );
    let wanted = Ran {
        code: status(0),
        out: said,
        err: String::new(),
    };
    assert_eq!(ran, wanted);
    let counted = node.outbox.metrics().lost;
    assert_eq!(counted[LostWhy::Fenced as usize], 1);
    assert_eq!(counted[LostWhy::Dropped as usize], 0, "not counted again");
    assert_eq!(node.outbox.unpassed(), 0);
    wait_until("the floor moved", || node.outbox.floor() > seq).await;
    let ran = verb(&live.words(&["list"])).await;
    let wanted = Ran {
        code: status(0),
        out: format!("lost\t{seq}\tfenced\twb/t1/k\n"),
        err: "outbox: 0 records not passed, 0 kept, 1 lost named\n".to_owned(),
    };
    assert_eq!(ran, wanted);
    live.end().await;
}

/// `--fenced` and `--conflicts` are not given together: the verb is status 2 and runs no call.
#[tokio::test]
async fn fenced_and_conflicts_are_not_given_together() {
    let ran = verb(&["list", "--fenced", "--conflicts"]).await;
    assert_eq!(ran.code, status(2));
    assert!(ran.out.is_empty(), "{ran:?}");
    assert!(ran.err.contains("--fenced"), "{ran:?}");
}

/// `--fenced` keeps only the fenced kept records, and no loss, as `--conflicts` keeps only the
/// conflicts: the other kept records and the lost ones are left out of the lines, and the summary
/// still counts them.
#[test]
fn the_fenced_lines_of_a_list_are_the_fenced_kept_records() {
    let answer = json!({
        "unpassed": 3,
        "kept": [
            {"seq": 1, "key": "a", "why": "conflict", "detail": "other bytes"},
            {"seq": 2, "key": "b", "why": "fenced", "detail": "newer"},
        ],
        "lost": [{"seq": 2, "key": "b", "why": "fenced"}],
    });
    let listing: Listing = serde_json::from_value(answer).unwrap();
    let (out, summary) = lines(&listing, Only::Fenced);
    assert_eq!(out, ["kept\t2\tfenced\tb\tnewer"]);
    assert_eq!(
        summary,
        "outbox: 3 records not passed, 2 kept, 1 lost named"
    );
}
