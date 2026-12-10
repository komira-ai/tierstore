//! `reserve` at job assignment (section 7): the 0.9 x budget rule, the `oversize` and `enospc`
//! refusals, each counted by reason, reservations released when dropped, a held-only cache
//! that admits a new job because punch eviction makes the room, and the room asked of the object
//! cache beside the store before an `enospc` refusal.
//!
//! Section 14 row: "Held-only cache: punch eviction admits a new job; admission refuses when
//! estimate exceeds 0.9 x budget".

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::sync::{Arc, Mutex};

use support::*;
use tierstore_evict::{Admission, CacheDevice, EvictConfig, ReserveError, Room, Statvfs};
use tierstore_fetch_api::cell::CellState::{Absent, Present};
use tierstore_fetch_api::entry::{Entry, EntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_metrics::Cache;
use tierstore_metrics::labels::AdmissionReason;

/// A budget of 100 cells: jobs may hold 90.
const BUDGET: u64 = 100 * MIB;

fn admission(store: Arc<dyn EntryStore>, free: u64) -> (Admission, Arc<Cache>) {
    let m = metrics();
    let a = Admission::new(
        store,
        FakeDevice::new(free),
        EvictConfig::new(BUDGET),
        m.clone(),
    );
    (a, m)
}

fn refusals(m: &Cache, reason: AdmissionReason) -> u64 {
    m.admission_refusals_total.with(reason).get()
}

#[test]
fn jobs_are_admitted_up_to_nine_tenths_of_the_budget_and_no_further() {
    let (a, m) = admission(TestStore::new(), BUDGET);
    let first = a.reserve(60 * MIB).unwrap();
    assert_eq!(first.bytes(), 60 * MIB);
    // Exactly at the limit is admitted.
    let second = a.reserve(30 * MIB).unwrap();
    assert_eq!(a.held_bytes(), 90 * MIB);
    assert_eq!(m.held_bytes.with(()).get(), (90 * MIB) as f64);

    let e = a.reserve(1).unwrap_err();
    assert!(matches!(
        e,
        ReserveError::Budget { estimate: 1, held, limit } if held == 90 * MIB && limit == 90 * MIB
    ));
    assert_eq!(e.reason(), Some(AdmissionReason::Budget));
    assert_eq!(refusals(&m, AdmissionReason::Budget), 1);
    assert_eq!(a.held_bytes(), 90 * MIB, "a refusal charges nothing");

    // A job that ends releases its bytes.
    drop(first);
    assert_eq!(a.held_bytes(), 30 * MIB);
    assert_eq!(m.held_bytes.with(()).get(), (30 * MIB) as f64);
    let third = a.reserve(60 * MIB).unwrap();
    drop((second, third));
    assert_eq!(a.held_bytes(), 0);
    assert_eq!(m.held_bytes.with(()).get(), 0.0);
}

#[test]
fn a_needed_set_larger_than_the_budget_is_refused_as_oversize() {
    let (a, m) = admission(TestStore::new(), BUDGET);
    let e = a.reserve(BUDGET + 1).unwrap_err();
    assert!(
        matches!(e, ReserveError::Oversize { estimate, budget } if estimate == BUDGET + 1 && budget == BUDGET)
    );
    assert_eq!(e.reason(), Some(AdmissionReason::Oversize));
    assert_eq!(refusals(&m, AdmissionReason::Oversize), 1);
    // The whole budget is not oversize, but it is over 0.9 of it.
    let e = a.reserve(BUDGET).unwrap_err();
    assert_eq!(e.reason(), Some(AdmissionReason::Budget));
    assert_eq!(refusals(&m, AdmissionReason::Oversize), 1);
    // A job needing nothing new is always admitted.
    assert_eq!(a.reserve(0).unwrap().bytes(), 0);
}

#[test]
fn a_device_that_cannot_hold_the_reserved_bytes_refuses_as_enospc() {
    let store = TestStore::new();
    // 10 cells cached; with 20 free the device can give the cache 30.
    store.insert(mem(1, 10, 0..10));
    let (a, m) = admission(store, 20 * MIB);
    let _held = a.reserve(25 * MIB).unwrap();
    let ok = a.reserve(5 * MIB).unwrap();
    let e = a.reserve(1).unwrap_err();
    assert!(matches!(
        e,
        ReserveError::Enospc { estimate: 1, held, available } if held == 30 * MIB && available == 30 * MIB
    ));
    assert_eq!(e.reason(), Some(AdmissionReason::Enospc));
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 1);
    assert_eq!(refusals(&m, AdmissionReason::Budget), 0);
    drop(ok);
    assert!(a.reserve(5 * MIB).is_ok());
}

/// The bytes of the store's closed entries (entries no process has open, whose files stay on the
/// device) count with the cached cells as room the device can give: the evictor removes them
/// first. Catches an admission that refuses every tree with `enospc` on a device full of them.
#[test]
fn the_closed_entries_of_the_store_count_as_room_the_device_can_give() {
    let store = TestStore::new();
    store.insert(mem(1, 10, 0..10));
    *store.closed.lock().unwrap() = 40 * MIB;
    // 20 free, 10 cached in open entries, 40 in closed ones: the device can give the cache 70.
    let (a, m) = admission(store, 20 * MIB);
    let _held = a.reserve(70 * MIB).unwrap();
    let e = a.reserve(1).unwrap_err();
    assert!(matches!(
        e,
        ReserveError::Enospc { estimate: 1, held, available }
            if held == 70 * MIB && available == 70 * MIB
    ));
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 1);
}

#[test]
fn a_device_whose_space_cannot_be_read_is_an_error_not_a_refusal() {
    let m = metrics();
    let a = Admission::new(
        TestStore::new(),
        FakeDevice::failing(),
        EvictConfig::new(BUDGET),
        m.clone(),
    );
    let e = a.reserve(MIB).unwrap_err();
    assert_eq!(
        e.to_string(),
        "reading the free space of the cache device: statvfs failed"
    );
    assert_eq!(e.reason(), None);
    for r in [
        AdmissionReason::Budget,
        AdmissionReason::Enospc,
        AdmissionReason::Oversize,
    ] {
        assert_eq!(refusals(&m, r), 0);
    }
    assert_eq!(a.held_bytes(), 0);
}

#[test]
fn a_held_only_cache_admits_a_new_job_and_punch_eviction_makes_its_room() {
    // The cache is full: 96 cells, all in entries mounts hold. The running jobs reserved what
    // they needed of them, 40 cells; the rest of the held cells are cold.
    let store = TestStore::new();
    let mut held = Vec::new();
    for n in 1..=3 {
        let e = mem(n, 32, 0..32);
        e.hold(HolderId(u64::from(n)));
        e.touch(u64::from(n) * 1_000, 0);
        e.touch(u64::from(n) * 10_000, 1);
        store.insert(e.clone());
        held.push(e);
    }
    let (a, m) = admission(store.clone(), 4 * MIB);
    let _running = a.reserve(40 * MIB).unwrap();

    // A new job needing 40 more cells fits 0.9 x 100 with the 40 held.
    let job = a.reserve(40 * MIB).unwrap();
    // One needing 11 more beyond that does not.
    assert_eq!(
        a.reserve(11 * MIB).unwrap_err().reason(),
        Some(AdmissionReason::Budget)
    );
    assert_eq!(refusals(&m, AdmissionReason::Budget), 1);

    // The evictor makes the new job's room by punching the held entries' coldest groups: no
    // held entry is removed.
    let rig = Rig::plain(store.clone());
    let r = rig.evictor.evict(BUDGET - job.bytes()).unwrap();
    assert_eq!(r.entries_removed, 0);
    assert!(store.removals.lock().unwrap().is_empty());
    assert_eq!(r.cells_punched, 48);
    assert!(r.used_after <= BUDGET - job.bytes());
    // The cold groups (group 0 of each) went first.
    for e in &held {
        assert_eq!(states(e.as_ref(), [0, 15]), [Absent, Absent]);
        assert_eq!(state(e.as_ref(), 16), Present);
        assert_eq!(e.holders(), 1);
    }
}

#[test]
fn statvfs_reads_the_free_space_of_the_cache_directory() {
    let dir = scratch("statvfs");
    assert!(Statvfs::new(dir.path()).free_bytes().unwrap() > 0);
    let missing = Statvfs::new(dir.path().join("missing"));
    assert_eq!(
        missing.free_bytes().unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn the_admit_limit_rounds_down_and_does_not_overflow() {
    assert_eq!(EvictConfig::new(1000).admit_limit(), 900);
    assert_eq!(EvictConfig::new(999).admit_limit(), 899);
    assert_eq!(
        EvictConfig::new(u64::MAX).admit_limit(),
        (u128::from(u64::MAX) * 9 / 10) as u64
    );
    let c = EvictConfig {
        admit_permille: 2000,
        ..EvictConfig::new(u64::MAX)
    };
    assert_eq!(c.admit_limit(), u64::MAX);
}

#[test]
fn refusals_and_the_account_say_what_happened() {
    let budget = ReserveError::Budget {
        estimate: 3,
        held: 4,
        limit: 5,
    };
    assert_eq!(
        budget.to_string(),
        "4 bytes held and 3 bytes needed exceed 5 bytes, 0.9 of the budget"
    );
    let oversize = ReserveError::Oversize {
        estimate: 7,
        budget: 6,
    };
    assert_eq!(
        oversize.to_string(),
        "7 bytes needed exceed the cache budget of 6 bytes"
    );
    let enospc = ReserveError::Enospc {
        estimate: 1,
        held: 2,
        available: 2,
    };
    assert_eq!(
        enospc.to_string(),
        "2 bytes held and 1 bytes needed exceed the 2 bytes the cache device can give"
    );
    let (a, _) = admission(TestStore::new(), BUDGET);
    let r = a.reserve(3).unwrap();
    assert_eq!(
        format!("{a:?}"),
        "Admission { config: EvictConfig { budget_bytes: 104857600, admit_permille: 900, evict_wait_ms: 2000, grace_ms: 60000 }, held: 3, .. }"
    );
    assert!(format!("{r:?}").contains("bytes: 3"));
    let c = a.clone();
    drop(r);
    assert_eq!(c.held_bytes(), 0, "clones share one account");
}

/// The object cache beside the store, on the same device, as admission's [`Room`] sees it: it
/// holds `unused` bytes it may let go of (and others in use, which it never lets go of), and a
/// call frees what is asked of the unused, as far as they go, raising the device's free bytes by
/// what it freed. It notes the free bytes each call asked for.
struct Beside {
    device: Arc<FakeDevice>,
    unused: Mutex<u64>,
    asked: Mutex<Vec<u64>>,
}

impl Beside {
    fn new(device: &Arc<FakeDevice>, unused: u64) -> Arc<Self> {
        Arc::new(Self {
            device: device.clone(),
            unused: Mutex::new(unused),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn room(self: &Arc<Self>) -> Room {
        let beside = self.clone();
        Arc::new(move |free| beside.make_room(free))
    }

    fn make_room(&self, free: u64) {
        self.asked.lock().unwrap().push(free);
        let mut device = self.device.free.lock().unwrap();
        let Some(now) = *device else {
            return;
        };
        let mut unused = self.unused.lock().unwrap();
        let freed = free.saturating_sub(now).min(*unused);
        *unused -= freed;
        *device = Some(now + freed);
    }

    fn asked(&self) -> Vec<u64> {
        self.asked.lock().unwrap().clone()
    }

    fn unused(&self) -> u64 {
        *self.unused.lock().unwrap()
    }
}

/// The device of the room tests: 20 cells free, and the store's three closed entries of 5 cells
/// each on it. The admission of the store on it, with `beside` holding `unused` cells that may go
/// attached as its room, and the room's device.
fn beside_the_object_cache(unused: u64) -> (Admission, Arc<Cache>, Arc<Beside>, Arc<FakeDevice>) {
    let store = TestStore::new();
    *store.closed.lock().unwrap() = 3 * 5 * MIB;
    let device = FakeDevice::new(20 * MIB);
    let m = metrics();
    let a = Admission::new(store, device.clone(), EvictConfig::new(BUDGET), m.clone());
    let beside = Beside::new(&device, unused);
    assert!(a.share_room(beside.room()));
    (a, m, beside, device)
}

/// Asserts that a reservation the device is short of is admitted once the object cache beside it
/// has let go of what nothing uses: 20 free and 15 in closed entries give 35, a reservation of 25
/// is live, so one of 30 is 20 short; the room is asked once, for the device to have 40 free (the
/// 20 it has and the 20 it lacks), frees the 20 of the 60 it may let go of, and the 30 are
/// admitted, with nothing counted as a refusal. Catches an admission that refuses with `enospc`
/// while the device holds an object cache that nothing uses.
#[test]
fn reserve_asks_the_legacy_cache_for_room_before_refusing() {
    let (a, m, beside, device) = beside_the_object_cache(60 * MIB);
    let running = a.reserve(25 * MIB).unwrap();
    assert!(beside.asked().is_empty(), "the first fits: no room asked");

    let job = a.reserve(30 * MIB).unwrap();
    assert_eq!(job.bytes(), 30 * MIB);
    assert_eq!(a.held_bytes(), 55 * MIB);
    assert_eq!(
        beside.asked(),
        vec![40 * MIB],
        "asked once, for what is lacking"
    );
    assert_eq!(beside.unused(), 40 * MIB, "no more than what was lacking");
    assert_eq!(device.free_bytes().unwrap(), 40 * MIB);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
    assert_eq!(running.bytes(), 25 * MIB);
}

/// Asserts that when the object cache beside the store has nothing it may let go of (every object
/// it holds is in use), the reservation is still refused with `enospc`, the numbers read after the
/// room was asked, and counted once: the room is asked once, nothing is taken from what is in use,
/// and the live reservation of 25 is untouched.
#[test]
fn reserve_refuses_when_the_legacy_cache_has_only_objects_in_use() {
    let (a, m, beside, device) = beside_the_object_cache(0);
    let running = a.reserve(25 * MIB).unwrap();
    let e = a.reserve(30 * MIB).unwrap_err();
    assert!(matches!(
        e,
        ReserveError::Enospc { estimate, held, available }
            if estimate == 30 * MIB && held == 25 * MIB && available == 35 * MIB
    ));
    assert_eq!(beside.asked(), vec![40 * MIB]);
    assert_eq!(device.free_bytes().unwrap(), 20 * MIB, "nothing was freed");
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 1);
    assert_eq!(running.bytes(), 25 * MIB);
    assert_eq!(a.held_bytes(), 25 * MIB, "a refusal charges nothing");
}

/// Asserts that room that frees less than the device lacks still ends in a refusal, whose
/// `available` is what the device can give after the room was made (20 free, then 30 with the 10
/// the object cache could let go of, and the 15 in closed entries), and that the next reservation
/// asks again: what was let go of is not counted twice.
#[test]
fn room_that_frees_less_than_is_lacking_is_refused_with_what_it_made() {
    let (a, m, beside, _device) = beside_the_object_cache(10 * MIB);
    let _running = a.reserve(25 * MIB).unwrap();
    let e = a.reserve(30 * MIB).unwrap_err();
    assert!(matches!(
        e,
        ReserveError::Enospc { held, available, .. }
            if held == 25 * MIB && available == 45 * MIB
    ));
    assert_eq!(beside.asked(), vec![40 * MIB]);
    assert_eq!(beside.unused(), 0);
    // 20 now fit the 45 with the 25 held: no room is asked.
    let _fits = a.reserve(20 * MIB).unwrap();
    assert_eq!(beside.asked(), vec![40 * MIB]);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 1);
}

/// Asserts that the room is asked only before a refusal for `enospc`: not for a reservation that
/// fits, not for one over 0.9 of the budget (`budget`, which no room on the device changes), not
/// for one over the whole budget (`oversize`); and that it is attached once only.
#[test]
fn the_room_is_asked_only_before_an_enospc_refusal_and_attached_once() {
    let (a, m, beside, _device) = beside_the_object_cache(60 * MIB);
    let _running = a.reserve(25 * MIB).unwrap();
    assert_eq!(
        a.reserve(70 * MIB).unwrap_err().reason(),
        Some(AdmissionReason::Budget)
    );
    assert_eq!(
        a.reserve(BUDGET + 1).unwrap_err().reason(),
        Some(AdmissionReason::Oversize)
    );
    assert!(beside.asked().is_empty());
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
    assert!(!a.share_room(beside.room()), "attached once only");
}

/// Asserts that a device whose free space cannot be read once the room was made is an error, not
/// a refusal, as when it cannot be read at first.
#[test]
fn a_device_that_cannot_be_read_after_the_room_is_an_error_not_a_refusal() {
    let device = FakeDevice::new(20 * MIB);
    let m = metrics();
    let a = Admission::new(
        TestStore::new(),
        device.clone(),
        EvictConfig::new(BUDGET),
        m.clone(),
    );
    let failing: Room = {
        let device = device.clone();
        Arc::new(move |_| *device.free.lock().unwrap() = None)
    };
    assert!(a.share_room(failing));
    let e = a.reserve(25 * MIB).unwrap_err();
    assert_eq!(
        e.to_string(),
        "reading the free space of the cache device: statvfs failed"
    );
    assert_eq!(e.reason(), None);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
    assert_eq!(a.held_bytes(), 0);
}

/// Asserts the case of the outage with its numbers, in bytes: 49,959,890,141 held by the mounted
/// trees, a tree of 2,830,258,851 to mount, the device's free bytes and the closed entries of the
/// store giving 50,056,925,184, and an object cache of 173 GB nothing uses on the same device. The
/// tree is admitted: the room is asked once, for the 2,733,223,808 bytes lacking past the free
/// ones, and frees no more. Catches the refusal of every mount of a node whose object cache has
/// filled its device.
#[test]
fn the_outage_numbers_admit_the_tree_once_the_object_cache_lets_go() {
    let (free, closed) = (23_300_000_000, 26_756_925_184);
    let (held, estimate) = (49_959_890_141, 2_830_258_851);
    let store = TestStore::new();
    *store.closed.lock().unwrap() = closed;
    let device = FakeDevice::new(free);
    let m = metrics();
    let a = Admission::new(
        store,
        device.clone(),
        EvictConfig::new(200_000_000_000),
        m.clone(),
    );
    let beside = Beside::new(&device, 173_000_000_000);
    assert!(a.share_room(beside.room()));
    let _mounted = a.reserve(held).unwrap();
    assert_eq!(free + closed, 50_056_925_184);

    let tree = a.reserve(estimate).unwrap();
    assert_eq!(tree.bytes(), estimate);
    let lacking = held + estimate - (free + closed);
    assert_eq!(lacking, 2_733_223_808);
    assert_eq!(beside.asked(), vec![free + lacking]);
    assert_eq!(beside.unused(), 173_000_000_000 - lacking);
    assert_eq!(a.held_bytes(), 52_790_148_992);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
}
