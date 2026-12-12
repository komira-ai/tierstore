//! The node of the measurement (`server::ack_bench`): a put answered at each level, what it
//! leaves in the upstream, what a refused put and a flush that gave up say, and the node that
//! does not open.

use std::sync::Arc;

use bytes::Bytes;
use tierstore_testkit::dir::TestDir;

use super::{AckBench, AckBenchError, OPEN_PREFIX};
use crate::server::local_cache::AckLevel;
use crate::{Backend as _, MemoryBackend, TestClock};

/// A time the requests are signed at.
const NOW: u64 = 1_800_000_000_000;

/// A node over an empty upstream, in a scratch directory that goes with it.
struct Rig {
    dir: TestDir,
    upstream: Arc<MemoryBackend>,
    bench: AckBench,
}

impl Rig {
    fn new(name: &str) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let upstream = Arc::new(MemoryBackend::new());
        let bench = open_in(&dir, &upstream).expect("a node");
        Self {
            dir,
            upstream,
            bench,
        }
    }

    /// The bytes the upstream holds under the key `name` of the open prefix.
    async fn held(&self, name: &str) -> Bytes {
        let key = format!("{OPEN_PREFIX}{name}");
        self.upstream.get(&key, None).await.expect("an object")
    }

    /// A put of `name` at `level` of `body`, sent: what the front answered.
    async fn put(
        &self,
        name: &str,
        level: AckLevel,
        create_only: bool,
        body: &[u8],
    ) -> Result<Option<AckLevel>, AckBenchError> {
        let put = self.bench.prepare(name, level, create_only, body)?;
        self.bench.send(put).await
    }
}

/// The node in `dir`, over `upstream`, at the time [`NOW`].
fn open_in(dir: &TestDir, upstream: &Arc<MemoryBackend>) -> Result<AckBench, AckBenchError> {
    let clock = Arc::new(TestClock::new());
    clock.set(NOW);
    let backend: Arc<dyn crate::Backend> = upstream.clone();
    AckBench::open(
        dir.path(),
        backend,
        clock,
        &tokio::runtime::Handle::current(),
    )
}

#[tokio::test]
async fn a_put_at_page_and_at_disk_is_answered_at_its_level_and_is_upstream_after_a_flush() {
    let rig = Rig::new("ack-bench-page-disk");
    let page = rig.put("p", AckLevel::Page, false, b"paged").await;
    assert_eq!(page.expect("answered"), Some(AckLevel::Page));
    let disk = rig.put("d", AckLevel::Disk, true, b"synced").await;
    assert_eq!(disk.expect("answered"), Some(AckLevel::Disk));
    rig.bench.flush().await.expect("a flush");
    assert_eq!(rig.held("p").await, Bytes::from_static(b"paged"));
    assert_eq!(rig.held("d").await, Bytes::from_static(b"synced"));
    rig.bench.stop().await;
}

#[tokio::test]
async fn a_put_at_hot_is_answered_hot_and_is_in_the_upstream_before_any_flush() {
    let rig = Rig::new("ack-bench-hot");
    let hot = rig.put("h", AckLevel::Hot, false, b"hot bytes").await;
    assert_eq!(hot.expect("answered"), Some(AckLevel::Hot));
    assert_eq!(rig.held("h").await, Bytes::from_static(b"hot bytes"));
    rig.bench.stop().await;
}

#[tokio::test]
async fn a_create_only_put_of_a_name_put_before_is_answered_412_naming_its_key() {
    // At `hot` the upstream holds the first put when it is answered, so the second is refused by
    // the upstream's own create-only check whatever the copier has done meanwhile.
    let rig = Rig::new("ack-bench-exists");
    let first = rig.put("c", AckLevel::Hot, true, b"one").await;
    assert_eq!(first.expect("answered"), Some(AckLevel::Hot));
    let error = rig
        .put("c", AckLevel::Hot, true, b"two")
        .await
        .expect_err("a refusal");
    match error {
        AckBenchError::Answered {
            target,
            status,
            body,
        } => {
            assert_eq!(target, "/bench/wb/c");
            assert_eq!(status, 412);
            assert!(body.contains("PreconditionFailed"), "{body}");
        }
        other => panic!("not an answer: {other:?}"),
    }
    rig.bench.stop().await;
}

#[tokio::test]
async fn a_name_that_is_no_path_makes_no_request_and_the_error_names_it() {
    let rig = Rig::new("ack-bench-no-request");
    let error = rig
        .bench
        .prepare("a b", AckLevel::Page, false, b"")
        .expect_err("no request");
    match error {
        AckBenchError::Request { key, message } => {
            assert_eq!(key, "/bench/wb/a b");
            assert!(message.starts_with("not a request: "), "{message}");
        }
        other => panic!("not a request error: {other:?}"),
    }
    rig.bench.stop().await;
}

#[tokio::test]
async fn a_request_that_could_not_be_signed_goes_no_further_and_its_error_is_given_as_it_is() {
    let rig = Rig::new("ack-bench-deliver");
    let refused = AckBenchError::Request {
        key: "/k".to_owned(),
        message: "no".to_owned(),
    };
    let error = rig
        .bench
        .deliver(Err(refused))
        .await
        .expect_err("the same error");
    assert_eq!(error.to_string(), "a put of /k is no request: no");
    rig.bench.stop().await;
}

#[tokio::test]
async fn a_cache_path_that_is_a_file_does_not_open_and_the_error_names_the_cache() {
    let dir = TestDir::under(std::env::temp_dir(), "ack-bench-cache-file");
    std::fs::write(dir.path().join("cache"), b"a file").expect("a file");
    let upstream = Arc::new(MemoryBackend::new());
    let error = open_in(&dir, &upstream).expect_err("no node");
    match error {
        AckBenchError::Cache { path, .. } => assert_eq!(path, dir.path().join("cache")),
        other => panic!("not a cache error: {other:?}"),
    }
}

#[tokio::test]
async fn an_outbox_path_that_is_a_file_does_not_open_and_the_error_names_the_outbox() {
    let dir = TestDir::under(std::env::temp_dir(), "ack-bench-outbox-file");
    std::fs::write(dir.path().join("outbox"), b"a file").expect("a file");
    let upstream = Arc::new(MemoryBackend::new());
    let error = open_in(&dir, &upstream).expect_err("no node");
    match error {
        AckBenchError::Outbox { path, message } => {
            assert_eq!(path, dir.path().join("outbox"));
            assert!(!message.is_empty());
        }
        other => panic!("not an outbox error: {other:?}"),
    }
}

#[tokio::test]
async fn a_flush_while_a_record_is_kept_for_the_operator_is_answered_503_at_once() {
    let rig = Rig::new("ack-bench-kept");
    let key = format!("{OPEN_PREFIX}k");
    rig.upstream
        .put(&key, Bytes::from_static(b"other bytes"))
        .await
        .expect("a put");
    let put = rig.put("k", AckLevel::Disk, true, b"mine").await;
    assert_eq!(put.expect("answered"), Some(AckLevel::Disk));
    let error = rig.bench.flush().await.expect_err("a flush that gave up");
    match error {
        AckBenchError::Answered {
            target,
            status,
            body,
        } => {
            assert_eq!(target, "/_tierstore/v1/flush");
            assert_eq!(status, 503);
            assert!(body.contains(&key), "{body}");
        }
        other => panic!("not an answer: {other:?}"),
    }
    assert_eq!(rig.held("k").await, Bytes::from_static(b"other bytes"));
    rig.bench.stop().await;
}

#[test]
fn every_error_says_what_failed_in_full() {
    let cache = AckBenchError::Cache {
        path: "/scratch/cache".into(),
        source: std::io::Error::other("no room"),
    };
    assert_eq!(cache.to_string(), "the cache in /scratch/cache: no room");
    let outbox = AckBenchError::Outbox {
        path: "/scratch/outbox".into(),
        message: "unreadable".to_owned(),
    };
    assert_eq!(
        outbox.to_string(),
        "the outbox in /scratch/outbox: unreadable"
    );
    let request = AckBenchError::Request {
        key: "/bench/wb/a b".to_owned(),
        message: "not a request: invalid uri character".to_owned(),
    };
    assert_eq!(
        request.to_string(),
        "a put of /bench/wb/a b is no request: not a request: invalid uri character"
    );
    let answered = AckBenchError::Answered {
        target: "/bench/wb/x".to_owned(),
        status: 503,
        body: "SlowDown".to_owned(),
    };
    assert_eq!(
        answered.to_string(),
        "/bench/wb/x was answered 503: SlowDown"
    );
}

#[tokio::test]
async fn the_node_and_a_prepared_put_print_what_they_are() {
    let rig = Rig::new("ack-bench-debug");
    let put = rig
        .bench
        .prepare("x", AckLevel::Page, false, b"")
        .expect("a put");
    assert!(format!("{put:?}").contains("/bench/wb/x"));
    assert_eq!(
        format!("{:?}", rig.bench),
        "AckBench { bucket: \"bench\", .. }"
    );
    let error = AckBenchError::Request {
        key: "k".to_owned(),
        message: "m".to_owned(),
    };
    assert!(format!("{error:?}").contains("Request"));
    assert!(rig.dir.path().join("cache").is_dir());
    rig.bench.stop().await;
}
