//! Where a put's SHA-256 is worked out: by the writer of its copy, off the way to the upstream, for
//! a key not named by its content; on the way, before the upstream has the last byte, for a key
//! that is (its bytes are checked against the name); and nowhere for a put whose digest is known.

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;

use super::super::testing::{Rig, digest};
use super::{Keeping, SkippedKeep, Writer, tee};
use crate::{Error, PartBody};

/// A body of the pieces `parts`.
fn body(parts: &[&'static [u8]]) -> PartBody<'static> {
    let items: Vec<Result<Bytes, Error>> = parts
        .iter()
        .map(|part| Ok(Bytes::from_static(part)))
        .collect();
    stream::iter(items).boxed()
}

/// Passes `parts` through `keeping` to their end, as a put's body passes on to the upstream.
async fn pass(key: &str, parts: &[&'static [u8]], keeping: &mut Keeping) {
    let mut teed = tee(key, body(parts), keeping);
    while let Some(piece) = teed.next().await {
        assert!(piece.is_ok(), "{piece:?}");
    }
}

/// Asserts that a put of a key not named by its content does no hashing on its way to the
/// upstream when its body is copied: the keeping has no hasher and no digest at the body's end,
/// and the writer of the copy gives the SHA-256 of every piece it wrote. Catches a put that hashes
/// each chunk on the task that sends it to the upstream before passing it on.
#[tokio::test]
async fn a_copied_put_of_a_key_not_named_by_its_content_is_hashed_by_its_writer() {
    let rig = Rig::writing("tscache-keep-hash-writer");
    let inner = Arc::clone(&rig.cache.inner);
    let stage = inner.open_stage(Some(6), true);
    let mut keeping = Keeping::new(None, Some(6), stage);
    assert!(keeping.hasher.is_none(), "the put hashes on its way");

    pass("cas/b/plain", &[b"abc", b"def"], &mut keeping).await;

    assert!(keeping.finished);
    assert_eq!(keeping.digest, "");
    let mut stage = keeping.stage.take().unwrap();
    let (staged, hashed) = stage.writer.finish().await.unwrap();
    assert_eq!(hashed, Some(digest(b"abcdef")));
    drop(staged);
}

/// Asserts that a key named by its content is still hashed on the way, so that its bytes are
/// checked before the upstream has the last of them, and its copy's writer, started without
/// hashing, gives no digest of its own.
#[tokio::test]
async fn a_put_of_a_key_named_by_its_content_is_hashed_on_its_way_and_not_by_its_writer() {
    let rig = Rig::writing("tscache-keep-hash-content");
    let inner = Arc::clone(&rig.cache.inner);
    let want = digest(b"abcdef");
    let stage = inner.open_stage(Some(6), false);
    let mut keeping = Keeping::new(Some(want.clone()), Some(6), stage);
    assert!(
        keeping.hasher.is_some(),
        "the content key is not checked on its way"
    );

    pass("cas/b/named", &[b"abc", b"def"], &mut keeping).await;

    assert_eq!(keeping.digest, want);
    let mut stage = keeping.stage.take().unwrap();
    let (staged, hashed) = stage.writer.finish().await.unwrap();
    assert_eq!(hashed, None);
    drop(staged);
}

/// Asserts that a writer started to hash gives the SHA-256 of nothing when it is sent nothing,
/// the boundary of an empty body.
#[tokio::test]
async fn a_hashing_writer_sent_nothing_gives_the_digest_of_no_bytes() {
    let rig = Rig::writing("tscache-keep-hash-empty");
    let inner = Arc::clone(&rig.cache.inner);
    let mut writer = Writer::start(&inner, true);
    let (staged, hashed) = writer.finish().await.unwrap();
    assert_eq!(hashed, Some(digest(b"")));
    drop(staged);
}

/// Asserts that a put that names its SHA-256 takes that digest and hashes nothing when its key is
/// not named by content, or is named by that same digest; but when the key is named by other
/// content, the keeping still hashes the bytes on their way and takes no digest, so that the body
/// is checked against the key's name and refused. Catches a put whose declared digest stands in
/// for the check against its key's name, which would keep a body under a name it does not have.
#[test]
fn a_known_digest_is_taken_unless_the_key_is_named_by_other_content() {
    let sha256 = crate::TreeDigest::of(b"abcdef");
    let hex = sha256.to_string();
    let keeping = |wanted| Keeping::new(wanted, Some(6), Err(SkippedKeep::Io));

    let plain = keeping(None).known(sha256);
    assert!(plain.hasher.is_none());
    assert_eq!(plain.digest, hex);

    let same = keeping(Some(hex.clone())).known(sha256);
    assert!(same.hasher.is_none());
    assert_eq!(same.digest, hex);

    let other = keeping(Some(digest(b"other"))).known(sha256);
    assert!(
        other.hasher.is_some(),
        "a body named by other content is not checked"
    );
    assert_eq!(other.digest, "");
    assert_eq!(other.wanted, Some(digest(b"other")));
}
