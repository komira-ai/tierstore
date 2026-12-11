//! The drop of a holder on the packs it names ([`EntryStore::drop_holder_on`] of the in-process
//! store): it visits the entry of each named pack alone, under the map of entries, and takes no
//! reference to any other entry, so an idle entry of another mount still looks unused (one
//! reference, the map's) while a mount closes. It forgets the holder's counters, its region and
//! its holds on each named entry, and its holds by name of each named pack that is not open
//! ([`EntryStore::hold_groups`]); a pack with neither, or an empty list, releases nothing.
//!
//! Each visit is seen as an explicit step of the store's test hooks ([`Step::Forgets`]): no test
//! races the drop.
//!
//! Catches: a drop that walks (and clones) every open entry for each mount that closes, which
//! makes the idle entries of other mounts look in use while it runs; one that releases an entry
//! it was not given, or misses one it was; one that keeps the holder's counters, or counts a pack
//! named twice or one with no entry; one that leaves a closing mount's hold by name of a pack it
//! named, which would keep that pack's closed entry for good, or ends one of a pack it did not name
//! or of another holder.

use std::sync::{Arc, Mutex};

use tierstore_fetch_api::entry::{Entry, EntryError, EntryStore};
use tierstore_fetch_api::fake::MemCounters;
use tierstore_fetch_api::ids::{HolderId, PackId};
use tierstore_fetch_api::page::CounterRegion;
use tierstore_testkit::dir::TestDir;

use super::{BOOT, MIB, open, pack, scratch, spec, store};
use crate::inproc::fold_hooks::Step;
use crate::inproc::{InProcEntry, InProcStore};

/// The packs of each store here, each of one cell (one group).
const PACKS: [&str; 5] = ["a", "b", "c", "d", "e"];

/// A store with the entries of [`PACKS`] open and holders 1 and 2 registered, and the packs whose
/// entries a drop of a holder visits, in order.
struct Rig {
    _dir: TestDir,
    store: InProcStore,
    counters: [Arc<MemCounters>; 2],
    visited: Arc<Mutex<Vec<PackId>>>,
}

impl Rig {
    fn new(name: &str) -> Self {
        let dir = scratch(name);
        let store = store(&dir, Some(BOOT));
        for name in PACKS {
            open(&store, name, MIB);
        }
        let counters = [
            Arc::new(MemCounters::new(64)),
            Arc::new(MemCounters::new(64)),
        ];
        for (id, c) in [1, 2].into_iter().zip(&counters) {
            store.register_holder(HolderId(id), c.clone()).unwrap();
        }
        let visited = Arc::new(Mutex::new(Vec::new()));
        let seen = visited.clone();
        store.hooks().watch(move |step| {
            if let Step::Forgets(pack) = step {
                seen.lock().unwrap().push(pack);
            }
        });
        Self {
            _dir: dir,
            store,
            counters,
            visited,
        }
    }

    /// Attaches holder `id`'s region at `offset` to the entry of `name`.
    fn attach(&self, name: &str, id: u64, offset: u64) -> Result<(), EntryError> {
        let region = CounterRegion { offset, groups: 1 };
        self.store.attach(&pack(name), HolderId(id), region)
    }

    fn entry(&self, name: &str) -> Arc<InProcEntry> {
        self.store.entry(&pack(name)).unwrap()
    }

    /// The packs visited since the last call.
    fn visited(&self) -> Vec<PackId> {
        std::mem::take(&mut *self.visited.lock().unwrap())
    }
}

fn packs(names: &[&str]) -> Vec<PackId> {
    names.iter().map(|n| pack(n)).collect()
}

fn unknown_holder(e: Result<(), EntryError>, id: u64) -> bool {
    matches!(e, Err(EntryError::UnknownHolder { holder }) if holder == HolderId(id))
}

#[test]
fn drop_holder_on_touches_only_the_named_packs() {
    let rig = Rig::new("drop-on-named");
    rig.attach("a", 1, 0).unwrap();
    rig.attach("c", 1, 0).unwrap();
    rig.attach("d", 2, 0).unwrap();

    assert_eq!(
        rig.store.drop_holder_on(HolderId(1), &packs(&["a", "c"])),
        2
    );
    assert_eq!(rig.visited(), packs(&["a", "c"]));
    let holders: Vec<u32> = PACKS.iter().map(|n| rig.entry(n).holders()).collect();
    assert_eq!(holders, [0, 0, 0, 1, 0]);
    // `drop_holder`, for a caller with no list, still visits every open entry.
    assert_eq!(rig.store.drop_holder(HolderId(2)), 1);
    assert_eq!(rig.visited(), packs(&PACKS));
}

#[test]
fn idle_entries_are_not_counted_in_use_while_another_mount_closes() {
    let rig = Rig::new("drop-on-idle");
    rig.attach("b", 1, 0).unwrap();
    // Nothing but the map holds the idle entry `e`: this test keeps a weak reference only.
    let idle = Arc::downgrade(&rig.entry("e"));
    assert_eq!(idle.strong_count(), 1);
    let during = Arc::new(Mutex::new(Vec::new()));
    let (seen, weak) = (during.clone(), idle.clone());
    rig.store.hooks().watch(move |step| {
        if matches!(step, Step::Forgets(_)) {
            seen.lock().unwrap().push(weak.strong_count());
        }
    });

    assert_eq!(rig.store.drop_holder_on(HolderId(1), &packs(&["b"])), 1);
    // At the one visit of the drop, the idle entry still had the map's reference alone.
    assert_eq!(*during.lock().unwrap(), [1]);
    assert_eq!(idle.strong_count(), 1);
    assert_eq!(rig.entry("b").holders(), 0);
}

#[test]
fn drop_holder_on_with_an_unknown_pack_is_a_no_op() {
    let rig = Rig::new("drop-on-unknown");
    rig.attach("a", 1, 0).unwrap();

    assert_eq!(rig.store.drop_holder_on(HolderId(1), &packs(&["nope"])), 0);
    assert!(rig.visited().is_empty());
    assert_eq!(rig.entry("a").holders(), 1);
    assert_eq!(rig.store.packs(), packs(&PACKS));
}

#[test]
fn drop_holder_on_with_an_empty_list_forgets_the_counters_and_releases_nothing() {
    let rig = Rig::new("drop-on-empty");
    rig.attach("a", 1, 0).unwrap();

    assert_eq!(rig.store.drop_holder_on(HolderId(1), &[]), 0);
    assert!(rig.visited().is_empty());
    assert_eq!(rig.entry("a").holders(), 1);
    // The counters are forgotten all the same: the holder attaches nothing more.
    assert!(unknown_holder(rig.attach("b", 1, 0), 1));
}

#[test]
fn holder_is_forgotten_on_each_named_pack() {
    let rig = Rig::new("drop-on-each");
    for name in ["a", "b", "c"] {
        rig.attach(name, 1, 0).unwrap();
    }
    rig.attach("a", 2, 8).unwrap();
    // A reader of each mount is inside group 0 of `a`.
    assert!(rig.counters[0].set(0, 3));
    assert!(rig.counters[1].set(8, 2));
    assert_eq!(rig.entry("a").group_readers(0), 5);

    // `a` named twice is released once.
    let named = packs(&["a", "b", "c", "a"]);
    assert_eq!(rig.store.drop_holder_on(HolderId(1), &named), 3);
    assert_eq!(rig.visited(), named);
    let holders: Vec<u32> = ["a", "b", "c"]
        .iter()
        .map(|n| rig.entry(n).holders())
        .collect();
    assert_eq!(holders, [1, 0, 0]);
    // Holder 1's region no longer counts; holder 2's does.
    assert_eq!(rig.entry("a").group_readers(0), 2);
    assert!(unknown_holder(rig.attach("d", 1, 0), 1));
    assert_eq!(rig.store.drop_holder_on(HolderId(1), &named), 0);
}

/// Asserts that a drop of a holder on named packs ends its group holds on the named open entries
/// and its holds by name of the named packs that are not open, each counted once, and keeps its
/// hold by name of a pack not named and another holder's hold by name of a named pack.
#[test]
fn drop_holder_on_ends_the_holds_by_name_of_the_named_packs_alone() {
    let rig = Rig::new("drop-on-by-name");
    let hold = |id, name| rig.store.hold_groups(HolderId(id), &spec(name, MIB), &[0]);
    assert_eq!(hold(1, "a").unwrap(), 1);
    for name in ["y", "z"] {
        assert_eq!(
            hold(1, name).unwrap(),
            1,
            "{name}, not open, is held by name"
        );
    }
    assert_eq!(hold(2, "z").unwrap(), 0, "a group held already");

    let named = packs(&["a", "z", "z"]);
    assert_eq!(rig.store.drop_holder_on(HolderId(1), &named), 2);
    assert_eq!(rig.visited(), packs(&["a"]), "no entry for a pack not open");
    assert_eq!(rig.entry("a").holders(), 0);
    assert_eq!(hold(3, "z").unwrap(), 0, "holder 2 still holds z");
    assert_eq!(
        hold(3, "y").unwrap(),
        0,
        "y was not named: holder 1 still holds it"
    );
    assert_eq!(rig.store.drop_holder_on(HolderId(2), &packs(&["z"])), 1);
    assert_eq!(rig.store.drop_holder_on(HolderId(3), &packs(&["z"])), 1);
    assert_eq!(hold(4, "z").unwrap(), 1, "no holder of z is left");
    assert_eq!(rig.store.drop_holder(HolderId(1)), 1, "its hold of y");
}
