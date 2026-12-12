//! The entry store of the read path ([`Committed`]): every call of the store and of its entries
//! is passed to what they wrap and gives what it gives, and each publish that succeeds is told
//! to the committer, which wakes its loop once the pending bytes are reached.

use std::sync::Arc;
use std::time::Duration;

use tierstore_entry::inproc::{FDS_PER_ENTRY, InProcStore, OpenCounts};
use tierstore_fetch_api::entry::{EntryError, EntrySpec, EntryStore, EvictStep, Settle};
use tierstore_fetch_api::fake::{MemCounters, MemEntryStore};
use tierstore_fetch_api::ids::{CellRun, HolderId, PackId, PackKey, PackRoot};
use tierstore_fetch_api::page::CounterRegion;
use tierstore_format::ids::Generation;
use tierstore_journal::{CommitPolicy, Committer};
use tierstore_limits::{Manager, Refusal, Resource, Why};
use tierstore_testkit::dir::TestDir;

use super::committed::{Committed, Wake, Woken};

/// One cell.
const MIB: usize = 1 << 20;

fn spec(cells: u32) -> EntrySpec {
    EntrySpec {
        pack: PackId {
            key: PackKey("cas/big".to_owned()),
            root: PackRoot::Etag(Generation([3; 16])),
        },
        size: u64::from(cells) * MIB as u64,
    }
}

/// A committer, a wake and a store over a new in-memory store, with the publishes told.
fn committed() -> (Committed<dyn EntryStore>, Arc<Committer>, Arc<Wake>) {
    let committer = Arc::new(Committer::new(CommitPolicy::default()));
    let wake = Arc::new(Wake::default());
    let inner: Arc<dyn EntryStore> = Arc::new(MemEntryStore::new());
    let store = Committed::new(inner, committer.clone(), wake.clone());
    (store, committer, wake)
}

/// Runs every call of the store and of an entry it opens, in an order in which each changes
/// what the next sees, and writes down what each gave.
fn drive(store: &dyn EntryStore) -> Vec<String> {
    let mut seen = Vec::new();
    let spec = spec(2);
    let pack = spec.pack.clone();
    let entry = store.open(&spec).unwrap();
    seen.push(format!("{:?} {}", entry.pack(), entry.size()));
    seen.push(format!("{:?}", store.get(&pack).map(|e| e.size())));
    seen.push(format!("{:?}", store.packs()));
    let mut won = entry.claim(CellRun { first: 0, count: 2 }).into_iter();
    let (first, second) = (won.next().unwrap(), won.next().unwrap());
    seen.push(format!("{:?}", entry.publish(first, &vec![7; MIB])));
    entry.abandon(second);
    seen.push(format!(
        "{:?} {:?}",
        entry.state().load(0),
        entry.state().load(1)
    ));
    seen.push(format!("{:?}", entry.read_cell(0).map(|bytes| bytes.len())));
    let mut buf = vec![1; MIB];
    let read = entry.read_cell_into(0, &mut buf);
    seen.push(format!("{read:?} {:?}", buf.last()));
    let again = entry.claim(CellRun { first: 1, count: 1 }).pop().unwrap();
    entry.mark_bad(again);
    seen.push(format!("{:?}", entry.counts()));
    seen.push(format!("{}", entry.settle(1, Settle::ExpireBad)));
    seen.push(format!("{}", entry.evict_cell_cas(0, EvictStep::Begin)));
    seen.push(format!("{}", entry.group_readers(0)));
    seen.push(format!(
        "{:?}",
        entry.punch(&[CellRun { first: 0, count: 1 }])
    ));
    seen.push(format!("{}", entry.evict_cell_cas(0, EvictStep::Finish)));
    entry.touch(5_000, 0);
    seen.push(format!("{} {:?}", entry.last_use(), entry.touch_epoch(0)));
    seen.push(format!("{}", entry.fds().is_some()));
    entry.hold(HolderId(3));
    seen.push(format!("{}", entry.holders()));
    seen.push(format!(
        "{} {}",
        entry.release(HolderId(3)),
        entry.holders()
    ));
    seen.push(format!("{:?}", entry.commit_batch()));
    seen.push(format!("{:?}", store.entries()));
    let counters = Arc::new(MemCounters::new(64));
    seen.push(format!(
        "{:?}",
        store.register_holder(HolderId(4), counters)
    ));
    let region = CounterRegion {
        offset: 0,
        groups: 1,
    };
    seen.push(format!("{:?}", store.attach(&pack, HolderId(4), region)));
    // Named no pack, the drop forgets the counters and keeps the hold; one that drops every
    // entry (a wrapper that does not pass the call on) releases it here.
    seen.push(format!("{}", store.drop_holder_on(HolderId(4), &[])));
    seen.push(format!("{}", store.drop_holder(HolderId(4))));
    seen.push(format!(
        "{:?} {} {}",
        store.hold_groups(HolderId(5), &spec, &[0]),
        entry.group_held(0),
        entry.holders()
    ));
    seen.push(format!("{:?}", store.remove(&pack)));
    seen.push(format!(
        "{} {}",
        store.drop_holder(HolderId(5)),
        entry.group_held(0)
    ));
    seen.push(format!("{:?}", store.remove(&pack)));
    seen.push(format!("{:?}", store.get(&pack).is_some()));
    seen
}

/// Asserts that the same calls on the store and on a bare in-memory store give the same answers
/// one by one: open, get, packs, claim, publish, abandon, the state, a read, a read into a
/// buffer, mark bad, settle,
/// the evictor's steps and its punch, the readers, touch, the descriptors, holds, a commit,
/// the entries, the holders' calls, a hold of a group (which a removal then refuses) and a
/// removal.
#[test]
fn every_call_is_passed_to_what_it_wraps_and_gives_what_it_gives() {
    let bare = MemEntryStore::new();
    let (store, _, _) = committed();
    let wrapped = drive(&store);
    assert_eq!(wrapped, drive(&bare));
    assert_eq!(wrapped.len(), 28);
}

/// Asserts that a publish is told to the committer, and that one that fails (bytes of another
/// length than the cell's) is not.
#[test]
fn a_publish_is_told_to_the_committer_and_a_failed_one_is_not() {
    let (store, committer, _) = committed();
    let entry = store.open(&spec(2)).unwrap();
    let mut won = entry.claim(CellRun { first: 0, count: 2 }).into_iter();
    let (first, second) = (won.next().unwrap(), won.next().unwrap());
    assert!(entry.publish(first, &[1; 10]).is_err());
    assert_eq!(committer.dirty(), 0);
    entry.publish(second, &vec![1; MIB]).unwrap();
    assert_eq!(committer.dirty(), 1);
}

/// Asserts that the loop is not woken while the pending bytes are under the committer's 32 MiB,
/// and is woken by the publish that reaches them; the wake is taken by the wait that sees it.
#[test]
fn the_publish_that_reaches_the_pending_bytes_wakes_the_committers_loop() {
    let (store, _, wake) = committed();
    let entry = store.open(&spec(32)).unwrap();
    let won = entry.claim(CellRun {
        first: 0,
        count: 32,
    });
    let mut cells = won.into_iter();
    for cell in cells.by_ref().take(31) {
        entry.publish(cell, &vec![2; MIB]).unwrap();
    }
    assert_eq!(wake.wait(Duration::ZERO), Woken::default());
    entry.publish(cells.next().unwrap(), &vec![2; MIB]).unwrap();
    let woken = Woken {
        commit: true,
        stop: false,
    };
    assert_eq!(wake.wait(Duration::ZERO), woken);
    assert_eq!(wake.wait(Duration::ZERO), Woken::default());
}

/// Asserts that a stop is seen by every wait after it, with the round told before it taken once.
#[test]
fn a_stop_stays_told_and_a_round_is_taken_once() {
    let wake = Wake::default();
    wake.commit();
    wake.stop();
    let both = Woken {
        commit: true,
        stop: true,
    };
    assert_eq!(wake.wait(Duration::ZERO), both);
    let stopped = Woken {
        commit: false,
        stop: true,
    };
    assert_eq!(wake.wait(Duration::ZERO), stopped);
}

/// A manager whose budget of descriptors holds `entries` open entries.
fn entries_budget(entries: u64) -> Manager {
    Manager::builder()
        .budget(
            Resource::Descriptors,
            entries * FDS_PER_ENTRY,
            "open entries",
        )
        .build()
}

/// Asserts that an open the store refuses at its budget of open entries (one entry's descriptors,
/// held) is given as the store gives it, with the budget's numbers, each time (the first is
/// logged, then those whose count is a power of two), and that the entry held opens as ever.
#[test]
fn an_open_the_store_refuses_at_its_bound_is_given_as_the_store_gives_it() {
    let dir = TestDir::under(std::env::temp_dir(), "tscommitted-bound");
    let inner = Arc::new(
        InProcStore::new(dir.path(), None)
            .unwrap()
            .with_limits(entries_budget(1)),
    );
    let committer = Arc::new(Committer::new(CommitPolicy::default()));
    let store = Committed::new(inner.clone(), committer, Arc::new(Wake::default()));
    let held = store.open(&spec(2)).unwrap();
    let mut other = spec(1);
    other.pack.key = PackKey("cas/other".to_owned());
    let full = Refusal {
        resource: Resource::Descriptors,
        budget: FDS_PER_ENTRY,
        held: FDS_PER_ENTRY,
        needed: FDS_PER_ENTRY,
        in_use: FDS_PER_ENTRY,
        why: Why::Full,
    };
    for _ in 0..3 {
        let refused = store.open(&other).err().unwrap();
        assert!(
            matches!(&refused, EntryError::Budget { pack, refusal } if *pack == other.pack && **refusal == full),
            "{refused:?}"
        );
    }
    let counts = OpenCounts {
        open: 1,
        limit: 1,
        refused: 3,
    };
    assert_eq!(inner.open_counts(), counts);
    assert_eq!(store.open(&spec(2)).unwrap().pack(), held.pack());
}

/// Asserts that the bytes of the closed entries are the wrapped store's: the admission counts
/// them as room the evictor can give, and a wrapper that answered the trait's 0 would hide them.
#[test]
fn the_closed_bytes_are_the_wrapped_stores() {
    let dir = TestDir::under(std::env::temp_dir(), "tscommitted-closed");
    let inner = Arc::new(InProcStore::new(dir.path(), None).unwrap());
    let entry = inner.open(&spec(1)).unwrap();
    let won = entry.claim(CellRun { first: 0, count: 1 }).remove(0);
    entry.publish(won, &vec![7; MIB]).unwrap();
    drop(entry);
    assert_eq!(inner.let_go_unused().unwrap(), 1);
    assert!(inner.closed_bytes() >= MIB as u64);
    let committer = Arc::new(Committer::new(CommitPolicy::default()));
    let wrapped: Arc<dyn EntryStore> = inner.clone();
    let store = Committed::new(wrapped, committer, Arc::new(Wake::default()));
    assert_eq!(store.closed_bytes(), inner.closed_bytes());
}

/// Asserts that an open on behalf of a holder reaches the wrapped store with the holder: with a
/// budget of two entries, one held by its mount's pool and one by an entry in use, an open for no
/// holder is refused, counted refused, and the holder's open draws on its pool and opens; its
/// entry's publishes are told as any entry's. Catches a wrapper whose trait default drops the
/// holder, so that a mount admitted whole is refused part way through its opens.
#[test]
fn an_open_as_a_holder_reaches_the_wrapped_store_with_its_holder() {
    let dir = TestDir::under(std::env::temp_dir(), "tscommitted-open-as");
    let inner = Arc::new(
        InProcStore::new(dir.path(), None)
            .unwrap()
            .with_limits(entries_budget(2)),
    );
    let committer = Arc::new(Committer::new(CommitPolicy::default()));
    let store = Committed::new(inner.clone(), committer.clone(), Arc::new(Wake::default()));
    let mut other = spec(1);
    other.pack.key = PackKey("cas/other".to_owned());
    let manager = inner.limits().clone();
    let pool = tierstore_limits::Owner(9);
    let cost = tierstore_entry::inproc::open_charge(other.size);
    manager.pool(pool, manager.try_reserve(&cost).unwrap());
    let held = store.open(&spec(2)).unwrap();
    assert!(store.open(&other).is_err(), "the budget is full");
    assert_eq!(inner.open_counts().refused, 1);
    let opened = store.open_as(&other, HolderId(9)).unwrap();
    assert_eq!(opened.pack(), &other.pack);
    assert_eq!(manager.pooled(pool), Some(tierstore_limits::Charge::EMPTY));
    let won = opened.claim(CellRun { first: 0, count: 1 }).remove(0);
    opened.publish(won, &vec![7; MIB]).unwrap();
    assert_eq!(committer.dirty(), 1, "the publish was told");
    manager.refund_pool(pool);
    drop((held, opened));
}
