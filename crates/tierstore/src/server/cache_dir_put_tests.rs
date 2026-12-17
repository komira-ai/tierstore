//! A plain `PUT` and a plain `CompleteMultipartUpload` (no `If-None-Match`, no `If-Match`)
//! through the S3 front of a cache node that writes through to a directory: the shape of a first
//! try of tierstore on one machine, where a client writes one key again (sccache's check object
//! with a PUT, DuckDB's `OVERWRITE_OR_IGNORE` with a multipart upload).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store};
use objstore_s3::{
    BodyStream, ByteRange, Capabilities, ObjectKey, ObjectStore as _, ObjectStoreError,
};
use tierstore_testkit::dir::TestDir;

use super::{KEY_ID, Node, SECRET, client, serving};
use crate::server::Drained;
use crate::server::local_cache::Disk;
use crate::server::local_cache::testing::FakeDisk;
use crate::{Backend, DirBackend};

/// A body of one chunk holding `bytes`.
fn whole(bytes: &'static [u8]) -> BodyStream {
    futures::stream::once(async move { Ok(Bytes::from_static(bytes)) }).boxed()
}

/// A client of the node at `addr` that claims no conditional writes, so that its completion of
/// an upload carries no `If-None-Match`, as DuckDB's does.
fn plain_client(addr: SocketAddr) -> S3Store {
    let config = S3Config {
        endpoint: format!("http://{addr}"),
        region: "us-east-1".to_owned(),
        bucket: "tier-bucket".to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new(KEY_ID, SECRET),
        capabilities: Capabilities {
            conditional_put: false,
            object_lock: false,
        },
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        min_body_rate: None,
    };
    S3Store::new(config).unwrap()
}

/// A write-through cache node (of `Node::new(name)`) over a new directory: the node's settings,
/// the directory's scratch, and the directory backend the node writes to.
fn over_a_directory(name: &str) -> (Node, TestDir, Arc<DirBackend>) {
    let node = Node::new(name);
    let cold = TestDir::under(std::env::temp_dir(), &format!("{name}-cold"));
    let dir = Arc::new(DirBackend::open(cold.path()).unwrap());
    (node, cold, dir)
}

/// Asserts that two plain PUTs of one key through a write-through cache node over a directory
/// upstream both succeed, and that a GET through the node and the directory itself then give the
/// second body; and that a create-only PUT (`If-None-Match: *`) of the key is still refused as a
/// key that exists, with the second body kept.
#[tokio::test]
async fn a_second_plain_put_through_a_write_through_cache_over_a_directory_replaces_the_object() {
    let (node, _cold, dir) = over_a_directory("tscache-dir-plain-put");
    let settings = node.settings("", "write_through = true");
    let upstream: Arc<dyn Backend> = dir.clone();
    let disk: Arc<dyn Disk> = Arc::new(FakeDisk::new());
    let work = |addr: SocketAddr| async move {
        let store = client(addr);
        let key = ObjectKey::new("cas/check").unwrap();
        for bytes in [b"first" as &'static [u8], b"second!"] {
            let len = u64::try_from(bytes.len()).unwrap();
            let put = store.put_stream_replacing_answered(&key, len, whole(bytes));
            put.await.unwrap();
        }
        let all = ByteRange::new(0, 7).unwrap();
        assert_eq!(store.get_range(&key, all).await.unwrap(), &b"second!"[..]);

        let created = store.put_new(&key, Bytes::from_static(b"x"), None).await;
        assert!(
            matches!(created, Err(ObjectStoreError::AlreadyExists(_))),
            "{created:?}"
        );
        assert_eq!(store.get_range(&key, all).await.unwrap(), &b"second!"[..]);
    };
    let drained = serving(&settings, upstream, disk, work).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
    let stored = dir.get("cas/check", None).await;
    assert_eq!(stored, Ok(Bytes::from_static(b"second!")));
}

/// Asserts that a multipart upload completed with no condition through a write-through cache node
/// over a directory replaces an object the node has read: the completion succeeds, the next GET
/// through the node gives the new body (not the copy the node kept of the old one), the directory
/// holds it, and no upload is left open; and that a completion with `If-None-Match: *` of the key
/// is still refused as a key that exists.
#[tokio::test]
async fn a_plain_completion_through_a_write_through_cache_over_a_directory_replaces_the_object() {
    let (node, _cold, dir) = over_a_directory("tscache-dir-plain-complete");
    let settings = node.settings("", "write_through = true");
    let upstream: Arc<dyn Backend> = dir.clone();
    let disk: Arc<dyn Disk> = Arc::new(FakeDisk::new());
    let work = |addr: SocketAddr| async move {
        let (store, guarded) = (plain_client(addr), client(addr));
        let key = ObjectKey::new("cas/day.parquet").unwrap();
        let made = guarded.put_new(&key, Bytes::from_static(b"old"), None);
        made.await.unwrap();
        let old = ByteRange::new(0, 3).unwrap();
        assert_eq!(store.get_range(&key, old).await.unwrap(), &b"old"[..]);

        let id = store.create_multipart(&key).await.unwrap();
        let part = store.upload_part_stream(&key, &id, 1, 9, whole(b"rewritten"));
        let parts = [(1, part.await.unwrap())];
        store.complete_multipart(&key, &id, &parts).await.unwrap();
        let new = ByteRange::new(0, 9).unwrap();
        assert_eq!(store.get_range(&key, new).await.unwrap(), &b"rewritten"[..]);

        let id = guarded.create_multipart(&key).await.unwrap();
        let part = guarded.upload_part_stream(&key, &id, 1, 1, whole(b"x"));
        let parts = [(1, part.await.unwrap())];
        let refused = guarded.complete_multipart(&key, &id, &parts).await;
        assert!(
            matches!(refused, Err(ObjectStoreError::AlreadyExists(_))),
            "{refused:?}"
        );
        guarded.abort_multipart(&key, &id).await.unwrap();
        assert_eq!(store.get_range(&key, new).await.unwrap(), &b"rewritten"[..]);
    };
    let drained = serving(&settings, upstream, disk, work).await.unwrap();
    assert_eq!(drained, Drained { abandoned: 0 });
    let stored = dir.get("cas/day.parquet", None).await;
    assert_eq!(stored, Ok(Bytes::from_static(b"rewritten")));
    let open = dir.list_uploads("", None, 10).await.unwrap();
    assert!(open.is_empty(), "{open:?}");
}
