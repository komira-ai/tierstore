//! A bucket that lists as a directory bucket of S3 Express One Zone does, for the tests of the
//! leader's listings: the S3 backend over the loopback S3 service of `objstore-s3`, which in its
//! directory-bucket mode gives each listing in an order that is not the order of the keys, with
//! continuation tokens of its own, and refuses `start-after` with 501 `NotSupported`.
//!
//! The service stamps what it holds with the second 1 of the Unix epoch, so every object is older
//! than the stray grace by the clocks of the rigs (which start at 6,000 seconds).

#![cfg(feature = "s3")]

use std::sync::Arc;

use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;

use crate::{Backend, S3Backend};

/// The service and the backend over it.
pub(crate) struct DirectoryBucket {
    pub(crate) s3: FakeS3,
    pub(crate) store: Arc<dyn Backend>,
}

impl DirectoryBucket {
    /// A new empty bucket on a service of its own.
    pub(crate) async fn start() -> Self {
        let s3 = FakeS3::start().await;
        s3.list_as_directory_bucket();
        s3.set_time(1);
        let backend = S3Backend::new(s3.config(Capabilities::default()));
        let store: Arc<dyn Backend> = Arc::new(backend.expect("a valid configuration"));
        Self { s3, store }
    }

    /// The ListObjectsV2 requests the bucket took, as `METHOD /path?query`.
    pub(crate) fn listings(&self) -> Vec<String> {
        let requests = self.s3.requests();
        let listings = requests
            .into_iter()
            .filter(|line| line.starts_with("GET ") && line.contains("list-type=2"));
        listings.collect()
    }

    /// The listings that named `start-after`, which the bucket refused.
    pub(crate) fn start_afters(&self) -> Vec<String> {
        let listings = self.listings().into_iter();
        listings
            .filter(|line| line.contains("start-after="))
            .collect()
    }

    /// The keys a listing of the whole bucket gives, in its order.
    pub(crate) async fn order(&self) -> Vec<String> {
        let listed = self.store.list("").await.expect("a listing of the bucket");
        listed.into_iter().map(|object| object.key).collect()
    }
}
