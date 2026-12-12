//! The verb `tierstore outbox list` and `drop` against a node served on a loopback port, and
//! against nodes that answer otherwise: what they print, the status they exit with, the node
//! files they refuse and the calls that fail.

use std::fs::Permissions;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tierstore_testkit::port::dead_addr;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::{Listing, address, escaped, lines, refusal};
use crate::server::config_testing::GOLDEN;
use crate::server::local_cache::testing::{Rig as CacheRig, wait_until};
use crate::server::ops::outbox_calls::testing::{CREATE, DISK, Node};
use crate::server::outbox::node::LostWhy;
use crate::server::testing::Never;
use crate::server::verbs::outbox_testing::{Files, Ran, verb, verb_within};
use crate::server::verbs::testing::status;
use hyper::StatusCode;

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
    let (out, summary) = lines(&listing, false);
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
    let (out, summary) = lines(&listing, true);
    assert_eq!(out, ["kept\t1\tconflict\ta\tother bytes"]);
    assert_eq!(
        summary,
        "outbox: 5 records not passed, 3 kept, 1 lost named, 2 more kept not named, 4 more lost not named"
    );
    let empty = Listing::default();
    let (out, summary) = lines(&empty, false);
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
    let (out, _) = lines(&listing, false);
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
