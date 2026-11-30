//! The check of a read of `get_stream` that gives on bytes of the upstream against the name of a
//! key named by its content: a read whose fill is skipped, the rest of a read whose fill ended
//! without an object, and every read of a read-only cache. A body that does not hash to its name
//! ends with an error in place of its last chunk, counted as a hash mismatch, never cleanly.
//!
//! The rigs here use a chunk of 100 bytes and objects of 1000, so that an object is ten chunks.

use std::sync::atomic::Ordering;

use futures::StreamExt as _;

use super::metrics::{FailedFill, read};
use super::testing::{Rig, digest, pattern, until};
use crate::{Backend as _, ByteRange, Error, ReadBody};

/// A cache with a chunk of 100 bytes, called `name`, with the settings `change` makes.
fn rig(name: &str, change: impl FnOnce(&mut super::CacheConfig)) -> Rig {
    Rig::with(name, |config| {
        config.fill_chunk = 100;
        change(config);
    })
}

/// A key named by a content its bytes in these tests are not.
fn misnamed() -> String {
    format!("cas/l/{}", digest(b"what the name says"))
}

/// The error of a body that does not hash to its name.
fn mismatch() -> Error {
    let text = "the upstream's bytes do not hash to the name of the object";
    Error::Unavailable(text.to_owned())
}

/// The bytes of `body` to its end, and the error that ended it, if one did.
async fn drain(mut body: ReadBody) -> (Vec<u8>, Option<Error>) {
    let mut bytes = Vec::new();
    while let Some(next) = body.next().await {
        match next {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(error) => return (bytes, Some(error)),
        }
    }
    (bytes, None)
}

// Catches: a read whose fill is skipped (the object does not fit the budget) giving on the
// upstream's bytes of a key named by its content without checking them against the name.
#[tokio::test]
async fn a_read_whose_fill_is_skipped_ends_bytes_that_do_not_hash_with_an_error() {
    let rig = rig("tsverify-skipped", |config| config.budget = 500);
    let key = misnamed();
    rig.put(&key, &pattern(1000)).await;
    let body = rig.cache.get_stream(&key, None).await.unwrap();
    let (bytes, error) = drain(body).await;
    assert_eq!(bytes, &pattern(1000)[..900]);
    assert_eq!(error, Some(mismatch()));
    let counters = rig.cache.counters();
    assert_eq!(read(&counters.fills_skipped), 1);
    assert_eq!(counters.failures(FailedFill::HashMismatch), 1);
    assert_eq!(rig.cache.held(), (0, 0));
    // The right bytes of a key named by its content pass the same way, whole and clean.
    let right = pattern(800);
    let key = format!("cas/l/{}", digest(&right));
    rig.put(&key, &right).await;
    let (bytes, error) = drain(rig.cache.get_stream(&key, None).await.unwrap()).await;
    assert_eq!((bytes, error), (right, None));
    assert_eq!(counters.failures(FailedFill::HashMismatch), 1);
}

// Catches: the rest of a read, given from the upstream after its fill stopped without an object
// (a short body), checked only from where it went on, or not at all: the bytes given from the
// staged file and the rest are one body, checked whole.
#[tokio::test]
async fn the_rest_of_a_read_whose_fill_stopped_is_checked_with_what_it_was_given() {
    let rig = rig("tsverify-rest", |_| {});
    let key = misnamed();
    rig.put(&key, &pattern(1000)).await;
    let gate = rig.tamper.hold();
    gate.add_permits(3);
    let mut body = rig.cache.get_stream(&key, None).await.unwrap();
    let mut bytes = Vec::new();
    while bytes.len() < 300 {
        bytes.extend_from_slice(&body.next().await.unwrap().unwrap());
    }
    // The fill's fourth read is short: the fill stops, and the reader goes on from the upstream.
    rig.tamper.short.store(true, Ordering::SeqCst);
    gate.add_permits(1);
    let counters = rig.cache.counters();
    until("the fill stopped", || {
        counters.failures(FailedFill::ShortBody) == 1
    })
    .await;
    rig.tamper.short.store(false, Ordering::SeqCst);
    gate.add_permits(64);
    let (rest, error) = drain(body).await;
    bytes.extend_from_slice(&rest);
    assert_eq!(bytes, &pattern(1000)[..900]);
    assert_eq!(error, Some(mismatch()));
    assert_eq!(counters.failures(FailedFill::HashMismatch), 1);
    assert_eq!(rig.cache.held(), (0, 0));
}

// Catches: a read-only cache, whose every miss goes to the upstream, giving on bytes of a key
// named by its content that do not hash to the name, whole or as a range that is all of the
// object; an object of one chunk given before it is checked; and an object of no bytes, whose end
// is all of it, never checked. A range that is not all of the object cannot be checked, and is
// given as it comes.
#[tokio::test]
async fn every_read_of_a_read_only_cache_that_is_all_of_its_object_is_checked() {
    let rig = rig("tsverify-read-only", |_| {});
    let key = misnamed();
    rig.put(&key, &pattern(1000)).await;
    let holder = rig.locked();
    let reader = rig.locked();
    let (bytes, error) = drain(reader.get_stream(&key, None).await.unwrap()).await;
    assert_eq!(bytes, &pattern(1000)[..900]);
    assert_eq!(error, Some(mismatch()));
    let all = Some(ByteRange::new(0, 1000));
    let (bytes, error) = drain(reader.get_stream(&key, all).await.unwrap()).await;
    assert_eq!(bytes, &pattern(1000)[..900]);
    assert_eq!(error, Some(mismatch()));
    let part = Some(ByteRange::new(0, 500));
    let (bytes, error) = drain(reader.get_stream(&key, part).await.unwrap()).await;
    assert_eq!((bytes, error), (pattern(500), None));
    let middle = Some(ByteRange::new(100, 900));
    let (bytes, error) = drain(reader.get_stream(&key, middle).await.unwrap()).await;
    assert_eq!((bytes, error), (pattern(1000)[100..].to_vec(), None));

    let small = format!("cas/l/{}", digest(b"another name"));
    rig.put(&small, b"five!").await;
    assert_eq!(
        reader.get_stream(&small, None).await.err(),
        Some(mismatch())
    );
    let empty = format!("cas/l/{}", digest(b"not empty"));
    rig.put(&empty, b"").await;
    assert_eq!(
        reader.get_stream(&empty, None).await.err(),
        Some(mismatch())
    );
    assert_eq!(reader.counters().failures(FailedFill::HashMismatch), 4);

    let nothing = format!("cas/l/{}", digest(b""));
    rig.put(&nothing, b"").await;
    let (bytes, error) = drain(reader.get_stream(&nothing, None).await.unwrap()).await;
    assert_eq!((bytes, error), (Vec::new(), None));
    assert_eq!(reader.counters().failures(FailedFill::HashMismatch), 4);
    assert_eq!(reader.held(), (0, 0));
    drop(holder);
}
