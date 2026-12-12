//! The read path of `[cache]` ([`stack::start`]) over the fake upstream of `tierstore-fetch-api`,
//! attached to a cache and read through the real S3 front: what it builds on disk, the overlap
//! budget, the free space the evictor keeps, what it leaves alone, the evictor lock, the bound of
//! the open entries, the restart, the entries an earlier process left, and its families on
//! `/metricz`. The evictor's and the committer's clock is injected and moved by hand; the
//! engine's timers never fire in these tests.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, StatusCode};
use tierstore_entry::inproc::InProcStore;
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::fake::{FakeObject, FakeUpstream};
use tierstore_fetch_api::ids::{CellRun, PackKey};
use tierstore_fetch_api::upstream::Location;
use tierstore_format::ids::Generation;
use tierstore_journal::{BootId, FileKind};
use tierstore_testkit::dir::TestDir;

use super::super::testing::{FakeDisk, Quirk, Rig, wait_until};
use super::stack::{self, Held, KEEP_OPEN, LET_GO_PER_PASS, Stack, StackParts, overlap_budget};
use super::testing::{
    LIMIT, MIB, cache_node_file, cache_settings, generation, hot, object, pack_id,
};
use crate::Backend;
use crate::server::auth::sign;
use crate::server::testing::{BUCKET, KEY_ID, NOW, SECRET};
use crate::server::{Server, ServerConfig};

/// The boot every stack of these tests runs in.
const BOOT: BootId = BootId([9; 16]);

/// A cache read through the S3 front, with the read path of a stack attached.
pub(super) struct Front {
    rig: Rig,
    server: Arc<Server>,
    config: ServerConfig,
}

impl Front {
    /// A cache in a directory called `name`, whose `whole_fill_limit` is one cell, with `stack`
    /// attached.
    pub(super) fn over(name: &str, stack: &Stack) -> Self {
        let rig = Rig::with(name, |cache| cache.whole_limit = LIMIT);
        rig.clock.set(NOW);
        assert!(rig.cache.route_large(stack.large()));
        let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, rig.clock.clone());
        config.rate_clock = rig.clock.clone();
        config.cache = Some(rig.cache.clone());
        let backend: Arc<dyn Backend> = Arc::new(rig.cache.clone());
        let server = Server::new(backend, config.clone());
        Self {
            rig,
            server,
            config,
        }
    }

    /// Puts `objects` in the cache's own upstream, whose GET the front's read sends first (the
    /// stack's upstream is the engine's; in production both are one store).
    pub(super) async fn holds(&self, objects: &[(&str, &Bytes)]) {
        for (key, bytes) in objects {
            self.rig.put(key, bytes).await;
        }
    }

    /// The cache's `/metricz` page, with the read path's families after its own.
    pub(super) fn page(&self) -> String {
        self.rig.cache.metrics()
    }

    /// A signed GET of `key`: the status and the body.
    pub(super) async fn get(&self, key: &str) -> (StatusCode, Vec<u8>) {
        let uri = format!("/{BUCKET}/{key}");
        let request: Request<Full<Bytes>> = sign(&self.config, "GET", &uri, &[], b"");
        let response = self.server.handle(request).await;
        let (parts, body) = response.into_parts();
        let body = body.collect().await.unwrap().to_bytes().to_vec();
        (parts.status, body)
    }
}

/// The fake upstream with `key` stored as `bytes` at `g`, with a hot copy.
pub(super) fn holding(objects: &[(&str, &Bytes, Generation)]) -> Arc<FakeUpstream> {
    let upstream = Arc::new(FakeUpstream::new());
    for (key, bytes, g) in objects {
        let size = bytes.len() as u64;
        let location = Location {
            generation: *g,
            size: Some(size),
            sources: vec![hot(size)],
            conflicts: Vec::new(),
        };
        let object = FakeObject {
            generation: *g,
            bytes: (*bytes).clone(),
            location,
        };
        upstream.insert(PackKey((*key).to_owned()), object);
    }
    upstream
}

/// A disk whose file system is `total` bytes with `free` of them free.
pub(super) fn disk(total: u64, free: u64) -> Arc<FakeDisk> {
    let disk = Arc::new(FakeDisk::new());
    disk.set_space(total, free);
    disk
}

/// The parts of a stack at `root` with `budget`, the layout of the release before in `legacy`,
/// on a file system of 1 TiB that is half free.
pub(super) fn parts(
    root: &Path,
    budget: u64,
    legacy: &Path,
    upstream: &Arc<FakeUpstream>,
) -> StackParts {
    StackParts {
        root: root.to_owned(),
        budget,
        beside: None,
        legacy: legacy.to_owned(),
        upstream: upstream.clone(),
        boot: Some(BOOT),
        clock: Arc::new(ManualClock::new()),
        // The tests run the passes they look at themselves: the loop's first is an hour away.
        evict_every: Duration::from_secs(3600),
        tags: None,
        disk: disk(1 << 40, 1 << 39),
        free_floor: 10,
        read_buffers: super::READ_BUFFERS,
        limits: tierstore_limits::Manager::unlimited(),
        keep_until_named: false,
        before_count: None,
    }
}

/// Waits until nothing holds the store any more: the stack, the engine and the cache are gone,
/// and with them every lock of the store's data files.
pub(super) async fn gone(store: Weak<InProcStore>) {
    wait_until("the store is dropped", || store.upgrade().is_none()).await;
}

/// Waits until no entry of `stack` is held (the engine's fills and the front's reads are done).
pub(super) async fn settled(stack: &Stack) {
    let free = || stack.store().entries().iter().all(|info| info.holders == 0);
    wait_until("no entry is held", free).await;
}

/// The relative path of `path` under `root`, as text.
fn under(path: &Path, root: &Path) -> String {
    path.strip_prefix(root).unwrap().display().to_string()
}

/// Whether `text` is `n` lower-case hex digits.
fn is_hex(text: &str, n: usize) -> bool {
    text.len() == n && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Asserts that a file with a `[cache]` root and budget starts a stack that serves a large GET
/// through the engine: the bytes are the object's, every part the upstream answered carried the
/// object's generation, and the object is a sparse pack file
/// `packs-v2/<aa>/<bb>/<hash>.pack` of its size under the configured root.
#[tokio::test]
async fn a_cache_section_builds_a_stack_that_serves_a_large_get_through_the_engine() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-serve");
    let root = dir.path().join("new");
    let table = format!("root = \"{}\"\nbudget = \"64MiB\"", root.display());
    let settings = cache_settings(&cache_node_file(
        dir.path(),
        "http://192.0.2.1:9000",
        &table,
    ));
    let read = settings.read_path.clone().unwrap();
    assert_eq!(
        (read.root.as_path(), read.budget),
        (root.as_path(), 64 * MIB)
    );
    let bytes = object(3 * MIB, 1);
    let g = generation(0x21);
    let upstream = holding(&[("cas/big", &bytes, g)]);
    let stack = stack::start(parts(
        &read.root,
        read.budget,
        &settings.cache.path,
        &upstream,
    ));
    let stack = stack.unwrap();
    let front = Front::over("tsstack-serve-front", &stack);
    front.holds(&[("cas/big", &bytes)]).await;
    let (status, got) = front.get("cas/big").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, bytes.to_vec());
    let gets = upstream.gets();
    assert!(!gets.is_empty());
    assert!(gets.iter().all(|get| get.generation == g));
    let entry = stack.store().entry(&pack_id("cas/big", g)).unwrap();
    let data = entry.path(FileKind::Data);
    assert_eq!(std::fs::metadata(&data).unwrap().len(), 3 * MIB);
    let shown = under(&data, &root);
    let parts: Vec<&str> = shown.split('/').collect();
    assert_eq!(parts.len(), 4, "{shown}");
    assert_eq!(parts[0], "packs-v2");
    assert!(is_hex(parts[1], 2) && is_hex(parts[2], 2), "{shown}");
    let name = parts[3].strip_suffix(".pack").unwrap();
    assert!(is_hex(name, 64), "{shown}");
    assert_eq!((&name[..2], &name[2..4]), (parts[1], parts[2]));
}

/// Asserts that the budget of `packs-v2/` is half of `cache.budget` while a file of the layout of
/// the release before remains under `obj/` or `extents-v1/` (at any depth), and the whole of it
/// when neither holds one (empty directories, or none at all).
#[test]
fn the_budget_is_halved_while_digest_v1_files_exist() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-overlap");
    let legacy = dir.path().join("cache");
    assert_eq!(overlap_budget(10 * MIB, &legacy), 10 * MIB);
    std::fs::create_dir_all(legacy.join("obj/ab/cd")).unwrap();
    std::fs::create_dir_all(legacy.join("extents-v1/ab")).unwrap();
    std::fs::create_dir_all(legacy.join("packs-v2/ab")).unwrap();
    std::fs::write(legacy.join("packs-v2/ab/x.pack"), b"new").unwrap();
    assert_eq!(overlap_budget(10 * MIB, &legacy), 10 * MIB);
    std::fs::write(legacy.join("obj/ab/cd/x"), b"old").unwrap();
    assert_eq!(overlap_budget(10 * MIB, &legacy), 5 * MIB);
    std::fs::remove_file(legacy.join("obj/ab/cd/x")).unwrap();
    std::fs::write(legacy.join("extents-v1/ab/y.ext"), b"old").unwrap();
    assert_eq!(overlap_budget(10 * MIB + 1, &legacy), 5 * MIB);
}

/// Asserts what the halved budget does: with `cache.budget` of 8 MiB and a digest-v1 file left,
/// the first pass of the evictor, with two objects of 3 MiB read and no time gone by on its
/// clock, removes one whole entry and leaves 3 MiB (there is no grace window in which a restarted
/// process holds more than its budget); with no digest-v1 file the same reads fit the budget and
/// the pass removes nothing.
#[tokio::test]
async fn the_first_pass_evicts_down_to_the_halved_budget() {
    for (legacy_file, budget, removed, left) in
        [(true, 4 * MIB, 1, 3 * MIB), (false, 8 * MIB, 0, 6 * MIB)]
    {
        let name = format!("tsstack-evict-{legacy_file}");
        let dir = TestDir::under(std::env::temp_dir(), &name);
        let legacy = dir.path().join("cache");
        if legacy_file {
            std::fs::create_dir_all(legacy.join("obj/aa/bb")).unwrap();
            std::fs::write(legacy.join("obj/aa/bb/old"), b"old").unwrap();
        }
        let (a, b) = (object(3 * MIB, 2), object(3 * MIB, 3));
        let upstream = holding(&[("cas/a", &a, generation(2)), ("cas/b", &b, generation(3))]);
        let stack_parts = parts(&dir.path().join("new"), 8 * MIB, &legacy, &upstream);
        let stack = stack::start(stack_parts).unwrap();
        stack.first_take().await;
        assert_eq!(stack.budget(), budget);
        let front = Front::over(&format!("{name}-front"), &stack);
        front.holds(&[("cas/a", &a), ("cas/b", &b)]).await;
        assert_eq!(front.get("cas/a").await, (StatusCode::OK, a.to_vec()));
        assert_eq!(front.get("cas/b").await, (StatusCode::OK, b.to_vec()));
        settled(&stack).await;
        let report = stack.pass().unwrap();
        assert_eq!(report.used_before, 6 * MIB);
        assert_eq!((report.entries_removed, report.used_after), (removed, left));
    }
}

/// Asserts that a read path that shares the local cache's budget (a file without `[cache]`) keeps
/// `packs-v2/` and the local cache together within it: the budget is not halved although `obj/`
/// holds a file (it is the local cache's own layout, not a release before's); the target of a
/// pass is the budget less what the local cache holds at that pass, so with 3 MiB held of 8 MiB a
/// pass over two entries of 3 MiB removes one and leaves 3 MiB; with the floor of the file system
/// short too, the target is the lower of the two; and with the local cache holding the whole
/// budget or more, the target is 0.
#[tokio::test]
async fn a_shared_budget_leaves_packs_v2_what_the_local_cache_does_not_hold() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-shared");
    let root = dir.path().join("cache");
    std::fs::create_dir_all(root.join("obj/aa/bb")).unwrap();
    std::fs::write(root.join("obj/aa/bb/small"), b"small").unwrap();
    let (a, b) = (object(3 * MIB, 7), object(3 * MIB, 8));
    let upstream = holding(&[("cas/a", &a, generation(7)), ("cas/b", &b, generation(8))]);
    let held = Arc::new(AtomicU64::new(0));
    let beside: Held = {
        let held = held.clone();
        Arc::new(move || held.load(Ordering::SeqCst))
    };
    let space = disk(1 << 40, 1 << 39);
    let mut stack_parts = parts(&root, 8 * MIB, &root, &upstream);
    stack_parts.beside = Some(beside);
    stack_parts.disk = space.clone();
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    assert_eq!(stack.budget(), 8 * MIB);
    assert_eq!(stack.target(), 8 * MIB);
    let front = Front::over("tsstack-shared-front", &stack);
    front.holds(&[("cas/a", &a), ("cas/b", &b)]).await;
    assert_eq!(front.get("cas/a").await, (StatusCode::OK, a.to_vec()));
    assert_eq!(front.get("cas/b").await, (StatusCode::OK, b.to_vec()));
    settled(&stack).await;
    held.store(3 * MIB, Ordering::SeqCst);
    assert_eq!(stack.target(), 5 * MIB);
    let report = stack.pass().unwrap();
    assert_eq!(report.used_before, 6 * MIB);
    assert_eq!((report.entries_removed, report.used_after), (1, 3 * MIB));
    held.store(MIB, Ordering::SeqCst);
    space.set_space(100 * MIB, 8 * MIB);
    assert_eq!(stack.target(), MIB);
    space.set_space(100 * MIB, 50 * MIB);
    assert_eq!(stack.target(), 7 * MIB);
    held.store(8 * MIB, Ordering::SeqCst);
    assert_eq!(stack.target(), 0);
    held.store(9 * MIB, Ordering::SeqCst);
    assert_eq!(stack.target(), 0);
}

/// Asserts that the stack ignores the layout of the release before: with `cache.root` the
/// directory of `local_cache.path`, and an `obj/` object and an `extents-v1/` entry of the key
/// there holding other bytes, the GET is served from `packs-v2/` through the engine with the
/// upstream's bytes, and the old files are left byte for byte.
#[tokio::test]
async fn old_entries_are_ignored_and_packs_v2_is_served() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-old");
    let root = dir.path().join("cache");
    let old: [(&str, &[u8]); 4] = [
        ("obj/aa/bb/0123", b"stale whole object"),
        ("obj/aa/bb/0123.meta", b"{\"key\":\"cas/big\"}"),
        ("extents-v1/aa/bb/0123", b"stale extent"),
        ("extents-v1/aa/bb/0123.ext", b"{\"key\":\"cas/big\"}"),
    ];
    for (path, bytes) in old {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let bytes = object(2 * MIB + 5, 4);
    let g = generation(4);
    let upstream = holding(&[("cas/big", &bytes, g)]);
    let stack = stack::start(parts(&root, 64 * MIB, &root, &upstream)).unwrap();
    assert_eq!(stack.budget(), 32 * MIB);
    let front = Front::over("tsstack-old-front", &stack);
    front.holds(&[("cas/big", &bytes)]).await;
    assert_eq!(front.get("cas/big").await, (StatusCode::OK, bytes.to_vec()));
    assert!(!upstream.gets().is_empty());
    let entry = stack.store().entry(&pack_id("cas/big", g)).unwrap();
    assert!(
        entry
            .path(FileKind::Data)
            .starts_with(root.join("packs-v2"))
    );
    for (path, bytes) in old {
        assert_eq!(std::fs::read(root.join(path)).unwrap(), bytes, "{path}");
    }
}

/// Asserts that one process at a time is the evictor of a root: the first stack takes
/// `packs-v2/.lock`, a second over the same root runs without it and its pass does nothing; once
/// the first is gone, the second's next pass takes the lock.
#[tokio::test]
async fn a_second_process_cannot_become_the_evictor() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-lock");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let first = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    first.first_take().await;
    assert!(first.is_evictor());
    assert!(root.join("packs-v2/.lock").is_file());
    let second = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    second.first_take().await;
    assert!(!second.is_evictor());
    assert!(second.pass().is_none());
    assert!(!second.is_evictor());
    drop(first);
    assert!(second.pass().is_some(), "the new evictor passes at once");
    assert!(second.is_evictor());
}

/// Asserts that a pass keeps `free_floor` percent of the file system free: with a budget of
/// 64 MiB, two objects of 3 MiB read, and a file system of 100 MiB with 7 MiB free (3 MiB short of
/// its floor of 10), the target is 3 MiB and the pass removes one whole entry; with the floor free
/// the target is the budget; with a space that cannot be read, the budget too. The entry removed
/// had cells not yet committed: once the stack has stopped, no file of it is left (the pass
/// commits first, so the committer's last round writes no journal of a removed entry).
#[tokio::test]
async fn a_pass_keeps_the_free_floor_of_the_file_system() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-floor");
    let (a, b) = (object(3 * MIB, 5), object(3 * MIB, 6));
    let upstream = holding(&[("cas/a", &a, generation(5)), ("cas/b", &b, generation(6))]);
    let full = disk(100 * MIB, 7 * MIB);
    let mut stack_parts = parts(&dir.path().join("new"), 64 * MIB, dir.path(), &upstream);
    stack_parts.disk = full.clone();
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    let front = Front::over("tsstack-floor-front", &stack);
    front.holds(&[("cas/a", &a), ("cas/b", &b)]).await;
    assert_eq!(front.get("cas/a").await, (StatusCode::OK, a.to_vec()));
    assert_eq!(front.get("cas/b").await, (StatusCode::OK, b.to_vec()));
    settled(&stack).await;
    assert_eq!(stack.target(), 3 * MIB);
    let report = stack.pass().unwrap();
    assert_eq!(report.used_before, 6 * MIB);
    assert_eq!((report.entries_removed, report.used_after), (1, 3 * MIB));
    full.set_space(100 * MIB, 10 * MIB);
    assert_eq!(stack.target(), 64 * MIB);
    full.set(Quirk::SpaceFails);
    assert_eq!(stack.target(), 64 * MIB);
    let store = Arc::downgrade(stack.store());
    drop(front);
    drop(stack);
    gone(store).await;
    let files = files_of(&dir.path().join("new/packs-v2"));
    let packs = files
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "pack"));
    assert_eq!(packs.count(), 1, "{files:?}");
    for path in files.iter().filter(|path| path.extension().is_some()) {
        assert!(
            path.with_extension("pack").is_file(),
            "{path:?} without its data: {files:?}"
        );
    }
}

/// Every file under `dir`, at any depth.
fn files_of(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(files_of(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// Asserts that a stack whose root cannot be made (a file is in its place) is refused, saying
/// that it is the new cache's.
#[tokio::test]
async fn a_root_that_cannot_be_made_refuses_the_start() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-badroot");
    let root = dir.path().join("file");
    std::fs::write(&root, b"not a directory").unwrap();
    let refused = stack::start(parts(&root, MIB, &dir.path().join("cache"), &holding(&[])));
    let why = refused.err().unwrap();
    assert!(why.starts_with("the new cache: "), "{why}");
}

/// Starts a stack at `root` over `upstream`, reads `key` through a front once, then stops the
/// stack and waits until every file of the store is closed: what was read, and the path of the
/// entry's data file.
async fn read_once(
    root: &Path,
    upstream: &Arc<FakeUpstream>,
    (key, bytes): (&str, &Bytes),
    g: Generation,
) -> PathBuf {
    let stack = stack::start(parts(root, 64 * MIB, &root.join("cache"), upstream)).unwrap();
    let store = Arc::downgrade(stack.store());
    let front = Front::over(&format!("tsstack-once-{}", key.replace('/', "-")), &stack);
    front.holds(&[(key, bytes)]).await;
    let (status, _) = front.get(key).await;
    assert_eq!(status, StatusCode::OK);
    settled(&stack).await;
    let data = stack
        .store()
        .entry(&pack_id(key, g))
        .unwrap()
        .path(FileKind::Data);
    drop(front);
    drop(stack);
    gone(store).await;
    data
}

/// Asserts that a stack started again over the same root in the same boot serves an object read
/// before from the cells its journal kept, with the same bytes and no part fetched again.
#[tokio::test]
async fn restart_replays_the_journal_and_serves_journaled_cells_without_refetch() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-restart");
    let root = dir.path().join("new");
    let bytes = object(3 * MIB + 7, 5);
    let g = generation(5);
    let before = holding(&[("cas/big", &bytes, g)]);
    read_once(&root, &before, ("cas/big", &bytes), g).await;
    assert!(!before.gets().is_empty());
    let after = holding(&[("cas/big", &bytes, g)]);
    let stack = stack::start(parts(&root, 64 * MIB, &dir.path().join("cache"), &after)).unwrap();
    let front = Front::over("tsstack-restart-front", &stack);
    front.holds(&[("cas/big", &bytes)]).await;
    assert_eq!(front.get("cas/big").await, (StatusCode::OK, bytes.to_vec()));
    assert!(after.gets().is_empty(), "{:?}", after.gets());
}

/// Asserts that the entries an earlier process left are counted against the budget when the
/// lock is taken: the oldest of them is removed (its data file, journal and snapshot) until the
/// rest fit, and an entry that another process holds open is never removed. A directory of
/// `packs-v2/` that cannot be read is passed over, and the sweep goes on with the others.
#[tokio::test]
async fn entries_left_by_an_earlier_process_are_removed_oldest_first_past_the_budget() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-sweep");
    let root = dir.path().join("new");
    let (a, b, c) = (object(3 * MIB, 6), object(3 * MIB, 7), object(3 * MIB, 8));
    let (ga, gb, gc) = (generation(6), generation(7), generation(8));
    let upstream = holding(&[("cas/a", &a, ga), ("cas/b", &b, gb), ("cas/c", &c, gc)]);
    let paths = [
        read_once(&root, &upstream, ("cas/a", &a), ga).await,
        read_once(&root, &upstream, ("cas/b", &b), gb).await,
        read_once(&root, &upstream, ("cas/c", &c), gc).await,
    ];
    for (path, seconds) in paths.iter().zip([10, 20, 30]) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    // Another process holds the oldest entry open.
    let other = InProcStore::new(&root, Some(BOOT)).unwrap();
    let held = EntrySpec {
        pack: pack_id("cas/a", ga),
        size: 3 * MIB,
    };
    let _open = other.open(&held).unwrap();
    let unreadable = root.join("packs-v2/zz");
    std::fs::create_dir_all(&unreadable).unwrap();
    let mode = |m| std::fs::Permissions::from_mode(m);
    std::fs::set_permissions(&unreadable, mode(0o000)).unwrap();
    let stack = stack::start(parts(&root, 4 * MIB, &dir.path().join("cache"), &upstream)).unwrap();
    // The unreadable directory stays so until the evictor's first take has swept.
    stack.first_take().await;
    std::fs::set_permissions(&unreadable, mode(0o755)).unwrap();
    assert!(stack.is_evictor());
    let stem = |path: &PathBuf, suffix: &str| {
        let mut name = path.with_extension("").into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };
    assert!(paths[0].exists(), "the held entry is kept");
    for suffix in [".pack", ".jnl", ".meta"] {
        assert!(
            !stem(&paths[1], suffix).exists(),
            "{suffix} of the oldest unheld entry"
        );
    }
    assert!(paths[2].exists(), "the newest entry fits the budget");
}

/// Opens the pack `key` of `cells` cells in the store of `stack` and publishes every cell, as a
/// fill does: the path of its data file. Nothing holds the entry or uses it once this returns.
pub(super) fn written(stack: &Stack, key: &str, cells: u32) -> PathBuf {
    let spec = EntrySpec {
        pack: pack_id(key, generation(1)),
        size: u64::from(cells) * MIB,
    };
    stack.store().open(&spec).unwrap();
    let entry = stack.store().entry(&spec.pack).unwrap();
    for cell in entry.claim(CellRun {
        first: 0,
        count: cells,
    }) {
        entry.publish(cell, &vec![7; MIB as usize]).unwrap();
    }
    entry.path(FileKind::Data)
}

/// Asserts that the entries let go of, whose files stay on the volume, count against the budget:
/// once they take more than it, a pass removes the oldest of them (the first let go) until the
/// rest fit, and removes no open entry for them; `/metricz` shows the bytes of those left in
/// `tierstore_closed_bytes`. Catches entries let go that no pass counts or removes, which fill the
/// volume of a node that serves more packs than it keeps open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entries_let_go_count_against_the_budget_and_the_oldest_are_removed() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-closed");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &holding(&[]))).unwrap();
    stack.first_take().await;
    let front = Front::over("tsstack-closed-front", &stack);
    let mut data = Vec::new();
    for key in ["cas/a", "cas/b", "cas/c"] {
        data.push(written(&stack, key, 3));
        assert_eq!(stack.store().let_go_unused().unwrap(), 1, "{key} let go");
    }
    assert!(stack.store().entries().is_empty());
    let report = stack.pass().unwrap();
    assert!(!data[0].exists(), "the oldest entry let go is removed");
    assert!(data[1].exists() && data[2].exists(), "the newest two fit");
    let closed = stack.store().closed_bytes();
    assert!((6 * MIB..=8 * MIB).contains(&closed), "{closed}");
    assert_eq!((report.used_before, report.entries_removed), (0, 0));
    let page = front.rig.cache.metrics();
    let shown = format!("\ntierstore_closed_bytes {closed}\n");
    assert!(page.contains(&shown), "{shown} in {page}");
}

/// Asserts that a pass on a file system short of its free floor takes the room from an entry let
/// go before it touches an open one: the closed entry is removed, and the open entry keeps every
/// cell. Catches a pass that, not counting the closed entry, takes what the floor lacks from the
/// open entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_the_floor_a_pass_removes_a_closed_entry_before_an_open_one() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-closed-floor");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    // A floor of 10 MiB with 7 free: the pass lacks 3 MiB.
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &holding(&[]));
    stack_parts.disk = disk(100 * MIB, 7 * MIB);
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    let closed = written(&stack, "cas/closed", 3);
    assert_eq!(stack.store().let_go_unused().unwrap(), 1);
    let open = written(&stack, "cas/open", 3);
    let report = stack.pass().unwrap();
    assert!(!closed.exists(), "the closed entry gives the room");
    assert!(open.exists(), "the open entry is kept");
    assert_eq!(
        (
            report.used_before,
            report.entries_removed,
            report.cells_punched
        ),
        (3 * MIB, 0, 0)
    );
    assert_eq!(stack.store().closed_bytes(), 0);
}

/// Asserts that `/metricz` shows, after the cache's own counters, the families of the read path
/// with the engine's counts: the bytes the engine fetched for one read of 3 MiB, the same when the
/// page is shown again (the counts are copied once), the budget's ceiling, on Linux the
/// first-touch families of the served trees, and no second `tierstore_build_info`.
#[tokio::test]
async fn the_families_of_the_read_path_are_on_the_metrics_page() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-metrics");
    let bytes = object(3 * MIB, 9);
    let upstream = holding(&[("cas/big", &bytes, generation(9))]);
    let root = dir.path().join("new");
    let stack = stack::start(parts(&root, 64 * MIB, &dir.path().join("cache"), &upstream)).unwrap();
    let front = Front::over("tsstack-metrics-front", &stack);
    front.holds(&[("cas/big", &bytes)]).await;
    assert_eq!(front.get("cas/big").await.0, StatusCode::OK);
    let fetched = format!("tierstore_bytes_fetched_total {}\n", 3 * MIB);
    for _ in 0..2 {
        let page = front.rig.cache.metrics();
        assert!(page.contains(&fetched), "{page}");
        assert!(
            page.contains("# TYPE tierstore_gets_total counter\n"),
            "{page}"
        );
        assert!(
            page.contains("# TYPE tierstore_budget_ceiling_parts gauge\n"),
            "{page}"
        );
        assert!(
            page.contains("# TYPE tierstore_evictions_total counter\n"),
            "{page}"
        );
        assert!(!page.contains("tierstore_build_info"), "{page}");
        if cfg!(target_os = "linux") {
            for line in [
                "# TYPE tierstore_first_touch_total counter\n",
                "tierstore_first_touch_total{ready=\"yes\"} 0\n",
                "# TYPE tierstore_first_read_seconds histogram\n",
            ] {
                assert!(page.contains(line), "{line} in {page}");
            }
        }
    }
}

/// Asserts that once the trees of a stack are handed over to the instance an update started, an
/// entry still in use at the hand-over stays locked, and the first pass after its use ended lets
/// it go, so that a second stack over the same root opens it; a pass with nothing left to let go
/// changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_hand_over_a_pass_lets_go_of_an_entry_once_it_is_not_in_use() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-hand");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let first = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    first.first_take().await;
    let spec = EntrySpec {
        pack: pack_id("k", generation(1)),
        size: MIB,
    };
    let in_use = first.store().open(&spec).unwrap();
    first.served().hand_over();
    wait_until("the hand-over's let-go is done", || {
        !first.served().letting_go()
    })
    .await;
    assert_eq!(
        first.store().packs(),
        vec![spec.pack.clone()],
        "kept while in use"
    );
    let second = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    second.first_take().await;
    let locked = second.store().open(&spec).err().unwrap();
    assert!(
        matches!(
            locked,
            tierstore_fetch_api::entry::EntryError::HeldByOtherProcess { .. }
        ),
        "{locked:?}"
    );
    drop(in_use);
    assert!(first.pass().is_some());
    assert!(first.store().packs().is_empty(), "let go by the pass");
    second.store().open(&spec).unwrap();
    assert!(first.pass().is_some());
    assert!(first.store().packs().is_empty());
}

/// Asserts that the store of a started stack, on every system, opens, and holds at once, the
/// entries of 2,000 distinct packs, as a mount does for every pack of its tree for the mount's
/// life, with none refused and no bound shown; and that a pass lets go of none of them while they
/// are in use. 0.3.252 to 0.3.254 refused the 1,537th open (a count bound) on Linux, and macOS did
/// until its bound went too, which the mount server answered as an unknown pack, so no job whose
/// tree had more packs than that mounted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_store_holds_the_entries_of_a_tree_of_two_thousand_packs_at_once() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-no-bound");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    stack.first_take().await;
    let held: Vec<_> = (0..2_000)
        .map(|n| {
            let spec = EntrySpec {
                pack: pack_id(&format!("tree/p{n:05}"), generation(1)),
                size: MIB,
            };
            stack.store().open(&spec).unwrap()
        })
        .collect();
    let counts = stack.store().open_counts();
    assert_eq!(
        counts,
        tierstore_entry::inproc::OpenCounts {
            open: 2_000,
            limit: usize::MAX,
            refused: 0,
        }
    );
    assert!(stack.pass().is_some());
    assert_eq!(stack.store().packs().len(), 2_000, "none let go while held");
    drop(held);
}

/// Asserts that a pass, with no hand-over, lets go of the entries nothing uses past the bound of
/// the open entries, least recently used first and at most its cap a pass, and keeps an entry in
/// use however old: after more distinct packs than the bound were opened and let go of by their
/// users, one pass closes the cap's worth of the oldest, and the next brings the open entries
/// (each with its data file's descriptor and lock) back to the bound. A pass at the bound lets go
/// of none, and the entry kept while in use is let go by the first pass past the bound after its
/// use ended. 0.3.230 let go of none: a node kept every entry it ever opened.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_lets_go_of_the_least_recently_used_entries_past_the_bound() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-bound");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    stack.first_take().await;
    let opened = KEEP_OPEN + 100;
    let packs: Vec<_> = (0..=opened)
        .map(|n| pack_id(&format!("k{n:05}"), generation(1)))
        .collect();
    let open = |n: usize| {
        let entry = stack
            .store()
            .open(&EntrySpec {
                pack: packs[n].clone(),
                size: MIB,
            })
            .unwrap();
        entry.touch(1_000 + u64::try_from(n).unwrap(), 0);
        entry
    };
    let in_use = open(0);
    for n in 1..opened {
        drop(open(n));
    }
    assert_eq!(stack.store().packs().len(), opened);
    assert!(stack.pass().is_some());
    let mut kept = stack.store().packs();
    kept.sort();
    let mut expected = vec![packs[0].clone()];
    expected.extend_from_slice(&packs[1 + LET_GO_PER_PASS..opened]);
    assert_eq!(
        kept, expected,
        "the cap's worth of the oldest unused let go"
    );
    assert!(stack.pass().is_some());
    let mut kept = stack.store().packs();
    kept.sort();
    let mut expected = vec![packs[0].clone()];
    expected.extend_from_slice(&packs[opened - KEEP_OPEN + 1..opened]);
    assert_eq!(
        kept, expected,
        "the oldest unused let go, the one in use kept"
    );
    drop(in_use);
    assert!(stack.pass().is_some());
    assert_eq!(
        stack.store().packs().len(),
        KEEP_OPEN,
        "none let go at the bound"
    );
    drop(open(opened));
    assert!(stack.pass().is_some());
    let kept = stack.store().packs();
    assert_eq!(kept.len(), KEEP_OPEN);
    assert!(!kept.contains(&packs[0]), "let go once it was not in use");
    assert!(kept.contains(&packs[opened]));
}

/// Asserts that the let-go past a bound counts the entries it let go, and that an entry nothing
/// uses whose journal cannot be folded (a directory where its new snapshot would be written) is
/// let go all the same, as a crash leaves it, and counted as none: its data file is unlocked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_let_go_past_the_bound_counts_and_lets_go_an_entry_whose_close_fails() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-bound-fail");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    stack.first_take().await;
    let spec = |key: &str| EntrySpec {
        pack: pack_id(key, generation(1)),
        size: MIB,
    };
    drop(stack.store().open(&spec("a")).unwrap());
    assert_eq!(
        stack.served().let_go_past(1, usize::MAX),
        0,
        "none past the bound"
    );
    assert_eq!(stack.served().let_go_past(0, usize::MAX), 1);
    drop(stack.store().open(&spec("b")).unwrap());
    let blocker = stack
        .store()
        .entry(&spec("b").pack)
        .unwrap()
        .path(FileKind::SnapshotTemp);
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();
    assert_eq!(
        stack.served().let_go_past(0, usize::MAX),
        0,
        "the failed close is counted as none"
    );
    assert!(stack.store().packs().is_empty());
    std::fs::remove_dir_all(&blocker).unwrap();
}

/// An entry of `key` opened in the store of `stack` and let go of, its data file then holding
/// `mib` MiB on disk last written `seconds` after the epoch: no entry of the store counts it, and
/// no process has it open. Its data file.
pub(super) fn closed(stack: &Stack, key: &str, mib: u64, seconds: u64) -> PathBuf {
    let spec = EntrySpec {
        pack: pack_id(key, generation(1)),
        size: mib * MIB,
    };
    let entry = stack.store().open(&spec).unwrap();
    let data = stack
        .store()
        .entry(&spec.pack)
        .unwrap()
        .path(FileKind::Data);
    drop(entry);
    assert_eq!(stack.served().let_go_past(0, usize::MAX), 1);
    std::fs::write(&data, vec![1_u8; usize::try_from(mib * MIB).unwrap()]).unwrap();
    let file = std::fs::File::options().write(true).open(&data).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
    data
}

/// Asserts that a pass while the file system is short of its floor first removes the entries
/// that no process has open, oldest first, until what it lacks is freed: two entries of 1 MiB let
/// go of (as past the bound of open entries) are counted by no entry of the store, so a pass with
/// the floor free removes neither, and a pass 1 MiB short of it removes the older one (its data,
/// journal and snapshot) and keeps the newer. A pass that judged the store's open entries alone
/// would remove neither, and the floor would stay short.
#[tokio::test]
async fn a_pass_short_of_the_floor_removes_the_entries_no_process_has_open_oldest_first() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-closed");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &holding(&[]));
    let space = disk(100 * MIB, 10 * MIB);
    stack_parts.disk = space.clone();
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    let older = closed(&stack, "cas/a", 1, 10);
    let newer = closed(&stack, "cas/b", 1, 20);
    assert!(stack.store().packs().is_empty());
    assert_eq!(stack.pass().unwrap().used_before, 0);
    assert!(older.exists() && newer.exists(), "the floor is free");
    space.set_space(100 * MIB, 9 * MIB);
    assert!(stack.pass().is_some());
    for suffix in [".pack", ".jnl", ".meta"] {
        let mut name = older.with_extension("").into_os_string();
        name.push(suffix);
        assert!(!PathBuf::from(name).exists(), "{suffix} of the older entry");
    }
    assert!(newer.exists(), "what the floor lacked is freed");
}

/// Asserts that a writer beside the cache gets room from the read path through the cache: room
/// asked for no more than the floor makes nothing; room asked for 2 MiB past it finds the cache's
/// own pass freeing nothing (it holds no object) and the file system still short, so the read
/// path's room removes the entry of 3 MiB that no process has open.
#[tokio::test]
async fn the_room_a_writer_asks_of_the_cache_is_made_by_the_read_path_too() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-room");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &holding(&[]));
    stack_parts.disk = disk(100 * MIB, 10 * MIB);
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    let front = Front::over("tsstack-room-front", &stack);
    let left = closed(&stack, "cas/a", 3, 10);
    let cache = &front.rig.cache;
    front.rig.disk.set_space(100 * MIB, 10 * MIB);
    assert!(cache.share_room(stack.room()));
    let _ = cache.make_room(10 * MIB);
    assert!(left.exists(), "nothing past the floor was asked");
    let _ = cache.make_room(12 * MIB);
    assert!(!left.exists(), "the entry no process has open");
}

/// Asserts that the room of a read path removes the entries no process has open while the stack
/// runs, and does nothing once the stack is gone (the cache that holds the room does not keep
/// the stack's store): room asked while no entry is on disk removes nothing, an empty entry let go of is removed by room asked 1 MiB past the free
/// space, and another, let go of the same way, is kept when the room is asked after the stop.
#[tokio::test]
async fn the_room_of_a_read_path_does_nothing_once_its_stack_is_gone() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-room-gone");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let mut stack_parts = parts(&root, 8 * MIB, &legacy, &holding(&[]));
    stack_parts.disk = disk(100 * MIB, 10 * MIB);
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    let closed = |key: &str| {
        let spec = EntrySpec {
            pack: pack_id(key, generation(1)),
            size: MIB,
        };
        let entry = stack.store().open(&spec).unwrap();
        let data = stack
            .store()
            .entry(&spec.pack)
            .unwrap()
            .path(FileKind::Data);
        drop(entry);
        assert_eq!(stack.served().let_go_past(0, usize::MAX), 1);
        data
    };
    let room = stack.room();
    room(11 * MIB);
    assert!(
        stack.store().packs().is_empty(),
        "short, with nothing to remove"
    );
    let first = closed("a");
    room(11 * MIB);
    assert!(!first.exists(), "removed while the stack runs");
    let second = closed("b");
    let store = Arc::downgrade(stack.store());
    drop(stack);
    gone(store).await;
    room(11 * MIB);
    assert!(second.exists(), "kept once the stack is gone");
}

/// Asserts that a read path is attached to the cache with its room only when `packs-v2/` is on
/// the cache's file system: on another, the room the cache shares is still free to attach.
#[tokio::test]
async fn a_read_path_shares_its_room_only_on_the_file_system_of_the_cache() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-attach");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &holding(&[]))).unwrap();
    let nothing = || -> crate::server::local_cache::Room { Arc::new(|_| {}) };
    let elsewhere = Rig::new("tsstack-attach-elsewhere");
    stack::attach(&elsewhere.cache, &stack, false);
    assert!(elsewhere.cache.large().is_some());
    assert!(elsewhere.cache.served().is_some());
    assert!(
        elsewhere.cache.share_room(nothing()),
        "no room was attached"
    );
    let beside = Rig::new("tsstack-attach-beside");
    stack::attach(&beside.cache, &stack, true);
    assert!(
        !beside.cache.share_room(nothing()),
        "the read path's room is"
    );
}
