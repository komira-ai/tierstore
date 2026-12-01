//! The streamed put of the directory backend in two steps: the body is written to a temporary
//! file that no read, head or listing finds, and the publication links it to the name. And the
//! answer of a streamed put, which carries the tag a head then gives.

use bytes::Bytes;
use futures::{StreamExt, stream};
use sha2::{Digest, Sha256};
use tierstore_testkit::dir::TestDir;

use crate::{Backend, DirBackend, Error, PartBody, PutAnswer};

use super::TAG_LEN;

fn backend() -> (TestDir, DirBackend) {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-dirstage");
    let backend = DirBackend::open(dir.path()).unwrap();
    (dir, backend)
}

/// A body of the chunks `parts`.
fn chunks(parts: &[&'static str]) -> PartBody<'static> {
    let items: Vec<Result<Bytes, Error>> = parts
        .iter()
        .map(|part| Ok(Bytes::from_static(part.as_bytes())))
        .collect();
    stream::iter(items).boxed()
}

/// The names of the temporary files in the root.
fn temps(dir: &TestDir) -> Vec<String> {
    let names = std::fs::read_dir(dir.path()).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned());
    names.filter(|name| name.starts_with(".tmp-")).collect()
}

fn tag_of(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Asserts that a streamed put answers with the tag that a head of the object then gives, the
/// SHA-256 of the body, and no time, so that the S3 front needs no head after the write. It would
/// catch a backend that answers nothing (the front then asks the hot tier again) or a tag that is
/// not the one a head gives.
#[tokio::test]
async fn a_streamed_put_answers_the_tag_its_head_then_gives() {
    let (_dir, backend) = backend();
    let answer = backend
        .put_stream_answered("k", Some(6), chunks(&["abc", "def"]), false)
        .await
        .unwrap();
    let head = backend.head("k").await.unwrap();
    let expected = PutAnswer {
        tag: tag_of(b"abcdef"),
        modified: None,
    };
    assert_eq!(answer, Some(expected));
    assert_eq!(head.tag, tag_of(b"abcdef"));
    assert_eq!(head.size, 6);
}

/// Asserts that a staged body is written whole and synced to one temporary file that no head,
/// read or listing finds, and that the publication makes it the object with the tag of its
/// bytes and leaves no temporary file. It would catch a stage that links the name early (a head
/// would find it before the publication), or a publication that leaves the file behind.
#[tokio::test]
async fn a_staged_body_is_found_by_no_read_until_it_is_published() {
    let (dir, backend) = backend();
    let staged = backend
        .stage_stream("k", Some(9), chunks(&["one", "two", "six"]), false)
        .await
        .unwrap();
    assert_eq!(
        backend.head("k").await,
        Err(Error::NotFound("k".to_owned()))
    );
    assert_eq!(
        backend.get("k", None).await,
        Err(Error::NotFound("k".to_owned()))
    );
    assert!(backend.list("").await.unwrap().is_empty());
    let written = temps(&dir);
    assert_eq!(written.len(), 1);
    let file = std::fs::read(dir.path().join(&written[0])).unwrap();
    assert_eq!(file.len(), TAG_LEN + 9);
    assert_eq!(hex::encode(&file[..TAG_LEN]), tag_of(b"onetwosix"));

    let answer = staged.publish().await.unwrap().unwrap();
    assert_eq!(answer.tag, tag_of(b"onetwosix"));
    assert_eq!(backend.head("k").await.unwrap().tag, answer.tag);
    assert_eq!(backend.get("k", None).await.unwrap(), "onetwosix");
    assert_eq!(temps(&dir), Vec::<String>::new());
}

/// Asserts that a staged put that is dropped instead of published makes no object and leaves no
/// temporary file: what a put refused by the check of the tiers does with its body.
#[tokio::test]
async fn a_staged_put_that_is_dropped_leaves_nothing() {
    let (dir, backend) = backend();
    let staged = backend
        .stage_stream("k", Some(3), chunks(&["abc"]), false)
        .await
        .unwrap();
    assert_eq!(temps(&dir).len(), 1);
    drop(staged);
    assert_eq!(temps(&dir), Vec::<String>::new());
    assert_eq!(
        backend.head("k").await,
        Err(Error::NotFound("k".to_owned()))
    );
}

/// Asserts that the publication of a staged put of a key that was taken meanwhile is refused as
/// a create-only put is, leaves the object there as it was and removes the temporary file.
#[tokio::test]
async fn a_staged_put_of_a_key_taken_meanwhile_is_refused_when_published() {
    let (dir, backend) = backend();
    let staged = backend
        .stage_stream("k", Some(3), chunks(&["new"]), false)
        .await
        .unwrap();
    backend.put("k", Bytes::from_static(b"old")).await.unwrap();
    let published = staged.publish().await;
    assert_eq!(published, Err(Error::AlreadyExists("k".to_owned())));
    assert_eq!(backend.get("k", None).await.unwrap(), "old");
    assert_eq!(temps(&dir), Vec::<String>::new());
}

/// Asserts that a body that ends with an error stages nothing: the error is the answer, and no
/// temporary file is left, whether the error comes first or after a chunk was written.
#[tokio::test]
async fn a_body_that_fails_stages_nothing() {
    let (dir, backend) = backend();
    let broken = || Error::Other("the client went away".to_owned());
    let first: PartBody<'static> = stream::iter(vec![Err(broken())]).boxed();
    let staged = backend.stage_stream("k", None, first, false).await;
    assert_eq!(staged.err(), Some(broken()));
    let items = vec![Ok(Bytes::from_static(b"abc")), Err(broken())];
    let later: PartBody<'static> = stream::iter(items).boxed();
    let staged = backend.stage_stream("k", None, later, false).await;
    assert_eq!(staged.err(), Some(broken()));
    assert_eq!(temps(&dir), Vec::<String>::new());
    assert_eq!(
        backend.head("k").await,
        Err(Error::NotFound("k".to_owned()))
    );
}

/// Asserts that an empty body is staged and published as an empty object with the tag of no
/// bytes.
#[tokio::test]
async fn an_empty_body_is_published_as_an_empty_object() {
    let (_dir, backend) = backend();
    let empty: PartBody<'static> = stream::iter(Vec::new()).boxed();
    let staged = backend.stage_stream("k", Some(0), empty, false).await;
    let answer = staged.unwrap().publish().await.unwrap().unwrap();
    assert_eq!(answer.tag, tag_of(b""));
    let head = backend.head("k").await.unwrap();
    assert_eq!((head.size, head.tag), (0, tag_of(b"")));
}

/// Asserts that a key that cannot be stored is refused when it is staged, before the body is
/// read, and that a temporary file that cannot be made is an error that leaves nothing.
#[tokio::test]
async fn a_stage_that_cannot_write_is_refused() {
    let (dir, backend) = backend();
    let refused = backend.stage_stream("", None, chunks(&["x"]), false).await;
    assert_eq!(refused.err(), Some(Error::InvalidKey(String::new())));

    let gone = dir.path().join("gone");
    let missing = DirBackend::open(&gone).unwrap();
    std::fs::remove_dir_all(&gone).unwrap();
    let failed = missing.stage_stream("k", None, chunks(&["x"]), false).await;
    let failed = failed.err();
    assert!(matches!(failed, Some(Error::Other(_))), "{failed:?}");
}

/// Asserts that a key with a hashed file name (its encoded name is over 255 bytes) is staged and
/// published with its key behind the tag, so that a head finds it.
#[tokio::test]
async fn a_long_key_is_staged_and_published() {
    let (_dir, backend) = backend();
    let key = "x".repeat(300);
    let staged = backend
        .stage_stream(&key, Some(1), chunks(&["v"]), false)
        .await;
    staged.unwrap().publish().await.unwrap();
    assert_eq!(backend.get(&key, None).await.unwrap(), "v");
}

/// Asserts that a staged put dropped halfway, while it waits for the next chunk of its body after
/// it made the temporary file and wrote the first, leaves no temporary file and no object: what a
/// put whose client went away, or whose check refused it, does with what it wrote.
#[tokio::test]
async fn a_staged_put_dropped_halfway_leaves_no_file() {
    let (dir, backend) = backend();
    let backend = std::sync::Arc::new(backend);
    let (asked, waiting) = tokio::sync::oneshot::channel::<()>();
    let mut asked = Some(asked);
    let first = stream::iter(vec![Ok(Bytes::from_static(b"abc"))]);
    // After the first chunk, the body says it was asked for more and never gives it.
    let rest = stream::poll_fn(move |_| {
        if let Some(asked) = asked.take() {
            let _ = asked.send(());
        }
        std::task::Poll::<Option<Result<Bytes, Error>>>::Pending
    });
    let body: PartBody<'static> = first.chain(rest).boxed();
    let staging = std::sync::Arc::clone(&backend);
    let task =
        tokio::spawn(async move { staging.stage_stream("k", None, body, false).await.map(drop) });
    waiting.await.unwrap();
    assert_eq!(temps(&dir).len(), 1);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(temps(&dir), Vec::<String>::new());
    assert_eq!(
        backend.head("k").await,
        Err(Error::NotFound("k".to_owned()))
    );
}

/// Asserts that a replacement of a held body, which now writes its temporary file before it takes
/// the locks, removes that file when the tag does not match or the key has no object, and leaves
/// the object as it was.
#[tokio::test]
async fn a_replacement_that_is_refused_leaves_no_file() {
    let (dir, backend) = backend();
    backend.put("k", Bytes::from_static(b"old")).await.unwrap();
    let stale = backend
        .put_if_match("k", Bytes::from_static(b"new"), "00")
        .await;
    assert_eq!(stale, Err(Error::PreconditionFailed("k".to_owned())));
    let missing = backend
        .put_if_match("m", Bytes::from_static(b"new"), "00")
        .await;
    assert_eq!(missing, Err(Error::NotFound("m".to_owned())));
    assert_eq!(backend.get("k", None).await.unwrap(), "old");
    assert_eq!(temps(&dir), Vec::<String>::new());
}
