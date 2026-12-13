//! The fill socket's pool of permits, which the S3 path does not share, the status each failure of
//! the upstream stands for, a span the cache keeps as a blob, and the mode channel that follows the
//! lock of the cache's directory.

use super::metrics::read;
use super::pack_testing::{Pack, keep_span};
use super::source::status_of;
use super::testing::{Rig, digest, pattern};
use super::{Mode, Tick};
use crate::{Backend, Error, Op};

/// Asserts the status each failure of the upstream stands for.
#[test]
fn each_failure_of_the_upstream_has_its_status() {
    let named = |f: fn(String) -> Error| f("k".to_owned());
    let table = [
        (named(Error::NotFound), 404),
        (named(Error::Reserved), 403),
        (named(Error::Denied), 403),
        (named(Error::InvalidKey), 400),
        (named(Error::InvalidSegment), 400),
        (named(Error::Unsupported), 501),
        (named(Error::Unavailable), 503),
        (named(Error::SlowDown), 503),
        (named(Error::Other), 500),
        (named(Error::Full), 500),
    ];
    for (error, status) in table {
        assert_eq!(status_of(&error), status, "{error}");
    }
}

/// Asserts that the two pools are apart the other way too: with every permit of the socket's pool
/// taken, a miss of the S3 path fills (it takes its own permit), and the socket's pool is still
/// empty after.
#[tokio::test]
async fn the_s3_path_fills_while_every_permit_of_the_socket_is_taken() {
    let rig = Rig::new("tsrc-apart");
    let body = pattern(2000);
    let key = format!("cas/l/{}", digest(&body));
    rig.put(&key, &body).await;
    let all = rig
        .cache
        .inner
        .source_permits
        .clone()
        .try_acquire_many_owned(16)
        .unwrap();
    assert_eq!(rig.get(&key).await.unwrap(), body);
    assert_eq!(read(&rig.cache.counters().fills), 1);
    assert_eq!(rig.cache.inner.source_permits.available_permits(), 0);
    drop(all);
}

/// Asserts that an entry whose file is gone (an eviction took it while a fill linked it) is not
/// believed: the next read drops the entry and fetches the object again, and the file is there.
#[tokio::test]
async fn an_entry_whose_file_is_gone_is_filled_again() {
    let rig = Rig::new("tsrc-gone");
    let body = pattern(350);
    let key = format!("cas/l/{}", digest(&body));
    rig.put(&key, &body).await;
    assert_eq!(rig.get(&key).await.unwrap(), body);
    let file = rig.file(&key);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(rig.get(&key).await.unwrap(), body);
    assert_eq!(std::fs::read(&file).unwrap(), body);
    assert_eq!(rig.calls(Op::Get), 2);
    assert_eq!(rig.cache.held(), (350, 1));
}

/// Asserts that a span kept as a blob is invisible to the S3 side of the cache: a read, a
/// ranged read, a HEAD and a streamed read of `_tiering/fill/<sha256>` are refused as reserved
/// without a call to the upstream, and no listing of the cache, of that prefix or of any other,
/// shows it.
#[tokio::test]
async fn a_filled_blob_is_invisible_to_the_s3_side() {
    let rig = Rig::new("tsrc-reserved");
    let pack = Pack::put(&rig, "packs/nineteen", &[640]).await;
    keep_span(&rig, &pack, 0);
    let key = format!("_tiering/fill/{}", pack.blobs[0].0);
    let calls = (rig.calls(Op::Get), rig.calls(Op::Head));
    let reserved = Err(Error::Reserved(key.clone()));
    assert_eq!(rig.cache.get(&key, None).await, reserved);
    let range = crate::ByteRange::new(0, 10);
    assert_eq!(rig.cache.get(&key, Some(range)).await, reserved);
    assert_eq!(
        rig.cache.head(&key).await.map(|meta| meta.size),
        Err(Error::Reserved(key.clone()))
    );
    assert!(rig.cache.get_stream(&key, None).await.is_err());
    assert_eq!((rig.calls(Op::Get), rig.calls(Op::Head)), calls);
    for prefix in ["", "_tiering/", "_tiering/fill/", "packs/"] {
        let listed = rig.cache.list(prefix).await.unwrap();
        assert!(
            listed
                .iter()
                .all(|entry| !entry.key.starts_with("_tiering/")),
            "{prefix}"
        );
    }
    let page = rig.cache.list_page("", None, 100).await.unwrap();
    assert!(page.iter().all(|entry| !entry.key.starts_with("_tiering/")));
}

/// Asserts that the mode channel follows the lock: a cache that holds it says read-write, one that
/// waits says read-only, a tick that takes the lock changes it to read-write, and a tick that finds
/// the lock file replaced to read-only.
#[tokio::test]
async fn the_mode_channel_follows_the_lock() {
    let rig = Rig::new("tsrc-mode");
    let holder = rig.locked();
    let waiting = rig.locked();
    let mut held = holder.watch_mode();
    let mut modes = waiting.watch_mode();
    assert_eq!(*held.borrow_and_update(), Mode::ReadWrite);
    assert_eq!(*modes.borrow_and_update(), Mode::ReadOnly);
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    modes.changed().await.unwrap();
    assert_eq!(*modes.borrow_and_update(), Mode::ReadWrite);
    std::fs::remove_file(rig.config.path.join(".lock")).unwrap();
    assert_eq!(waiting.tick().unwrap(), Tick::Lost);
    modes.changed().await.unwrap();
    assert_eq!(*modes.borrow_and_update(), Mode::ReadOnly);
    assert_eq!(*rig.cache.watch_mode().borrow(), Mode::ReadWrite);
}
