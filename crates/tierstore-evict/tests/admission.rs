//! `reserve` at job assignment (section 7): the 0.9 x budget rule on the resource manager's account
//! of the bytes reserved (`CacheReserved`), refused with the manager's numbers, the `oversize` and
//! `enospc` refusals, each counted by reason, reservations released when dropped, the account of
//! the cache's bytes (`CacheDisk`) never summed with the reservations, a held-only cache that
//! admits a new job because punch eviction makes the room, and the room asked of the object cache
//! beside the store before an `enospc` refusal, once for all the device lacks and again only
//! while an ask made the device give more, with no count.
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
use tierstore_limits::Resource::{CacheDisk, CacheReserved, Descriptors};
use tierstore_limits::{Charge, Manager, Refusal, Why};
use tierstore_metrics::Cache;
use tierstore_metrics::labels::AdmissionReason;

/// A budget of 100 cells: jobs may hold 90.
const BUDGET: u64 = 100 * MIB;

fn admission(store: Arc<dyn EntryStore>, free: u64) -> (Admission, Arc<Cache>) {
    let (a, m, _) = admission_on(store, free, Manager::unlimited());
    (a, m)
}

/// The admission of `store` on a device with `free` bytes free, charging the manager `limits`.
fn admission_on(
    store: Arc<dyn EntryStore>,
    free: u64,
    limits: Manager,
) -> (Admission, Arc<Cache>, Manager) {
    let m = metrics();
    let a = Admission::new(
        store,
        FakeDevice::new(free),
        EvictConfig::new(BUDGET),
        m.clone(),
        limits.clone(),
    );
    (a, m, limits)
}

/// The refusal of a job of `needed` bytes when `held` are reserved and jobs may hold `budget`.
fn over(budget: u64, held: u64, needed: u64) -> ReserveError {
    ReserveError::Budget(Refusal {
        resource: CacheReserved,
        budget,
        held,
        needed,
        in_use: held,
        why: Why::Full,
    })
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
    assert_eq!(e.to_string(), over(90 * MIB, 90 * MIB, 1).to_string());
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
        Manager::unlimited(),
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

/// Asserts that jobs may hold 900 thousandths of the budget, rounded down, and that a budget of
/// `u64::MAX` does not overflow: the limit of the manager's account. Catches a limit rounded up,
/// or one taken from the budget whole.
#[test]
fn the_limit_is_nine_tenths_of_the_budget_rounded_down_and_does_not_overflow() {
    for (budget, limit) in [
        (1000, 900),
        (999, 899),
        (u64::MAX, (u128::from(u64::MAX) * 9 / 10) as u64),
    ] {
        let a = Admission::new(
            TestStore::new(),
            FakeDevice::new(u64::MAX),
            EvictConfig::new(budget),
            metrics(),
            Manager::unlimited(),
        );
        let fits = a.reserve(limit).unwrap();
        let e = a.reserve(1).unwrap_err();
        assert_eq!(e.to_string(), over(limit, limit, 1).to_string(), "{budget}");
        drop(fits);
        assert_eq!(
            a.reserve(limit + 1).unwrap_err().reason(),
            Some(AdmissionReason::Budget),
            "{budget}"
        );
    }
}

#[test]
fn refusals_and_the_account_say_what_happened() {
    assert_eq!(
        over(5, 4, 3).to_string(),
        "cache_reserved: budget 5, held 4 (4 in use), needed 3: every item that holds it is in use"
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
        "Admission { config: EvictConfig { budget_bytes: 104857600, evict_wait_ms: 2000, grace_ms: 60000 }, held: 3, .. }"
    );
    assert!(format!("{r:?}").contains("bytes: 3"));
    let c = a.clone();
    drop(r);
    assert_eq!(c.held_bytes(), 0, "clones share one account");
}

/// The object cache beside the store, on the same device, as admission's [`Room`] sees it: it
/// holds `unused` bytes it may let go of (and others in use, which it never lets go of), and a
/// call frees what is asked of the unused, as far as they go and at most `pass` bytes (a pass that
/// stops short), raising the device's free bytes by what it freed. It notes the free bytes each
/// call asked for.
struct Beside {
    device: Arc<FakeDevice>,
    unused: Mutex<u64>,
    pass: u64,
    asked: Mutex<Vec<u64>>,
}

impl Beside {
    fn new(device: &Arc<FakeDevice>, unused: u64) -> Arc<Self> {
        Self::passes_of(device, unused, u64::MAX)
    }

    /// An object cache whose every call frees at most `pass` bytes.
    fn passes_of(device: &Arc<FakeDevice>, unused: u64, pass: u64) -> Arc<Self> {
        Arc::new(Self {
            device: device.clone(),
            unused: Mutex::new(unused),
            pass,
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
        let freed = free.saturating_sub(now).min(*unused).min(self.pass);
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
    beside_one_that_frees(unused, u64::MAX)
}

/// [`beside_the_object_cache`], with an object cache whose every pass frees at most `pass`.
fn beside_one_that_frees(
    unused: u64,
    pass: u64,
) -> (Admission, Arc<Cache>, Arc<Beside>, Arc<FakeDevice>) {
    let store = TestStore::new();
    *store.closed.lock().unwrap() = 3 * 5 * MIB;
    let device = FakeDevice::new(20 * MIB);
    let m = metrics();
    let a = Admission::new(
        store,
        device.clone(),
        EvictConfig::new(BUDGET),
        m.clone(),
        Manager::unlimited(),
    );
    let beside = Beside::passes_of(&device, unused, pass);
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
/// the object cache could let go of, and the 15 in closed entries), that the room is asked a
/// second time because the first ask freed something (and that second ask, which frees nothing,
/// is the last), and that the next reservation asks again: what was let go of is not counted
/// twice.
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
    assert_eq!(beside.asked(), vec![40 * MIB, 40 * MIB]);
    assert_eq!(beside.unused(), 0);
    // 20 now fit the 45 with the 25 held: no room is asked.
    let _fits = a.reserve(20 * MIB).unwrap();
    assert_eq!(beside.asked(), vec![40 * MIB, 40 * MIB]);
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
        Manager::unlimited(),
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
        Manager::unlimited(),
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

/// Asserts that a job over 900 thousandths of the budget is refused with the manager's refusal of
/// `cache_reserved`, word for word: its budget (the 90 MiB jobs may hold), what is held, all in
/// use, and what was needed; that the refusal is counted on the account as well as by reason; and
/// that it charges nothing. Catches a refusal that names neither the budget nor what is held, and
/// one the account of the bytes reserved does not count.
#[test]
fn a_reservation_over_90_percent_of_cache_reserved_is_refused_with_numbers() {
    let (a, m, limits) = admission_on(TestStore::new(), BUDGET, Manager::unlimited());
    let _held = a.reserve(60 * MIB).unwrap();
    let e = a.reserve(31 * MIB).unwrap_err();
    assert_eq!(
        e.to_string(),
        "cache_reserved: budget 94371840, held 62914560 (62914560 in use), needed 32505856: \
         every item that holds it is in use"
    );
    assert_eq!(
        e.to_string(),
        over(90 * MIB, 60 * MIB, 31 * MIB).to_string()
    );
    assert_eq!(refusals(&m, AdmissionReason::Budget), 1);
    let row = limits.row(CacheReserved);
    assert_eq!((row.budget, row.held, row.refusals), (BUDGET, 60 * MIB, 1));
}

/// Asserts that the bytes reserved are the manager's account of `cache_reserved`, whose budget is
/// the cache's budget, and that it, `held_bytes` and the gauge `held_bytes` agree as reservations
/// are made and dropped: all of it in use while held, nothing once the last is dropped, and a
/// refusal for `enospc` leaves it as it was. Catches a reservation the account does not hold, and
/// a drop that releases one but not the other.
#[test]
fn reservation_and_account_agree_after_drop() {
    let store = TestStore::new();
    store.insert(mem(1, 10, 0..10));
    let (a, m, limits) = admission_on(store, 30 * MIB, Manager::unlimited());
    assert!(
        limits.is_adopted(CacheReserved),
        "exported once admission is made"
    );
    let agree = |bytes: u64| {
        let row = limits.row(CacheReserved);
        assert_eq!((row.held, row.in_use, row.budget), (bytes, bytes, BUDGET));
        assert_eq!(a.held_bytes(), bytes);
        assert_eq!(m.held_bytes.with(()).get(), bytes as f64);
    };
    let first = a.reserve(25 * MIB).unwrap();
    let second = a.reserve(15 * MIB).unwrap();
    agree(40 * MIB);
    // 30 free and 10 cached: the device gives 40, all of it reserved.
    assert_eq!(
        a.reserve(MIB).unwrap_err().reason(),
        Some(AdmissionReason::Enospc)
    );
    agree(40 * MIB);
    drop(first);
    agree(15 * MIB);
    drop(second);
    agree(0);
    assert_eq!(
        limits.row(CacheReserved).refusals,
        0,
        "enospc is not the account's"
    );
}

/// Asserts that a cache whose bytes are 85 percent of its budget (data the evictor may let go of)
/// still admits a whole tree that fits 0.9 of the budget beside the bytes
/// reserved: the two accounts are never summed, the cached bytes count only as room the device can
/// give, and the reservation charges `cache_reserved` alone. Catches an admission that adds the
/// cache's bytes to the bytes reserved, which refuses every mount once the cache is 80 to 90
/// percent full, as it is by design.
#[test]
fn a_whole_tree_reservation_succeeds_when_the_cache_is_85_percent_full_of_data() {
    let store = TestStore::new();
    store.insert(mem(1, 85, 0..85));
    let limits = Manager::builder().budget(CacheDisk, BUDGET, "test").build();
    let cells = limits.fixed(Charge::of(CacheDisk, 85 * MIB));
    let (a, m, limits) = admission_on(store, 15 * MIB, limits);
    let tree = a.reserve(80 * MIB).unwrap();
    assert_eq!(tree.bytes(), 80 * MIB);
    assert_eq!(limits.held(CacheReserved), 80 * MIB);
    assert_eq!(
        limits.held(CacheDisk),
        85 * MIB,
        "the cache's bytes are not charged again"
    );
    assert_eq!(refusals(&m, AdmissionReason::Budget), 0);
    drop(cells);
}

/// Asserts that a cache whose bytes are above the manager's high mark of their own budget (95 of
/// 100 cells) does not refuse a job: admission does not evict and does not read that account, and
/// the evictor makes the room as the job's cells arrive. Catches an admission that refuses for the
/// cache's own bytes.
#[test]
fn a_cache_above_its_high_mark_still_admits_a_job() {
    let limits = Manager::builder().budget(CacheDisk, BUDGET, "test").build();
    let cells = limits.fixed(Charge::of(CacheDisk, 95 * MIB));
    let (a, _m, limits) = admission_on(TestStore::new(), BUDGET, limits);
    let job = a.reserve(50 * MIB).unwrap();
    assert_eq!(limits.held(CacheReserved), job.bytes());
    drop(cells);
}

/// Asserts that room whose first pass stops short of what the device lacks is asked again while
/// each pass frees more, and the job is admitted once the device can hold it: 20 lacking, 8 freed a
/// pass, admitted at the third ask, with nothing counted as a refusal. Catches the refusal of a
/// mount while the object cache beside the store still holds bytes nothing uses, because one pass
/// freed too little.
#[test]
fn room_that_frees_part_of_what_is_lacking_is_asked_again_until_the_job_fits() {
    let (a, m, beside, device) = beside_one_that_frees(60 * MIB, 8 * MIB);
    let _running = a.reserve(25 * MIB).unwrap();
    let job = a.reserve(30 * MIB).unwrap();
    assert_eq!(job.bytes(), 30 * MIB);
    // Each ask is for what the device has free and what it still lacks.
    assert_eq!(beside.asked(), vec![40 * MIB, 40 * MIB, 40 * MIB]);
    assert_eq!(device.free_bytes().unwrap(), 40 * MIB);
    assert_eq!(beside.unused(), 40 * MIB, "no more than what was lacking");
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
}

/// Asserts that a room that frees in several slices is asked until the shortfall is met, with no
/// count of asks: 20 lacking, 1 freed a pass, admitted at the twentieth ask, each ask for the 40
/// the device is to have free, and no more let go of than was lacking. Then, with 5 left in the
/// room, a job 10 short is refused with `enospc` after the room was asked until it had nothing
/// left: five asks that each free 1, and a sixth that frees nothing and is the last. Catches a
/// fixed count of asks that refuses a job while the room still lets go of bytes at every ask.
#[test]
fn a_room_that_frees_in_several_slices_is_asked_until_the_shortfall_is_met() {
    let (a, m, beside, device) = beside_one_that_frees(25 * MIB, MIB);
    let _running = a.reserve(25 * MIB).unwrap();
    let job = a.reserve(30 * MIB).unwrap();
    assert_eq!(job.bytes(), 30 * MIB);
    assert_eq!(beside.asked(), vec![40 * MIB; 20]);
    assert_eq!(device.free_bytes().unwrap(), 40 * MIB);
    assert_eq!(beside.unused(), 5 * MIB, "no more than what was lacking");
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);

    // 55 held and 55 the device gives: 10 more are 10 short, and the room has 5.
    let e = a.reserve(10 * MIB).unwrap_err();
    assert_eq!(beside.asked()[20..].to_vec(), vec![50 * MIB; 6]);
    assert!(matches!(
        e,
        ReserveError::Enospc { estimate, held, available }
            if estimate == 10 * MIB && held == 55 * MIB && available == 60 * MIB
    ));
    assert_eq!(beside.unused(), 0);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 1);
    assert_eq!(a.held_bytes(), 55 * MIB, "a refusal charges nothing");
}

/// Asserts the case of the second outage with its numbers, in bytes: 55,363,149,251 reserved by
/// the mounted trees, a tree of 1,195,154,334 to mount, the device giving 56,219,652,096 (its free
/// bytes and the store's use), and an object cache of 165,424,571,946 bytes beside it on the same
/// device, whose first pass frees only 200,000,000 of the 338,651,489 lacking. The tree is
/// admitted at the second ask. Catches the refusal of a mount for `enospc` while the object cache
/// beside it holds bytes it could let go of, because its one pass freed too little.
#[test]
fn the_second_outage_numbers_admit_the_tree_when_one_pass_frees_too_little() {
    let (free, closed) = (28_000_000_000, 28_219_652_096);
    let (held, estimate) = (55_363_149_251, 1_195_154_334);
    let store = TestStore::new();
    *store.closed.lock().unwrap() = closed;
    let device = FakeDevice::new(free);
    let m = metrics();
    let a = Admission::new(
        store,
        device.clone(),
        EvictConfig::new(200_000_000_000),
        m.clone(),
        Manager::unlimited(),
    );
    let beside = Beside::passes_of(&device, 165_424_571_946, 200_000_000);
    assert!(a.share_room(beside.room()));
    let _mounted = a.reserve(held).unwrap();
    assert_eq!(free + closed, 56_219_652_096);

    let tree = a.reserve(estimate).unwrap();
    assert_eq!(tree.bytes(), estimate);
    let lacking = held + estimate - (free + closed);
    assert_eq!(lacking, 338_651_489);
    assert_eq!(beside.asked(), vec![free + lacking, free + lacking]);
    assert_eq!(beside.unused(), 165_424_571_946 - lacking);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
}

/// Asserts that a job whose second look, after the room, is refused for the budget is refused
/// with the manager's numbers, and the room not asked again: 20 free and 15 in closed entries give
/// 35, a reservation of 25 is live, so one of 30 is 20 short; the room frees the device and,
/// while it runs, another job of 40 is admitted, so the second look finds 65 held and 30 more past
/// the 90 jobs may hold. Counted once, as `budget`. Catches a retry that loops on, or returns the
/// earlier `enospc`, when the account refuses after the room.
#[test]
fn a_job_refused_for_the_budget_after_the_room_is_refused_with_the_managers_numbers() {
    let store = TestStore::new();
    *store.closed.lock().unwrap() = 3 * 5 * MIB;
    let device = FakeDevice::new(20 * MIB);
    let m = metrics();
    let a = Admission::new(
        store,
        device.clone(),
        EvictConfig::new(BUDGET),
        m.clone(),
        Manager::unlimited(),
    );
    let other = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(0_u32));
    let room: Room = {
        let (a, other, asked) = (a.clone(), other.clone(), asked.clone());
        Arc::new(move |_free| {
            *asked.lock().unwrap() += 1;
            *device.free.lock().unwrap() = Some(100 * MIB);
            other.lock().unwrap().push(a.reserve(40 * MIB).unwrap());
        })
    };
    assert!(a.share_room(room));
    let _running = a.reserve(25 * MIB).unwrap();

    let e = a.reserve(30 * MIB).unwrap_err();
    assert_eq!(
        e.to_string(),
        over(90 * MIB, 65 * MIB, 30 * MIB).to_string()
    );
    assert_eq!(*asked.lock().unwrap(), 1);
    assert_eq!(refusals(&m, AdmissionReason::Budget), 1);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
    assert_eq!(a.held_bytes(), 65 * MIB);
    other.lock().unwrap().clear();
    assert_eq!(a.held_bytes(), 25 * MIB);
}

/// The admission of `store` on `device`, charging `limits`, its refusals counted in a family of
/// its own.
fn admission_of(
    store: Arc<dyn EntryStore>,
    device: Arc<FakeDevice>,
    limits: &Manager,
) -> (Admission, Arc<Cache>) {
    let m = metrics();
    let a = Admission::new(
        store,
        device,
        EvictConfig::new(BUDGET),
        m.clone(),
        limits.clone(),
    );
    (a, m)
}

/// Asserts that `charge` gives a job's bytes as a charge of `cache_reserved` and charges nothing
/// itself, and refuses at once, counted as `oversize`, a job larger than the budget, which would
/// never fit. Catches a mount larger than the cache left to wait in a queue until its deadline.
#[test]
fn charge_gives_the_bytes_charge_and_refuses_an_oversize_job_at_once() {
    let (a, m) = admission(TestStore::new(), BUDGET);
    assert_eq!(
        a.charge(30 * MIB).unwrap(),
        Charge::of(CacheReserved, 30 * MIB)
    );
    assert_eq!(a.held_bytes(), 0);
    let e = a.charge(BUDGET + 1).unwrap_err();
    assert!(
        matches!(e, ReserveError::Oversize { estimate, budget } if estimate == BUDGET + 1 && budget == BUDGET)
    );
    assert_eq!(refusals(&m, AdmissionReason::Oversize), 1);
}

/// Asserts that `adopt` admits a job whose bytes the manager charged already, without charging
/// them again: the account holds the 30 MiB once while the job lives, and none once it is dropped.
/// Catches a mount's bytes charged twice (once with its descriptors, once by the admission).
#[test]
fn adopt_admits_bytes_the_manager_charged_once() {
    let limits = Manager::unlimited();
    let (a, m) = admission_of(TestStore::new(), FakeDevice::new(BUDGET), &limits);
    let reserved = limits.try_reserve(&a.charge(30 * MIB).unwrap()).unwrap();
    let job = a.adopt(reserved).unwrap();
    assert_eq!(job.bytes(), 30 * MIB);
    assert_eq!(a.held_bytes(), 30 * MIB);
    assert_eq!(m.held_bytes.with(()).get(), (30 * MIB) as f64);
    drop(job);
    assert_eq!(a.held_bytes(), 0);
}

/// Asserts that `adopt` of bytes the device is short of asks the room beside the store for what it
/// lacks, keeping the reservation across the asks, and admits the job once the room let go of
/// enough; nothing is counted refused. The numbers are those of
/// `reserve_asks_the_legacy_cache_for_room_before_refusing`. Catches an adopted job refused with
/// `enospc` while the object cache beside holds bytes nothing uses (the outage's shape).
#[test]
fn adopt_asks_the_room_before_refusing_and_keeps_the_reservation() {
    let limits = Manager::unlimited();
    let store = TestStore::new();
    *store.closed.lock().unwrap() = 3 * 5 * MIB;
    let device = FakeDevice::new(20 * MIB);
    let (a, m) = admission_of(store, device.clone(), &limits);
    let beside = Beside::new(&device, 60 * MIB);
    assert!(a.share_room(beside.room()));
    let running = a.reserve(25 * MIB).unwrap();
    let reserved = limits.try_reserve(&a.charge(30 * MIB).unwrap()).unwrap();
    let job = a.adopt(reserved).unwrap();
    assert_eq!(job.bytes(), 30 * MIB);
    assert_eq!(a.held_bytes(), 55 * MIB);
    assert_eq!(beside.asked(), vec![40 * MIB]);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
    drop((running, job));
    assert_eq!(a.held_bytes(), 0);
}

/// Asserts that `adopt` of bytes the device cannot hold, with no room to ask, is refused with
/// `enospc` and its numbers, counted once, and releases the manager's reservation of them; and
/// that a device that cannot be read is an error, not a refusal, which releases it too. Catches a
/// refused mount whose bytes stay charged.
#[test]
fn adopt_refuses_enospc_and_releases_the_reservation() {
    let limits = Manager::unlimited();
    let (a, m) = admission_of(TestStore::new(), FakeDevice::new(10 * MIB), &limits);
    let reserved = limits.try_reserve(&a.charge(30 * MIB).unwrap()).unwrap();
    let e = a.adopt(reserved).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!(
            "0 bytes held and {} bytes needed exceed the {} bytes the cache device can give",
            30 * MIB,
            10 * MIB
        )
    );
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 1);
    assert_eq!(a.held_bytes(), 0);

    let (failing, m) = admission_of(TestStore::new(), FakeDevice::failing(), &limits);
    let reserved = limits.try_reserve(&a.charge(MIB).unwrap()).unwrap();
    let e = failing.adopt(reserved).unwrap_err();
    assert!(matches!(e, ReserveError::Device { .. }), "{e:?}");
    assert_eq!(e.reason(), None);
    assert_eq!(refusals(&m, AdmissionReason::Enospc), 0);
    assert_eq!(failing.held_bytes(), 0);
}

/// Asserts that `count_refusal` counts the manager's refusal of a request for want of the bytes it
/// would hold (`cache_disk`, the holds of a mount, or `cache_reserved`) as an admission refusal for
/// `budget`, and that of another resource not at all. Catches mounts refused for the bytes they
/// would hold that the admission's refusals never show.
#[test]
fn count_refusal_counts_only_a_refusal_of_the_bytes_as_budget() {
    let (a, m) = admission(TestStore::new(), BUDGET);
    let refusal = |resource| Refusal {
        resource,
        budget: 10,
        held: 10,
        needed: 1,
        in_use: 10,
        why: Why::WaitedOut,
    };
    a.count_refusal(&refusal(Descriptors));
    assert_eq!(refusals(&m, AdmissionReason::Budget), 0);
    a.count_refusal(&refusal(CacheDisk));
    assert_eq!(refusals(&m, AdmissionReason::Budget), 1);
    a.count_refusal(&refusal(CacheReserved));
    assert_eq!(refusals(&m, AdmissionReason::Budget), 2);
}
