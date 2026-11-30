//! The check of a read of the S3 front that passes the upstream's body on without a copy (no
//! permit free, a read-only cache) against the name of a key named by its content: a body that
//! does not hash ends with an error in place of its last piece, counted as a hash mismatch. A
//! range from the first byte that is all of the object is checked as a whole read is; a range
//! that is not all of it cannot be, and is given as it comes.

use super::{Tee, drain, drain_all};
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::metrics::{FailedFill, read};
use crate::server::local_cache::testing::{digest, pattern};
use crate::{Backend as _, Error, Span};

/// A key named by a content its bytes in these tests are not.
fn misnamed() -> String {
    format!("cas/l/{}", digest(b"what the name says"))
}

/// The error of a body that does not hash to its name.
fn mismatch() -> Error {
    let text = "the upstream's bytes do not hash to the name of the object";
    Error::Unavailable(text.to_owned())
}

/// The span of the first `len` bytes.
fn first(len: u64) -> Option<Span> {
    Some(Span::From {
        first: 0,
        last: Some(len - 1),
    })
}

// Catches: a miss that finds every permit taken giving on the upstream's bytes of a key named by
// its content without checking them, whole or as a range from the first byte that is all of the
// object; and a range that is not all of it refused for a check it cannot have.
#[tokio::test]
async fn a_miss_with_every_permit_taken_checks_what_it_passes_through() {
    let tee = Tee::with("tee-verify-busy", |config| config.max_concurrent_fills = 1);
    tee.put("cas/b/one", &pattern(1000)).await;
    let key = misnamed();
    tee.put(&key, &pattern(1000)).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let held = tee.cache.open_read("cas/b/one", None).await.unwrap().body;
    gate.add_permits(100);
    let opened = tee.cache.open_read(&key, None).await.unwrap();
    let (pieces, error) = drain_all(opened.body).await;
    assert_eq!(pieces.concat(), &pattern(1000)[..900]);
    assert_eq!(error, Some(mismatch()));
    assert_eq!(read(&tee.counters().fills_skipped_busy), 1);
    assert_eq!(tee.counters().failures(FailedFill::HashMismatch), 1);

    let opened = tee.cache.open_read(&key, first(1000)).await.unwrap();
    let (pieces, error) = drain_all(opened.body).await;
    assert_eq!(pieces.concat(), &pattern(1000)[..900]);
    assert_eq!(error, Some(mismatch()));
    assert_eq!(tee.counters().failures(FailedFill::HashMismatch), 2);
    let opened = tee.cache.open_read(&key, first(500)).await.unwrap();
    assert_eq!(drain(opened.body).await.unwrap().concat(), pattern(500));

    gate.add_permits(9);
    assert_eq!(drain(held).await.unwrap().concat(), pattern(1000));
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::HashMismatch), 2);
    assert_eq!(tee.cache.held(), (1000, 1));
}

// Catches: a read-only cache giving on the upstream's bytes of a key named by its content that do
// not hash to the name, or an object of one piece before it is checked; and its right bytes not
// given whole.
#[tokio::test]
async fn a_read_only_cache_checks_what_it_passes_through() {
    let tee = Tee::new("tee-verify-read-only");
    let key = misnamed();
    tee.put(&key, &pattern(1000)).await;
    let small = format!("cas/l/{}", digest(b"another name"));
    tee.put(&small, b"five!").await;
    let right = pattern(700);
    let named = format!("cas/l/{}", digest(&right));
    tee.put(&named, &right).await;
    // A cache that cannot take the lock of a directory another holds is read-only.
    let locked_open = || {
        LocalCache::open_locked(
            tee.cache.config().clone(),
            tee.upstream.clone(),
            tee.rig.disk.clone(),
            tee.rig.clock.clone(),
        )
        .unwrap()
    };
    let holder = locked_open();
    let reader = locked_open();
    let opened = reader.open_read(&key, None).await.unwrap();
    let (pieces, error) = drain_all(opened.body).await;
    assert_eq!(pieces.concat(), &pattern(1000)[..900]);
    assert_eq!(error, Some(mismatch()));
    assert_eq!(reader.open_read(&small, None).await.err(), Some(mismatch()));
    assert_eq!(reader.counters().failures(FailedFill::HashMismatch), 2);
    let opened = reader.open_read(&named, None).await.unwrap();
    assert_eq!(drain(opened.body).await.unwrap().concat(), right);
    assert_eq!(reader.counters().failures(FailedFill::HashMismatch), 2);
    assert_eq!(reader.held(), (0, 0));
    drop(holder);
}
