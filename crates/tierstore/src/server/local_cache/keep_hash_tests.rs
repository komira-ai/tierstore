//! Where a put's SHA-256 is worked out: by the writer of its copy, off the way to the upstream, for
//! a key not named by its content; on the way, before the upstream has the last byte, for a key
//! that is (its bytes are checked against the name); and nowhere for a put whose digest is known.

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;

use super::super::testing::{Rig, digest};
use super::{Keeping, Writer, tee};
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
