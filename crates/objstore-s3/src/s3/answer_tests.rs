//! The caps of the answers the client reads whole (`answer.rs`), against a scripted store on
//! loopback: for each kind of answer, one at its cap is read and one a byte over is refused with
//! the typed error and counted, whether the store states the length or sends the body in
//! chunks; and the body of an error answer is cut at its cap, not refused.
//!
//! The caps are lowered to [`CAP`] bytes with `Answers::set_limit`, so a body at the cap is
//! small; the caps themselves are checked in [`the_caps_are_the_documented_sizes`], and one
//! kind is read at its real cap.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::tests::config;
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The cap the tests set for every kind.
const CAP: u64 = 2000;

/// How the store frames the body of an answer.
#[derive(Clone, Copy)]
enum Framing {
    /// A `Content-Length` and the body.
    Length,
    /// Pieces of 512 bytes with no length.
    Chunked,
    /// A `Content-Length` of this many bytes, then nothing, and the connection stays open.
    HeadOnly(u64),
}

/// What the scripted store answers.
#[derive(Clone)]
struct Reply {
    status: &'static str,
    framing: Framing,
    body: Vec<u8>,
}

fn reply(framing: Framing, body: Vec<u8>) -> Reply {
    Reply {
        status: "200 OK",
        framing,
        body,
    }
}

/// A store on an ephemeral loopback port that answers its connections with `replies` in order
/// (the last one for every connection after), each on a connection of its own, and the count of
/// the requests it read.
async fn serve(replies: Vec<Reply>) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&requests);
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let nth = count.fetch_add(1, Ordering::SeqCst);
            let reply = replies[nth.min(replies.len() - 1)].clone();
            tokio::spawn(answer(sock, reply));
        }
    });
    (endpoint, requests)
}

/// Reads one request from `sock` and answers it as `reply` says; a client that goes away
/// before it has all of the answer is not an error here.
async fn answer(mut sock: tokio::net::TcpStream, reply: Reply) {
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        match sock.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => seen.extend_from_slice(&buf[..n]),
        }
        if let Some(i) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&seen[..head_end]).to_ascii_lowercase();
    let wanted = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while seen.len() < head_end + wanted {
        match sock.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => seen.extend_from_slice(&buf[..n]),
        }
    }
    let status = reply.status;
    let _ = match reply.framing {
        Framing::Length => {
            let head = format!(
                "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
                reply.body.len()
            );
            let _ = sock.write_all(head.as_bytes()).await;
            sock.write_all(&reply.body).await
        }
        Framing::Chunked => {
            let head = format!(
                "HTTP/1.1 {status}\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n"
            );
            let _ = sock.write_all(head.as_bytes()).await;
            for piece in reply.body.chunks(512) {
                let framed = [
                    format!("{:x}\r\n", piece.len()).as_bytes(),
                    piece,
                    b"\r\n".as_slice(),
                ]
                .concat();
                if sock.write_all(&framed).await.is_err() {
                    return;
                }
            }
            sock.write_all(b"0\r\n\r\n").await
        }
        Framing::HeadOnly(length) => {
            let head = format!(
                "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {length}\r\n\r\n"
            );
            let _ = sock.write_all(head.as_bytes()).await;
            std::future::pending::<()>().await;
            Ok(())
        }
    };
    let _ = sock.shutdown().await;
}

/// A store at `endpoint` with every cap at [`CAP`].
fn capped(endpoint: &str) -> S3Store {
    let store = S3Store::new(config(endpoint, "test-bucket")).unwrap();
    for kind in AnswerKind::ALL {
        store.conn.answers.set_limit(kind, CAP);
    }
    store
}

/// `doc` followed by spaces, `len` bytes in all (a document may end in white space).
fn padded(doc: &str, len: u64) -> Vec<u8> {
    let mut body = doc.as_bytes().to_vec();
    assert!(body.len() as u64 <= len, "{doc} is longer than {len}");
    body.resize(len as usize, b' ');
    body
}

/// A valid answer of `kind`, `len` bytes long.
fn answer_of(kind: AnswerKind, len: u64) -> Vec<u8> {
    let doc = match kind {
        AnswerKind::List => "<ListBucketResult></ListBucketResult>",
        AnswerKind::Parts => "<ListPartsResult></ListPartsResult>",
        AnswerKind::Uploads => "<ListMultipartUploadsResult></ListMultipartUploadsResult>",
        AnswerKind::Create => {
            "<InitiateMultipartUploadResult><UploadId>u1</UploadId></InitiateMultipartUploadResult>"
        }
        AnswerKind::Complete => {
            "<CompleteMultipartUploadResult><ETag>\"e-1\"</ETag></CompleteMultipartUploadResult>"
        }
        AnswerKind::Copy => "<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>",
        AnswerKind::Object => "",
    };
    if kind == AnswerKind::Object {
        return vec![b'o'; len as usize];
    }
    padded(doc, len)
}

/// Makes the call whose answer is of `kind`, and gives how it ended.
async fn call(store: &S3Store, kind: AnswerKind) -> Result<(), ObjectStoreError> {
    let key = ObjectKey::new("k").unwrap();
    match kind {
        AnswerKind::List => {
            let prefix = KeyPrefix::new("").unwrap();
            store.list(&prefix, None, PageSize::MAX).await.map(|_| ())
        }
        AnswerKind::Parts => store
            .list_parts(&key, "u1", None, PageSize::MAX)
            .await
            .map(|_| ()),
        AnswerKind::Uploads => {
            let prefix = KeyPrefix::new("").unwrap();
            let uploads = store.list_multipart_uploads(&prefix, None, PageSize::MAX);
            uploads.await.map(|_| ())
        }
        AnswerKind::Create => store.create_multipart(&key).await.map(|_| ()),
        AnswerKind::Complete => {
            let parts = [(1, "\"e\"".to_owned())];
            store
                .complete_multipart(&key, "u1", &parts)
                .await
                .map(|_| ())
        }
        AnswerKind::Copy => {
            let conditions = CopyConditions::default();
            let source = CopySource {
                key: &key,
                size: 1,
                conditions: &conditions,
            };
            store.copy_object(&source, &key).await.map(|_| ())
        }
        AnswerKind::Object => store.get_all(&key).await.map(|_| ()),
    }
}

/// Asserts that `error` is the refusal of an answer of `kind` at `limit`.
fn assert_refused(error: &ObjectStoreError, kind: AnswerKind, limit: u64) {
    match error {
        ObjectStoreError::AnswerTooLarge {
            kind: named,
            limit: at,
        } => {
            assert_eq!((*named, *at), (kind.name(), limit), "{error}");
        }
        other => panic!("expected AnswerTooLarge for {kind:?}, got {other:?}"),
    }
}

/// Asserts that only `kind` has refusals, and `count` of them.
fn assert_counted(store: &S3Store, kind: AnswerKind, count: u64) {
    let refused = store.refused_answers();
    for other in AnswerKind::ALL {
        let expected = if other == kind { count } else { 0 };
        assert_eq!(refused.of(other), expected, "{other:?}");
    }
}

/// Asserts that, for every kind of answer and with the store stating the length of the body or
/// not, an answer of exactly the cap is read, and one a byte over is refused with the typed
/// error naming its kind and cap, counted under its kind alone, and not sent again.
#[tokio::test]
async fn an_answer_at_its_cap_is_read_and_one_byte_over_is_refused_and_counted() {
    for kind in AnswerKind::ALL {
        for framing in [Framing::Length, Framing::Chunked] {
            let (endpoint, _) = serve(vec![reply(framing, answer_of(kind, CAP))]).await;
            let store = capped(&endpoint);
            call(&store, kind).await.unwrap();
            assert_counted(&store, kind, 0);

            let (endpoint, requests) = serve(vec![reply(framing, answer_of(kind, CAP + 1))]).await;
            let store = capped(&endpoint);
            let error = call(&store, kind).await.unwrap_err();
            assert_refused(&error, kind, CAP);
            assert_counted(&store, kind, 1);
            assert_eq!(requests.load(Ordering::SeqCst), 1, "{kind:?} was resent");
        }
    }
}

/// Asserts that an answer whose `Content-Length` is past the cap is refused as soon as its head
/// is read, whatever follows: the store sends the head and then nothing, and the refusal is the
/// typed error, not a stall of the read.
#[tokio::test]
async fn a_stated_length_over_the_cap_is_refused_before_any_of_the_body_is_read() {
    for kind in AnswerKind::ALL {
        let head = Reply {
            status: "200 OK",
            framing: Framing::HeadOnly(CAP + 1),
            body: Vec::new(),
        };
        let (endpoint, _) = serve(vec![head]).await;
        let store = capped(&endpoint);
        let error = call(&store, kind).await.unwrap_err();
        assert_refused(&error, kind, CAP);
        assert_counted(&store, kind, 1);
    }
}

/// Asserts that a refusal leaves the store as it was: the next answer, at the cap, is read, the
/// count stays at the one refusal, and a second answer over the cap is the second refusal.
#[tokio::test]
async fn a_refused_answer_is_followed_by_one_that_fits() {
    let kind = AnswerKind::Create;
    let replies = vec![
        reply(Framing::Length, answer_of(kind, CAP + 1)),
        reply(Framing::Length, answer_of(kind, CAP)),
        reply(Framing::Chunked, answer_of(kind, CAP + 1)),
    ];
    let (endpoint, _) = serve(replies).await;
    let store = capped(&endpoint);
    assert_refused(&call(&store, kind).await.unwrap_err(), kind, CAP);
    call(&store, kind).await.unwrap();
    assert_counted(&store, kind, 1);
    assert_refused(&call(&store, kind).await.unwrap_err(), kind, CAP);
    assert_counted(&store, kind, 2);
}

/// Asserts that an error answer is read for its message and not refused for its size: a body
/// of twice [`ERROR_BODY_MAX`] that is an S3 error followed by white space gives that error's
/// status and code, whether the store states its length or not, and counts no refusal.
#[tokio::test]
async fn an_error_body_over_its_cap_is_cut_and_still_names_the_error() {
    let doc = "<Error><Code>SlowDown</Code><Message>slow</Message></Error>";
    for framing in [Framing::Length, Framing::Chunked] {
        let body = padded(doc, 2 * ERROR_BODY_MAX as u64);
        let (endpoint, _) = serve(vec![Reply {
            status: "503 Slow Down",
            framing,
            body,
        }])
        .await;
        let store = capped(&endpoint);
        let error = call(&store, AnswerKind::Create).await.unwrap_err();
        match error {
            ObjectStoreError::Service {
                status,
                code,
                message,
            } => assert_eq!(
                (status, code.as_str(), message.as_str()),
                (503, "SlowDown", "slow")
            ),
            other => panic!("expected Service, got {other:?}"),
        }
        assert_eq!(store.refused_answers(), RefusedAnswers::default());
    }
}

/// Asserts that an error body that is no S3 error and is larger than its cap is cut before it is
/// read into the message: the message is the first 200 characters of the cut body, and the
/// error is the store's status, not a refusal.
#[tokio::test]
async fn an_error_body_that_is_not_xml_is_cut_to_a_message() {
    let (endpoint, _) = serve(vec![Reply {
        status: "502 Bad Gateway",
        framing: Framing::Chunked,
        body: vec![b'x'; 4 * ERROR_BODY_MAX],
    }])
    .await;
    let store = capped(&endpoint);
    let error = call(&store, AnswerKind::Object).await.unwrap_err();
    match error {
        ObjectStoreError::Service {
            status, message, ..
        } => assert_eq!((status, message), (502, "x".repeat(200))),
        other => panic!("expected Service, got {other:?}"),
    }
    assert_eq!(store.refused_answers(), RefusedAnswers::default());
}

/// Asserts the caps and their names: the documented sizes, one name per kind, and the count of
/// a store that has refused nothing.
#[test]
fn the_caps_are_the_documented_sizes() {
    let limits = AnswerKind::ALL.map(AnswerKind::limit);
    let mib = 1u64 << 20;
    assert_eq!(
        limits,
        [16 * mib, 16 * mib, 16 * mib, mib, mib, mib, 256 * mib]
    );
    assert_eq!(ERROR_BODY_MAX, 64 * 1024);
    let names = AnswerKind::ALL.map(AnswerKind::name);
    assert_eq!(
        names,
        [
            "list", "parts", "uploads", "create", "complete", "copy", "object"
        ]
    );
    let store = S3Store::new(config("http://127.0.0.1:9", "test-bucket")).unwrap();
    assert_eq!(store.refused_answers(), RefusedAnswers::default());
    for kind in AnswerKind::ALL {
        assert_eq!(store.conn.answers.limit(kind), kind.limit());
    }
}

/// Asserts the cap as shipped, with no lowering: a CreateMultipartUpload answer of 1 MiB is read
/// and one of a byte more is refused naming that cap.
#[tokio::test]
async fn a_small_answer_is_read_up_to_one_mib_and_refused_past_it() {
    let kind = AnswerKind::Create;
    let (endpoint, _) = serve(vec![reply(
        Framing::Length,
        answer_of(kind, SMALL_ANSWER_MAX),
    )])
    .await;
    let store = S3Store::new(config(&endpoint, "test-bucket")).unwrap();
    call(&store, kind).await.unwrap();
    assert_counted(&store, kind, 0);

    let over = answer_of(kind, SMALL_ANSWER_MAX + 1);
    let (endpoint, _) = serve(vec![reply(Framing::Chunked, over)]).await;
    let store = S3Store::new(config(&endpoint, "test-bucket")).unwrap();
    let error = call(&store, kind).await.unwrap_err();
    assert_refused(&error, kind, SMALL_ANSWER_MAX);
    assert_counted(&store, kind, 1);
}
