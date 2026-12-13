//! The provider of a successor that took the write role with the lock its predecessor handed over,
//! over a cache of many objects: what it answers once the take is done, and that the take did not
//! read the cache again.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use super::Provider;
use super::testing::{READ_ONLY, Rig, settings, source};
use crate::server::local_cache::Tick;
use crate::server::local_cache::testing::{age, pattern, until};
use crate::server::local_cache::trees::testing::Bench;
use crate::server::lock::Received;
use crate::{Backend as _, Op};

/// The objects the predecessor's cache holds beside the tree.
const MANY: usize = 200;

/// A time of the cache's clock long after the time `testing::age` stamps the tree with.
const LATER_MS: u64 = 4_000_000_000_000;

/// The directories of objects (`obj/<aa>/<bb>`) of the cache at `root`.
fn object_dirs(root: &Path) -> Vec<PathBuf> {
    let listed = |dir: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path());
        entries.filter(|path| path.is_dir()).collect()
    };
    listed(&root.join("obj"))
        .iter()
        .flat_map(|first| listed(first))
        .collect()
}

/// The directories of objects made unlistable (mode 0311) while it lives: they can be passed
/// through and their files opened, not listed. Dropped, also when the test fails first, it gives
/// them back mode 0755, so that the scratch directory can be removed.
struct Unlisted(Vec<PathBuf>);

impl Unlisted {
    fn new(dirs: Vec<PathBuf>) -> Self {
        for dir in &dirs {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o311)).unwrap();
        }
        Self(dirs)
    }
}

impl Drop for Unlisted {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
        }
    }
}

/// Asserts that a successor whose cache opened read-only beside a predecessor holding many
/// objects, and was handed the lock when the predecessor's writes ended, takes the write role
/// without reading again a directory of objects its open read (none can be listed after the open,
/// and every object is still held), and then answers a `Prepare` and a `Mount` of a source whose
/// tree's files are already in the cache, reading none of them from the upstream again. It would
/// catch a take that reads every sidecar of the cache before the successor serves the mount
/// provider, the window of a hand-over as long as the cache is large.
#[tokio::test]
async fn a_successor_over_a_cache_of_many_objects_mounts_without_reading_them_again() {
    let rig = Rig::new("prov-handed-many").await;
    let _ = rig.mounted("js.0", 0).await;
    rig.fill_pack().await;
    let cache = &rig.bench.rig;
    // The pack's three files are the whole pack: once they are read it is an object of `obj/`,
    // moved there by the fill, which changes no directory after the open below.
    let pack = rig.bench.pack.key.clone();
    until("the pack was moved into obj/", || cache.has_file(&pack)).await;
    for n in 0..MANY {
        let key = format!("cas/b/object-{n}");
        cache.put(&key, &pattern(16)).await;
        let _ = cache.cache.get(&key, None).await.unwrap();
    }
    let holder = cache.locked();
    let root = cache.config.path.clone();
    age(&root);
    cache.clock.set(LATER_MS);
    let successor = cache.locked();
    let provider = Provider::with(
        Bench::reopen(successor.clone()),
        successor.clone(),
        settings(),
    );
    let objects = successor.held();
    assert!(objects.1 > MANY);
    let unlisted = Unlisted::new(object_dirs(&root));

    let (path, fd) = holder.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    holder.hand_writes();
    assert_eq!(successor.take_handed(received).unwrap(), Tick::Took);
    let taken = successor.last_take().unwrap();
    assert_eq!((taken.read_dirs, taken.read_objects), (0, 0));
    assert_eq!(successor.held(), objects);

    let gets = cache.calls_on(Op::Get, &pack);
    provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .unwrap();
    let mounted = provider.mount(source("js.1", 0)).await.unwrap();
    assert_eq!(mounted, Rig::path_of("js.1", 0));
    assert_eq!(
        cache.calls_on(Op::Get, &pack),
        gets,
        "a file read from the upstream"
    );
    drop(unlisted);
}
