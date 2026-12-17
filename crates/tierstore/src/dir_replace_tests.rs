//! The plain put of the directory backend ([`Backend::put_stream_replacing`], S3's `PUT` with no
//! condition) and its completion of an upload with no condition
//! ([`Backend::complete_upload_replacing`]): each makes a key that has no object and replaces one
//! that has, with no temporary file left; a body or a part that fails changes nothing; and the
//! conditional writes keep their meaning beside them. The plain put's sync is in
//! `dir_sync_tests`, its lock between processes in `dir_entries_tests`.

use std::path::Path;

use bytes::Bytes;
use futures::{StreamExt, stream};
use tierstore_testkit::dir::TestDir;
use tokio::sync::oneshot;

use crate::{Backend, DirBackend, Error, PartBody, PutAnswer, PutClaim};

use super::entries::DIR;
use super::{TAG_LEN, encode, sha256};

fn backend() -> (TestDir, DirBackend) {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-dir-replace");
    let backend = DirBackend::open(dir.path()).unwrap();
    (dir, backend)
}

fn body(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

/// A body of these pieces.
fn pieces(texts: &[&'static str]) -> PartBody<'static> {
    let items: Vec<Result<Bytes, Error>> = texts.iter().map(|text| Ok(body(text))).collect();
    stream::iter(items).boxed()
}

/// The sorted names of the files in a directory.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A plain put of `key` with the body of `texts`.
async fn plain(
    backend: &DirBackend,
    key: &str,
    texts: &[&'static str],
) -> Result<Option<PutAnswer>, Error> {
    let claim = PutClaim::default();
    backend
        .put_stream_replacing(key, None, pieces(texts), &claim)
        .await
}

/// The answer a plain put of `text` gives: the SHA-256 of the body, and no time.
fn answer(text: &str) -> Option<PutAnswer> {
    Some(PutAnswer {
        tag: hex::encode(sha256(text.as_bytes())),
        modified: None,
    })
}

/// Asserts that a plain put of a key with no object makes it, and a second and a third plain put
/// of the key replace it, a body of two pieces included: each answer has the tag a head then gives,
/// a get gives the last body, and the root holds the one file of the key and no temporary file.
#[tokio::test]
async fn a_plain_put_makes_a_key_and_replaces_it_and_answers_the_tag() {
    let (dir, backend) = backend();
    assert_eq!(plain(&backend, "k", &["one"]).await, Ok(answer("one")));
    assert_eq!(backend.get("k", None).await, Ok(body("one")));

    assert_eq!(
        plain(&backend, "k", &["second"]).await,
        Ok(answer("second"))
    );
    assert_eq!(backend.get("k", None).await, Ok(body("second")));
    let meta = backend.head("k").await.unwrap();
    assert_eq!(
        (meta.size, Some(meta.tag)),
        (6, answer("second").map(|a| a.tag))
    );

    let both = plain(&backend, "k", &["th", "ree"]).await;
    assert_eq!(both, Ok(answer("three")));
    assert_eq!(backend.get("k", None).await, Ok(body("three")));
    assert_eq!(names(dir.path()), [".uploads", "k"]);
}

/// Asserts that a plain put of an object written by a create-only put replaces it, and that a
/// plain put of an empty body replaces it with an empty object.
#[tokio::test]
async fn a_plain_put_replaces_what_a_create_only_put_made_and_takes_an_empty_body() {
    let (dir, backend) = backend();
    backend.put("k", body("made")).await.unwrap();
    assert_eq!(plain(&backend, "k", &["over"]).await, Ok(answer("over")));
    assert_eq!(backend.get("k", None).await, Ok(body("over")));

    assert_eq!(plain(&backend, "k", &[]).await, Ok(answer("")));
    assert_eq!(backend.head("k").await.unwrap().size, 0);
    assert_eq!(backend.get("k", None).await, Ok(Bytes::new()));
    assert_eq!(names(dir.path()), [".uploads", "k"]);
}

/// Asserts that a plain put whose body ends with an error, at its first piece or after one, fails
/// with that error, leaves the object with its old body and tag, and leaves no temporary file.
#[tokio::test]
async fn a_plain_put_whose_body_fails_leaves_the_object_as_it_was() {
    let (dir, backend) = backend();
    let tag = backend.put_tagged("k", body("old")).await.unwrap();
    let broken = || Error::Other("the client went away".to_owned());
    let at_first: PartBody<'static> = stream::iter(vec![Err(broken())]).boxed();
    let after_one: PartBody<'static> = stream::iter(vec![Ok(body("ne")), Err(broken())]).boxed();
    let claim = PutClaim::default();
    for failing in [at_first, after_one] {
        let put = backend
            .put_stream_replacing("k", None, failing, &claim)
            .await;
        assert_eq!(put, Err(broken()));
        assert_eq!(backend.get("k", None).await, Ok(body("old")));
        assert_eq!(backend.head("k").await.unwrap().tag, tag);
        assert_eq!(names(dir.path()), [".uploads", "k"]);
    }
}

/// Asserts that a plain put that is dropped while its body is still arriving leaves the object
/// with its old body and removes the temporary file it had begun.
#[tokio::test]
async fn a_plain_put_dropped_half_way_leaves_the_object_and_no_temporary_file() {
    let (dir, backend) = backend();
    backend.put("k", body("old")).await.unwrap();
    let (started, asked) = oneshot::channel::<()>();
    let first = stream::iter(vec![Ok(body("ne"))]);
    let rest = stream::once(async move {
        let _ = started.send(());
        std::future::pending::<Result<Bytes, Error>>().await
    });
    let gated: PartBody<'static> = first.chain(rest).boxed();
    let claim = PutClaim::default();
    {
        let put = backend.put_stream_replacing("k", None, gated, &claim);
        tokio::pin!(put);
        tokio::select! {
            done = &mut put => panic!("the put ended before its body did: {done:?}"),
            _ = asked => {}
        }
        assert_eq!(names(dir.path()).len(), 3, "the temporary file is begun");
    }
    assert_eq!(names(dir.path()), [".uploads", "k"]);
    assert_eq!(backend.get("k", None).await, Ok(body("old")));
}

/// Asserts that a plain put of a key that makes no file name (empty, or over the longest key) is
/// refused as an invalid key before its body is read, and makes no file.
#[tokio::test]
async fn a_plain_put_of_a_key_that_makes_no_file_name_is_refused() {
    let (dir, backend) = backend();
    let long = "k".repeat(super::names::MAX_KEY + 1);
    for key in ["", long.as_str()] {
        let refused = plain(&backend, key, &["x"]).await;
        assert_eq!(refused, Err(Error::InvalidKey(key.to_owned())));
    }
    assert_eq!(names(dir.path()), [".uploads"]);
}

/// Asserts that a key whose name is over 255 bytes, which has a hashed file name, is made and
/// replaced by plain puts, and reads back the last body.
#[tokio::test]
async fn a_plain_put_replaces_a_key_with_a_hashed_name() {
    let (dir, backend) = backend();
    let key = format!("cas/{}", "é".repeat(100));
    assert!(encode(&key).len() > super::names::NAME_LIMIT);
    assert_eq!(plain(&backend, &key, &["one"]).await, Ok(answer("one")));
    assert_eq!(plain(&backend, &key, &["two"]).await, Ok(answer("two")));
    assert_eq!(backend.get(&key, None).await, Ok(body("two")));
    assert_eq!(names(dir.path()).len(), 2);
    let listed = backend.list("cas/").await.unwrap();
    let keys: Vec<&str> = listed.iter().map(|object| object.key.as_str()).collect();
    assert_eq!(keys, [key.as_str()]);
}

/// Asserts that a plain put of a key under `_entries/` lands in the subdirectory, and that one of a
/// key the previous release made as a file of the root writes that file in place and makes no file
/// for the key in the subdirectory.
#[tokio::test]
async fn a_plain_put_of_an_entry_key_writes_where_the_key_lives() {
    let (dir, backend) = backend();
    let inside = dir.path().join(DIR);
    assert_eq!(
        plain(&backend, "_entries/new", &["a"]).await,
        Ok(answer("a"))
    );
    assert_eq!(
        plain(&backend, "_entries/new", &["b"]).await,
        Ok(answer("b"))
    );
    assert_eq!(names(&inside), [".lock", "new"]);

    let old = "_entries/old";
    let mut file = sha256(b"shipped").to_vec();
    file.extend_from_slice(b"shipped");
    let root_file = dir.path().join(encode(old));
    std::fs::write(&root_file, file).unwrap();
    assert_eq!(plain(&backend, old, &["fresh"]).await, Ok(answer("fresh")));
    assert_eq!(std::fs::read(&root_file).unwrap()[TAG_LEN..], *b"fresh");
    assert_eq!(backend.get(old, None).await, Ok(body("fresh")));
    assert_eq!(names(&inside), [".lock", "new"]);
    assert_eq!(names(dir.path()), [".entries", ".uploads", "_entries~old"]);
}

/// Asserts that the conditional writes keep their meaning beside a plain put: after a plain put
/// replaced the object, a create-only put is refused as taken, a replacement by the old tag is
/// refused as stale and changes nothing, and one by the tag the plain put answered lands.
#[tokio::test]
async fn conditional_writes_keep_their_meaning_after_a_plain_put() {
    let (_dir, backend) = backend();
    let old = backend.put_tagged("k", body("old")).await.unwrap();
    let new = plain(&backend, "k", &["new"]).await.unwrap().unwrap().tag;

    let taken = backend.put("k", body("x")).await;
    assert_eq!(taken, Err(Error::AlreadyExists("k".to_owned())));
    let stale = backend.put_if_match("k", body("x"), &old).await;
    assert_eq!(stale, Err(Error::PreconditionFailed("k".to_owned())));
    assert_eq!(backend.get("k", None).await, Ok(body("new")));

    let swapped = backend.put_stream_if_match("k", None, pieces(&["last"]), &new);
    assert_eq!(swapped.await, Ok(hex::encode(sha256(b"last"))));
    assert_eq!(backend.get("k", None).await, Ok(body("last")));
}

/// Asserts that a plain put into a directory that cannot be written fails with the error of the
/// file system and leaves the object as it was.
#[tokio::test]
async fn a_plain_put_into_a_read_only_directory_fails_and_changes_nothing() {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    let (dir, backend) = backend();
    backend.put("k", body("old")).await.unwrap();
    std::fs::set_permissions(dir.path(), Permissions::from_mode(0o500)).unwrap();
    let refused = plain(&backend, "k", &["new"]).await;
    std::fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(refused, Err(Error::Other(_))), "{refused:?}");
    assert_eq!(backend.get("k", None).await, Ok(body("old")));
}

/// An upload of `key` with the parts `texts`, numbered from 1: its id and the parts to complete it
/// with.
async fn uploaded(
    backend: &DirBackend,
    key: &str,
    texts: &[&'static str],
) -> (String, Vec<(u32, String)>) {
    let id = backend.create_upload(key).await.unwrap();
    let mut parts = Vec::new();
    for (number, text) in (1..).zip(texts) {
        let tag = backend
            .upload_part(key, &id, number, pieces(&[*text]))
            .await;
        parts.push((number, tag.unwrap()));
    }
    (id, parts)
}

/// Asserts that a completion with no condition makes a key that has no object, and replaces one
/// that has, with its parts joined in order: each answers the tag a head then gives, a get gives
/// the last body, the upload is removed and no temporary file is left.
#[tokio::test]
async fn a_completion_with_no_condition_makes_a_key_and_replaces_it() {
    let (dir, backend) = backend();
    let (id, parts) = uploaded(&backend, "k", &["one"]).await;
    let made = backend.complete_upload_replacing("k", &id, &parts).await;
    assert_eq!(made, Ok(hex::encode(sha256(b"one"))));

    let (id, parts) = uploaded(&backend, "k", &["re", "placed"]).await;
    let replaced = backend.complete_upload_replacing("k", &id, &parts).await;
    let tag = hex::encode(sha256(b"replaced"));
    assert_eq!(replaced, Ok(tag.clone()));
    assert_eq!(backend.head("k").await.unwrap().tag, tag);
    assert_eq!(backend.get("k", None).await, Ok(body("replaced")));
    assert!(backend.list_uploads("", None, 10).await.unwrap().is_empty());
    assert_eq!(names(dir.path()), [".uploads", "k"]);
    assert!(names(&dir.path().join(".uploads")).is_empty());
}

/// Asserts that a completion with no condition that names a part the upload does not hold, or an
/// upload that is not open, fails, and leaves the object, the upload and the directory as they
/// were.
#[tokio::test]
async fn a_completion_with_no_condition_that_fails_leaves_the_object_and_the_upload() {
    let (dir, backend) = backend();
    backend.put("k", body("old")).await.unwrap();
    let (id, mut parts) = uploaded(&backend, "k", &["new"]).await;
    parts[0].1 = hex::encode(sha256(b"other"));
    let missing = backend.complete_upload_replacing("k", &id, &parts).await;
    assert_eq!(missing, Err(Error::InvalidPart("part 1".to_owned())));
    let unknown = backend.complete_upload_replacing("k", "u-0", &parts).await;
    assert_eq!(unknown, Err(Error::NotFound("u-0".to_owned())));

    assert_eq!(backend.get("k", None).await, Ok(body("old")));
    let open = backend.list_uploads("", None, 10).await.unwrap();
    assert_eq!(
        open.iter().map(|up| up.id.as_str()).collect::<Vec<_>>(),
        [id]
    );
    assert_eq!(names(dir.path()), [".uploads", "k"]);
}

/// Asserts that a completion with no condition of a key the previous release made under
/// `_entries/` as a file of the root writes that file in place, as a plain put does.
#[tokio::test]
async fn a_completion_with_no_condition_of_an_old_entry_key_writes_its_root_file() {
    let (dir, backend) = backend();
    let old = "_entries/old";
    let mut file = sha256(b"shipped").to_vec();
    file.extend_from_slice(b"shipped");
    std::fs::write(dir.path().join(encode(old)), file).unwrap();
    let (id, parts) = uploaded(&backend, old, &["joined"]).await;
    backend
        .complete_upload_replacing(old, &id, &parts)
        .await
        .unwrap();
    assert_eq!(backend.get(old, None).await, Ok(body("joined")));
    assert_eq!(names(&dir.path().join(DIR)), [".lock"]);
    assert_eq!(names(dir.path()), [".entries", ".uploads", "_entries~old"]);
}
