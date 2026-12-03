//! The tree records of a tree stored and read through tierstore's S3 front, as a client stores
//! them: the front of this branch served on a loopback port over a proxy of two in-memory tiers,
//! driven only by SigV4-signed S3 requests. The client is `S3Backend`, the library's S3 client, as
//! the library's `ContentStore`: each record is a create-only PUT (`If-None-Match: *`) that names
//! its SHA-256 (`x-amz-checksum-sha256`), and each read a GET of `trees/<digest>`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store};
use objstore_s3::{Capabilities, ObjectKey, ObjectStore as _, ObjectStoreError};
use tierstore::s3::S3Backend;
use tierstore::server::{Server, ServerConfig};
use tierstore::{
    Backend, MemoryBackend, NewEntry, NewKind, Proxy, ProxyConfig, SystemClock, TokioSleeper,
    TreeDigest, TreeLimits, TreeStoreError, build_tree, read_folder_record, tree_record_key,
    write_tree_records,
};
use tokio::net::TcpListener;

const BUCKET: &str = "records";
const KEY_ID: &str = "AKIDRECORDS";
const SECRET: &str = "tree-records-test-secret";

/// The format object of a store whose proxy takes writes.
const FORMAT: &str = r#"{"epoch":2,"phase":"active"}"#;

/// The front served on a free loopback port over a proxy of two in-memory tiers, as a node runs
/// it (its heartbeat on the runtime's timer): its address.
async fn front() -> String {
    let hot: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let cold: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    hot.put("_tiering/format", Bytes::from_static(FORMAT.as_bytes()))
        .await
        .unwrap();
    let mut config = ProxyConfig::new("p1", 1 << 30, Arc::new(SystemClock));
    config.usage_refresh = Duration::ZERO;
    let proxy = Proxy::open(hot, cold, config).await.unwrap();
    assert!(proxy.start_heartbeat(Arc::new(TokioSleeper)));
    while !proxy.is_live() {
        tokio::task::yield_now().await;
    }
    let config = ServerConfig::new(BUCKET, KEY_ID, SECRET, Arc::new(SystemClock));
    let server = Server::new(Arc::new(proxy), config);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { server.serve(listener).await });
    address
}

/// The settings of a client of the front at `address` that signs with `secret`.
fn config(address: &str, secret: &str) -> S3Config {
    S3Config {
        endpoint: format!("http://{address}"),
        region: "us-east-1".to_owned(),
        bucket: BUCKET.to_owned(),
        addressing: Addressing::Path,
        ca_pem: None,
        credentials: Credentials::new(KEY_ID, secret),
        capabilities: Capabilities {
            conditional_put: true,
            object_lock: false,
        },
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        min_body_rate: None,
    }
}

fn file(path: &str, content: &str) -> NewEntry {
    NewEntry {
        path: path.into(),
        kind: NewKind::File {
            mode: None,
            sha256: TreeDigest::of(content.as_bytes()),
            size: content.len() as u64,
            from: None,
        },
    }
}

/// Asserts, through the front, that every record of a built tree is stored by
/// `write_tree_records` and reads back by `read_folder_record` equal to the one built; that a
/// second write, every PUT of which the front answers 412, succeeds; that a create-only PUT whose
/// body is not the SHA-256 it names is refused 400 `BadDigest` and stores nothing, so its key reads
/// as missing; that an object under a record's key holding another record's bytes (written by a
/// PUT that names no digest) is refused by the read with both digests named; and that a GET the
/// front refuses for its signature is a failure of the store, not a missing record.
#[tokio::test(flavor = "multi_thread")]
async fn tree_records_are_stored_and_read_through_the_s3_front() {
    let address = front().await;
    let backend = S3Backend::new(config(&address, SECRET)).unwrap();
    let tree = build_tree(
        None,
        vec![
            file("src/lib/a.rs", "a"),
            file("src/main.rs", "main"),
            file("docs/readme", "readme"),
            file("top", "top"),
        ],
        &TreeLimits::default(),
    )
    .unwrap();
    assert_eq!(tree.records.len(), 4, "the root, src, src/lib and docs");

    write_tree_records(&backend, &tree).await.unwrap();
    for (digest, record) in &tree.records {
        assert_eq!(read_folder_record(&backend, digest).await.unwrap(), *record);
    }
    write_tree_records(&backend, &tree).await.unwrap();

    let client = S3Store::new(config(&address, SECRET)).unwrap();
    let named = TreeDigest::of(b"what the request names");
    let key = tree_record_key(&named);
    let body = Bytes::from_static(b"other bytes");
    let len = body.len() as u64;
    let chunks = futures::stream::once(async move { Ok::<_, ObjectStoreError>(body) }).boxed();
    let refused = client
        .put_stream_new_sha256(
            &ObjectKey::new(&key).unwrap(),
            len,
            chunks,
            named.as_bytes(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, ObjectStoreError::Service { status: 400, code, .. } if code == "BadDigest"),
        "{refused}"
    );
    assert_eq!(
        read_folder_record(&backend, &named).await,
        Err(TreeStoreError::Missing { key })
    );

    let (first, record) = &tree.records[0];
    let poisoned = TreeDigest::of(b"a record never written");
    let poisoned_key = tree_record_key(&poisoned);
    client
        .put_new(
            &ObjectKey::new(&poisoned_key).unwrap(),
            Bytes::from(record.encode()),
            None,
        )
        .await
        .unwrap();
    let err = read_folder_record(&backend, &poisoned).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "tree record {poisoned_key} hashes to {first}, not to {poisoned}, the digest it is named by"
        )
    );

    let stranger = S3Backend::new(config(&address, "not the secret")).unwrap();
    let err = read_folder_record(&stranger, &tree.root).await.unwrap_err();
    let root_key = tree_record_key(&tree.root);
    assert!(
        matches!(&err, TreeStoreError::Store { key, .. } if *key == root_key),
        "{err}"
    );
}
