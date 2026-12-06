//! The cold store of a cache node under test: a fake S3 and the helpers that put into its bucket.

use std::sync::Arc;

use bytes::Bytes;
use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;

use crate::Backend;

/// The bucket of `fake` as a backend: the cold store a cache node's file names. The read path of a
/// cache node over it locates a key it does not hold there (`local_cache::large`), so a test that
/// gives the node an upstream of its own puts the objects the upstream holds in this bucket too,
/// or makes this bucket the upstream.
fn cold_bucket(fake: &FakeS3) -> crate::S3Backend {
    let config = fake.config(Capabilities {
        conditional_put: true,
        object_lock: false,
    });
    crate::S3Backend::new(config).unwrap()
}

/// Puts `body` at `key` in the bucket of `fake` (see [`cold_bucket`]).
pub(in crate::server) async fn cold_put(fake: &FakeS3, key: &str, body: &[u8]) {
    let body = Bytes::copy_from_slice(body);
    cold_bucket(fake).put(key, body).await.unwrap();
}

/// A fake S3 on a runtime of its own: the cold store of a cache node in a test that counts the
/// tasks of its own runtime, which the fake's server is none of.
pub(in crate::server) struct ColdFake {
    runtime: Option<tokio::runtime::Runtime>,
    fake: Arc<FakeS3>,
}

impl ColdFake {
    /// A fake S3 serving on loopback.
    pub(in crate::server) fn start() -> Self {
        // Made on a thread of its own: the caller may run on a runtime, which `block_on` refuses.
        let (runtime, fake) = std::thread::spawn(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let fake = runtime.block_on(FakeS3::start());
            (runtime, fake)
        })
        .join()
        .unwrap();
        Self {
            runtime: Some(runtime),
            fake: Arc::new(fake),
        }
    }

    /// The address of the fake: what a node's `[cold_store]` names.
    pub(in crate::server) fn endpoint(&self) -> &str {
        self.fake.endpoint()
    }

    /// Puts `body` at `key` in the bucket of the fake (see [`cold_bucket`]).
    pub(in crate::server) async fn put(&self, key: &str, body: &[u8]) {
        let (fake, key, body) = (Arc::clone(&self.fake), key.to_owned(), body.to_vec());
        let runtime = self.runtime.as_ref().unwrap();
        let put = runtime.spawn(async move { cold_put(&fake, &key, &body).await });
        put.await.unwrap();
    }
}

impl Drop for ColdFake {
    /// Ends the runtime without waiting for it, which a drop on a runtime's thread may not do.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}
