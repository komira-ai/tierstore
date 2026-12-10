//! The read path's entries charged on the resource manager its stack is given (`limits.rs`): the
//! resources it adopts, which `/metricz` shows whole, and the one listing of the store's entries an evictor's pass
//! takes.

use bytes::Bytes;
use hyper::StatusCode;
use tierstore_entry::inproc::FDS_PER_ENTRY;
use tierstore_evict::EvictorLock;
use tierstore_fetch_api::entry::EntryStore as _;
use tierstore_limits::Resource::{CacheDisk, Descriptors};
use tierstore_limits::{Charge, Manager};
use tierstore_testkit::dir::TestDir;

use super::limits::{RESOURCES, store};
use super::stack::{self, Stack};
use super::stack_tests::{Front, holding, parts, settled};
use super::testing::{MIB, generation, object};
use crate::server::runtime::limits::render as page;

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
    let store = store(&dir.path().join("new"), None, m.clone()).unwrap();
    for resource in RESOURCES {
        assert!(m.is_adopted(resource), "{resource}");
    }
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
            "tierstore_resource_unused{resource=\"cache_disk\"} 0",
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

/// Asserts that a pass of the evictor lists the store's entries once, for its count of the use and
/// for the eviction both, also the pass that takes the evictor lock (and counts the use to remove
/// the entries an earlier process left). Catches a pass that lists every open entry three times
/// under the store's lock.
#[tokio::test]
async fn the_pass_takes_one_entries_snapshot() {
    let dir = TestDir::under(std::env::temp_dir(), "tslimits-one-scan");
    let held = EvictorLock::acquire(&dir.path().join("new")).unwrap();
    let stack = stack_on(&dir, &Manager::unlimited(), &[]);
    assert!(!stack.is_evictor());
    drop(held);
    let before = stack.scans();
    assert!(stack.pass().is_some());
    assert!(stack.is_evictor());
    assert_eq!(stack.scans() - before, 1, "the pass that takes the lock");
    let before = stack.scans();
    assert!(stack.pass().is_some());
    assert_eq!(stack.scans() - before, 1, "a pass of the evictor");
    assert!(stack.store().entries().is_empty());
}
