//! One cache directory shared by this branch's cache and the cache of the release before it
//! (`tierstore_trees_prev`, the real `tierstore` library of that release's commit), which does not
//! know the saved index (`<cache>/index`): it reads the directory by its scan and leaves the file
//! where it is, and this branch does not load a file the release before has outrun with its fills.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use tierstore_testkit::dir::TestDir;

/// The objects each release keeps.
const ONE: &str = "cas/b/one";
const TWO: &str = "cas/b/two";

/// A disk whose free space is always ample, so that no fill depends on the host's disk; links and
/// times are the system's. One type for both releases' `Disk`.
#[derive(Clone, Copy, Debug, Default)]
struct AmpleDisk;

/// `AmpleDisk` as the `Disk` of the crate `$krate`.
macro_rules! ample_disk {
    ($krate:ident) => {
        impl $krate::server::local_cache::Disk for AmpleDisk {
            fn space(&self, _path: &Path) -> std::io::Result<$krate::server::local_cache::Space> {
                Ok($krate::server::local_cache::Space {
                    total: 1 << 40,
                    free: 1 << 40,
                })
            }

            fn link(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                $krate::server::local_cache::Disk::link(
                    &$krate::server::local_cache::SystemDisk,
                    from,
                    to,
                )
            }

            fn links(&self, path: &Path) -> std::io::Result<u64> {
                $krate::server::local_cache::Disk::links(
                    &$krate::server::local_cache::SystemDisk,
                    path,
                )
            }

            fn touch(&self, path: &Path, millis: u64) -> std::io::Result<()> {
                $krate::server::local_cache::Disk::touch(
                    &$krate::server::local_cache::SystemDisk,
                    path,
                    millis,
                )
            }
        }
    };
}

ample_disk!(tierstore);
ample_disk!(tierstore_trees_prev);

/// One release's cache over a directory, in the module `$name`, written with the crate `$krate`.
macro_rules! release {
    ($name:ident, $krate:ident) => {
        mod $name {
            use std::path::Path;
            use std::sync::Arc;

            use bytes::Bytes;
            use $krate::server::local_cache::{CacheConfig, LocalCache};
            use $krate::{Backend, DirBackend, TestClock};

            use super::AmpleDisk;

            /// A cache over `cache` with the upstream `upstream`, which takes no lock.
            pub fn cache(cache: &Path, upstream: &Path) -> LocalCache {
                let config = CacheConfig::new(cache, 1 << 20, vec![("cas/".to_owned(), true)]);
                let upstream: Arc<dyn Backend> = Arc::new(DirBackend::open(upstream).unwrap());
                let clock = Arc::new(TestClock::new());
                LocalCache::open(config, upstream, Arc::new(AmpleDisk), clock).unwrap()
            }

            /// Puts `body` at `key` in the upstream at `upstream`, and has `cache` keep it.
            pub async fn keep(cache: &LocalCache, upstream: &Path, key: &str, body: &[u8]) {
                let backend = DirBackend::open(upstream).unwrap();
                backend
                    .put(key, Bytes::copy_from_slice(body))
                    .await
                    .unwrap();
                assert_eq!(cache.get(key, None).await.unwrap(), body);
            }

            /// The objects `cache` holds.
            pub fn objects(cache: &LocalCache) -> usize {
                cache.held().1
            }
        }
    };
}

release!(now, tierstore);
release!(before, tierstore_trees_prev);

/// The scratch directories of a test: the upstream's and the cache's.
fn dirs(name: &str) -> (TestDir, PathBuf, PathBuf) {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), name);
    let upstream = dir.path().join("upstream");
    std::fs::create_dir_all(&upstream).unwrap();
    let cache = dir.path().join("cache");
    (dir, upstream, cache)
}

/// Waits until no file of a fill is left in the cache's `.stage/`: the fill that kept an object has
/// ended once its staging file is removed.
async fn stage_empty(cache: &Path) {
    for _ in 0..1_000_000 {
        let left = std::fs::read_dir(cache.join(".stage")).unwrap().count();
        if left == 0 {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("a fill never ended");
}

/// Asserts that the release before reads a directory whose saved index this branch wrote, by its
/// scan, and leaves the file as it is; and that this branch, started again over the directory after
/// the release before kept an object, reads the directory and does not load the file, which does
/// not hold that object (a load would hold one object, the scan holds both).
#[tokio::test]
async fn the_release_before_leaves_the_file_and_its_fills_keep_it_from_being_loaded() {
    let (_dir, upstream, root) = dirs("compat-index-before");
    let cache = now::cache(&root, &upstream);
    now::keep(&cache, &upstream, ONE, b"one").await;
    stage_empty(&root).await;
    // `.stage/` is given a time long past before the file is written with its stamp: a fill made
    // since gives it another, however coarse the system's times.
    let stage = std::fs::File::open(root.join(".stage")).unwrap();
    stage
        .set_modified(UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    cache.tick().unwrap();
    drop(cache);
    let written = std::fs::read(root.join("index")).unwrap();

    let cache = before::cache(&root, &upstream);
    assert_eq!(before::objects(&cache), 1);
    before::keep(&cache, &upstream, TWO, b"two").await;
    stage_empty(&root).await;
    drop(cache);
    assert_eq!(std::fs::read(root.join("index")).unwrap(), written);

    let cache = now::cache(&root, &upstream);
    assert_eq!(now::objects(&cache), 2);
}

/// Asserts that this branch reads a directory the release before wrote, which has no saved index,
/// by its scan, and that the release before reads one this branch wrote the file in, holding what
/// the files hold.
#[tokio::test]
async fn each_release_reads_the_directory_the_other_wrote() {
    let (_dir, upstream, root) = dirs("compat-index-each");
    let cache = before::cache(&root, &upstream);
    before::keep(&cache, &upstream, ONE, b"one").await;
    stage_empty(&root).await;
    drop(cache);
    let cache = now::cache(&root, &upstream);
    assert_eq!(now::objects(&cache), 1);
    now::keep(&cache, &upstream, TWO, b"two").await;
    stage_empty(&root).await;
    cache.tick().unwrap();
    drop(cache);
    assert!(root.join("index").is_file());
    let cache = before::cache(&root, &upstream);
    assert_eq!(before::objects(&cache), 2);
}
