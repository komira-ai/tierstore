//! The read path's entries charged on the resource manager its stack is given (`limits.rs`): the
//! resources it adopts, which `/metricz` shows whole, the one listing of the store's entries an
//! evictor's pass takes, the account of the cache's bytes (its budget, which the passes move and
//! the start and each move of more than one percent say on stderr, and what it holds: the cells
//! of the open entries as they publish, and the closed entries, those an earlier process left
//! included), and the account of the bytes whole trees reserve beside it.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use hyper::StatusCode;
use tierstore_entry::inproc::FDS_PER_ENTRY;
use tierstore_evict::EvictorLock;
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::CellRun;
use tierstore_limits::Resource::{CacheDisk, Descriptors};
use tierstore_limits::{Charge, Manager};
use tierstore_metrics::Metrics;
use tierstore_testkit::dir::TestDir;
use tracing::Level;
use tracing::subscriber::with_default;

use super::super::testing::Rig;
use super::limits::{DiskBudget, RESOURCES, said_at_start, store};
use super::stack::{self, Stack};
use super::stack_tests::{Front, disk, gone, holding, parts, settled, written};
use super::testing::{MIB, generation, object, pack_id};
use crate::server::build_info::stderr_log::LineLog;
use crate::server::runtime::limits::render as page;
use crate::server::testing::{BUCKET, KEY_ID, SECRET};
use crate::server::{Server, ServerConfig};

/// A stack over a fresh root in `dir`, with a budget of 64 MiB, charging its entries on `limits`.
fn stack_on(dir: &TestDir, limits: &Manager, upstream: &[(&str, &Bytes)]) -> Stack {
    let g = generation(0x31);
    let objects: Vec<_> = upstream.iter().map(|(k, b)| (*k, *b, g)).collect();
    let mut parts = parts(
        &dir.path().join("new"),
        64 * MIB,
        &dir.path().join("cache"),
        &holding(&objects),
    );
    parts.limits = limits.clone();
    stack::start(parts).unwrap()
}

/// Asserts that the store of the read path adopts the three resources its entries are charged, so
/// that the process's `/metricz` shows each account whole (its budget, what is held, in use,
/// unused, the peak, the waits, the refusals and the sweep's back-off) once, beside the budgets of
/// the others, and that a manager no read path adopted shows the budgets of the descriptors and
/// the memory alone. Catches a read path whose charges `/metricz` leaves out, a family shown twice,
/// and a descriptor's account shown on a node with no read path.
#[test]
fn the_store_adopts_its_resources_and_the_page_shows_them_whole() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-adopt");
    let m = Manager::unlimited();
    let unadopted = page(&m);
    assert!(
        !unadopted.contains("tierstore_resource_held"),
        "{unadopted}"
    );
    let store = store(&dir.path().join("new"), None, &m).unwrap();
    for resource in RESOURCES {
        assert!(m.is_adopted(resource), "{resource}");
    }
    // The cache's bytes are an account of holds: the files a fixed lease charges are held, and
    // only the mounts' holds are in use.
    assert!(m.counts_holds(CacheDisk));
    let held = m.fixed(Charge::of(Descriptors, 7).and(CacheDisk, 5));
    let text = page(&m);
    for family in ["held", "in_use", "unused", "in_use_peak", "sweep_stuck"] {
        let name = format!("# TYPE tierstore_resource_{family} gauge");
        assert_eq!(text.matches(&name).count(), 1, "{text}");
    }
    let samples: Vec<&str> = text
        .lines()
        .filter(|l| {
            l.starts_with("tierstore_resource_held") || l.starts_with("tierstore_resource_unused")
        })
        .collect();
    assert_eq!(
        samples,
        [
            "tierstore_resource_held{resource=\"descriptors\"} 7",
            "tierstore_resource_held{resource=\"memory\"} 0",
            "tierstore_resource_held{resource=\"cache_disk\"} 5",
            "tierstore_resource_unused{resource=\"descriptors\"} 0",
            "tierstore_resource_unused{resource=\"memory\"} 0",
            "tierstore_resource_unused{resource=\"cache_disk\"} 5",
        ]
    );
    drop((held, store));
}

/// Asserts that a stack charges the entries of its store on the manager it is given, and that the
/// process's `/metricz` shows what that manager holds: after a large GET, the descriptors held are
/// [`FDS_PER_ENTRY`] for each open entry, and the cache's bytes held are the GET's cells. Catches
/// a read path whose store charges a manager of its own, which no gauge shows.
#[tokio::test]
async fn a_stack_charges_its_entries_on_the_manager_it_is_given() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-charged");
    let bytes = object(3 * MIB, 2);
    let m = Manager::unlimited();
    let stack = stack_on(&dir, &m, &[("cas/big", &bytes)]);
    stack.first_take().await;
    let front = Front::over("tslimits-charged-front", &stack);
    front.holds(&[("cas/big", &bytes)]).await;
    assert_eq!(front.get("cas/big").await, (StatusCode::OK, bytes.to_vec()));
    settled(&stack).await;
    let open = stack.store().open_counts().open as u64;
    assert_eq!(open, 1);
    assert_eq!(m.row(Descriptors).held, FDS_PER_ENTRY);
    assert_eq!(m.row(CacheDisk).held, 3 * MIB);
    let page = page(&m);
    let line = format!("tierstore_resource_held{{resource=\"descriptors\"}} {FDS_PER_ENTRY}\n");
    assert!(page.contains(&line), "{page}");
    let line = format!(
        "tierstore_resource_held{{resource=\"cache_disk\"}} {}\n",
        3 * MIB
    );
    assert!(page.contains(&line), "{page}");
}

/// Asserts that a pass of the evictor lists the store's entries at most once: the pass that takes
/// the evictor lock once (it counts the use to remove the entries an earlier process left), a pass
/// with the cache's bytes under 90 percent of the budget not at all, and one past it once, for its
/// count of the use and for the eviction both. Catches a pass that lists every open entry three
/// times under the store's lock, and one that lists them every second with nothing to evict.
#[tokio::test]
async fn the_pass_takes_one_entries_snapshot() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-one-scan");
    let held = EvictorLock::acquire(&dir.path().join("new")).unwrap();
    let mut stack_parts = parts(
        &dir.path().join("new"),
        4 * MIB,
        &dir.path().join("cache"),
        &holding(&[]),
    );
    stack_parts.limits = Manager::unlimited();
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    assert!(!stack.is_evictor());
    drop(held);
    let before = stack.scans();
    assert!(stack.pass().is_some());
    assert!(stack.is_evictor());
    assert_eq!(stack.scans() - before, 1, "the pass that takes the lock");
    let before = stack.scans();
    assert!(stack.pass().is_some());
    assert_eq!(stack.scans() - before, 0, "a pass under 90 percent");
    written(&stack, "cas/a", 4);
    let before = stack.scans();
    assert!(stack.pass().is_some());
    assert_eq!(stack.scans() - before, 1, "a pass past 90 percent");
    assert!(stack.store().entries().is_empty(), "the entry evicted");
}

/// The lines `emit` says at info and above that name a budget, as the binary's subscriber writes
/// them.
fn said(emit: impl FnOnce()) -> Vec<String> {
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let sink = Sink::default();
    with_default(LineLog::new(sink.clone(), Level::INFO), emit);
    let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    let lines = text.lines().map(str::to_owned);
    lines.filter(|line| line.contains("budget")).collect()
}

/// Asserts that what the account of the cache's bytes holds is what the evictor counts as the
/// store's use: the cells of the open entries (a whole cell each) and the bytes of the files of the
/// closed ones, and that its budget is the budget of `packs-v2/`. Catches an account that drifts
/// from the evictor's count (a cell or a closed entry charged twice or not at all), and a budget
/// the manager never learns, which shows the cache's bytes against no limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_disk_held_equals_published_cells_plus_closed_bytes() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-disk-held");
    let m = Manager::unlimited();
    let stack = stack_on(&dir, &m, &[]);
    stack.first_take().await;
    written(&stack, "cas/closed", 3);
    assert_eq!(stack.store().let_go_unused().unwrap(), 1);
    written(&stack, "cas/open", 2);
    assert!(stack.pass().is_some());
    let closed = stack.store().closed_bytes();
    assert!(closed >= 3 * MIB, "{closed}");
    let cells: u64 = stack
        .store()
        .entries()
        .iter()
        .map(|e| e.counts.used())
        .sum();
    assert_eq!(cells, 2, "the evictor's count of the open cells");
    let row = m.row(CacheDisk);
    assert_eq!(row.held, cells * MIB + closed);
    assert_eq!(row.budget, 64 * MIB, "the budget of packs-v2/");
}

/// Asserts that each cell a fill publishes is charged to the cache's bytes as it publishes, one
/// cell at a time, with no pass of the evictor and no listing of the store's entries between.
/// Catches a charge that waits for the next pass (up to a second late) to count a fill's cells.
#[tokio::test]
async fn a_fill_is_charged_when_it_publishes_not_at_the_next_pass() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-disk-publish");
    let m = Manager::unlimited();
    let stack = stack_on(&dir, &m, &[]);
    stack.first_take().await;
    let scans = stack.scans();
    let spec = EntrySpec {
        pack: pack_id("cas/filled", generation(1)),
        size: 4 * MIB,
    };
    stack.store().open(&spec).unwrap();
    let entry = stack.store().entry(&spec.pack).unwrap();
    assert_eq!(m.row(CacheDisk).held, 0, "an open entry with no cell");
    for cell in 0..4 {
        for token in entry.claim(CellRun {
            first: cell,
            count: 1,
        }) {
            entry.publish(token, &vec![7; MIB as usize]).unwrap();
        }
        assert_eq!(
            m.row(CacheDisk).held,
            u64::from(cell + 1) * MIB,
            "cell {cell}"
        );
    }
    assert_eq!(stack.scans(), scans, "no listing of the entries");
}

/// Asserts that the entries an earlier process left on disk, which no process has open, are
/// charged to the cache's bytes when a stack starts over them (they are counted closed as it takes
/// the evictor lock), before any pass, on the manager of the new process. Catches a restarted node
/// whose account of the cache's bytes shows only what it opened since, while its volume holds the
/// packs of the process before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn left_closed_entries_are_charged_at_start() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-disk-left");
    let before = stack_on(&dir, &Manager::unlimited(), &[]);
    before.first_take().await;
    written(&before, "cas/left", 3);
    let store = Arc::downgrade(before.store());
    drop(before);
    gone(store).await;
    let m = Manager::unlimited();
    let after = stack_on(&dir, &m, &[]);
    after.first_take().await;
    assert!(after.is_evictor());
    let left = after.store().closed_bytes();
    assert!(left >= 3 * MIB, "{left}");
    let row = m.row(CacheDisk);
    assert_eq!((row.held, row.budget), (left, 64 * MIB));
}

/// Asserts that the process's `/metricz` shows the accounts of the cache's bytes and of the bytes
/// whole trees reserve, as rows of `resource="cache_disk"` and `resource="cache_reserved"`, each
/// with the budget of `packs-v2/`, beside the budget and the free floor of the cache
/// (`tierstore_cache_budget_bytes`, `tierstore_cache_free_floor_ratio`), which keep their names and
/// are shown once. Catches a reservation account no page shows, and a gauge an operator reads
/// renamed or shown twice.
#[tokio::test]
async fn cache_disk_and_cache_reserved_rows_render_beside_the_823_families_without_renaming_them() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-rows");
    let m = Manager::unlimited();
    let stack = stack_on(&dir, &m, &[]);
    stack.first_take().await;
    let rig = Rig::with("tslimits-rows-front", |_| {});
    assert!(rig.cache.route_large(stack.large()));
    let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, rig.clock.clone());
    config.cache = Some(rig.cache.clone());
    config.limits = Some(m.clone());
    let server = Server::new(Arc::new(rig.cache.clone()), config);
    let page = server.metrics_probe();
    let budget = 64 * MIB;
    for line in [
        "# TYPE tierstore_cache_budget_bytes gauge\n".to_owned(),
        format!("\ntierstore_cache_budget_bytes {budget}\n"),
        "# TYPE tierstore_cache_free_floor_ratio gauge\n".to_owned(),
        "\ntierstore_cache_free_floor_ratio 0.1\n".to_owned(),
        format!("\ntierstore_resource_budget{{resource=\"cache_disk\"}} {budget}\n"),
        format!("\ntierstore_resource_budget{{resource=\"cache_reserved\"}} {budget}\n"),
        "\ntierstore_resource_held{resource=\"cache_disk\"} 0\n".to_owned(),
        "\ntierstore_resource_held{resource=\"cache_reserved\"} 0\n".to_owned(),
        "\ntierstore_resource_refusals_total{resource=\"cache_reserved\"} 0\n".to_owned(),
    ] {
        assert_eq!(page.matches(&line).count(), 1, "{line} in {page}");
    }
}

/// Asserts that the budget of the cache's bytes is said on stderr when it moves by more than one
/// percent of the budget last said, and not otherwise: from 1000, 1010 (one percent) is not said,
/// 989 is, then 980 (less than one percent of 989) is not, and 0 is; the account has each budget
/// set, said or not. Catches a budget that changes without a word, and a line at every pass.
#[test]
fn budget_change_beyond_one_percent_is_logged() {
    let m = Manager::unlimited();
    let budget = DiskBudget::new(m.clone(), 1000);
    assert_eq!((budget.full(), m.row(CacheDisk).budget), (1000, 1000));
    let lines = said(|| {
        for target in [1010, 989, 980, 0] {
            assert_eq!(budget.follow(target), target);
            assert_eq!(m.row(CacheDisk).budget, target);
        }
    });
    assert_eq!(
        lines,
        [
            "tierstore: new cache: the budget of its bytes is now 989 bytes, was 1000 bytes (of \
             1000 at the start)",
            "tierstore: new cache: the budget of its bytes is now 0 bytes, was 989 bytes (of 1000 \
             at the start)",
        ]
    );
}

/// Asserts that a pass on a file system short of its free floor lowers the budget of the cache's
/// bytes to the pass's target and says so, and that the pass after the floor is back raises it to
/// the budget of `packs-v2/` again and says that too. Catches a budget on the manager that the
/// free floor never moves, which shows a cache within its budget on a volume that is full.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_free_floor_moves_the_budget_of_the_cache_bytes() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-disk-floor");
    let m = Manager::unlimited();
    let mut stack_parts = parts(
        &dir.path().join("new"),
        64 * MIB,
        &dir.path().join("cache"),
        &holding(&[]),
    );
    // A floor of 10 MiB with 7 free: the pass lacks 3 MiB of the 3 the open entry holds.
    let volume = disk(100 * MIB, 7 * MIB);
    stack_parts.disk = volume.clone();
    stack_parts.limits = m.clone();
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    written(&stack, "cas/open", 3);
    let lines = said(|| assert!(stack.pass().is_some()));
    assert_eq!(m.row(CacheDisk).budget, 0);
    let was = 64 * MIB;
    assert_eq!(
        lines,
        [format!(
            "tierstore: new cache: the budget of its bytes is now 0 bytes, was {was} bytes (of \
             {was} at the start)"
        )]
    );
    volume.set_space(100 * MIB, 50 * MIB);
    let lines = said(|| assert!(stack.pass().is_some()));
    assert_eq!(m.row(CacheDisk).budget, was);
    assert_eq!(
        lines,
        [format!(
            "tierstore: new cache: the budget of its bytes is now {was} bytes, was 0 bytes (of \
             {was} at the start)"
        )]
    );
}

/// Asserts that the start's line says why the volume's size could not be read when the file
/// system does not say it, in place of the floor in bytes, and that the gauges of the budget and
/// the floor are set all the same. Catches a start that says nothing of the volume, or a made-up
/// size, when `statvfs` fails.
#[test]
fn the_start_says_why_the_volume_could_not_be_read() {
    let cache = Metrics::new("test").node_cache().cache;
    let space = Err(io::Error::other("statvfs failed"));
    let dir = std::path::Path::new("/srv/cache/packs-v2");
    let lines = said(|| said_at_start(&cache, dir, (64 * MIB, 10), space, false));
    assert_eq!(
        lines,
        [
            "tierstore: new cache at /srv/cache/packs-v2: budget 67108864 bytes, free floor 10 \
             percent of the file system (the size of the volume could not be read: statvfs \
             failed), evictor: false"
        ]
    );
    assert_eq!(cache.cache_budget_bytes.with(()).get(), (64 * MIB) as f64);
    assert_eq!(cache.cache_free_floor_ratio.with(()).get(), 0.1);
}
