//! The budget of mapped tree lists, `fs.tree_list_ram_bytes`, end to end through the core: every
//! list is one page, and the rig's cap is a number of pages. The tests run the core over the
//! node's real tree store, whose lists the mount shares (they are mapped from the store's first
//! look at them and counted once), and look at the node's holds on placements. The use stamps are
//! the rig's clock, advanced between uses so that they never tie.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use super::super::placed::key_of;
use super::super::said::SAY_EVERY_MS;
use super::super::{Core, Entry, Errno, Looked};
use crate::TreeDigest;
use crate::server::local_cache::trees::testing::{fs_at, open_image};
use crate::server::local_cache::trees::{ImageRequest, PlacementId, TreeStore, TreesConfig};
use crate::server::treefs::in_process::InProcess;
use crate::server::treefs::ino;
use crate::server::treefs::table::TreeTable;
use crate::server::treefs::testing::{Built, Logged, Rig, image_named, logged};
use crate::tree_image_list::in_pages;

/// The bytes one list of the rigs takes mapped: a page.
fn page() -> u64 {
    in_pages(1)
}

/// What the core counted: the releases for the cap, those when idle, and the lists mapped past
/// the cap.
fn counted(rig: &Rig) -> [u64; 3] {
    let totals = rig.core.lists.totals();
    [totals.cap, totals.idle, totals.over_cap]
}

/// Moves the clock of `rig` a second on, so that the next use is later than every use before.
fn later(rig: &Rig) {
    rig.clock.advance(Duration::from_secs(1));
}

/// A rig over the node's real tree store, which has a placement of an image of its own at each of
/// the `at`-th group of fs locations; the core of the rig calls the store in process, and shares
/// its mapped lists.
struct Placed {
    rig: Rig,
    store: TreeStore,
    /// The placement of each image.
    ids: Vec<PlacementId>,
}

impl std::ops::Deref for Placed {
    type Target = Rig;

    fn deref(&self) -> &Rig {
        &self.rig
    }
}

/// A [`Placed`] whose core keeps at most `pages` pages of lists mapped, with an image placed at
/// each group of `locations`, the `at`-th of the list `d<at>` (`image_named`).
fn placed(name: &str, pages: u64, locations: &[&[&str]]) -> Placed {
    let mut rig = Rig::capped(name, Built::of(Vec::new()), pages * page());
    let store = {
        let handle = rig.work.handle();
        let _entered = handle.enter();
        TreeStore::open(rig.node.clone(), TreesConfig::default()).expect("a store")
    };
    let mut ids = Vec::new();
    for (at, group) in locations.iter().enumerate() {
        let bytes = Bytes::from(image_named(&format!("d{at}")));
        let request = ImageRequest {
            digest: TreeDigest::of(&bytes),
            image: open_image(bytes),
            at: group.iter().map(|path| fs_at(path)).collect(),
            ttl: None,
            ready: false,
            staged: None,
        };
        ids.push(store.create_image(request).expect("a placement").placement);
    }
    let runtime = rig.dir.path().join("run-placed");
    std::fs::create_dir_all(&runtime).unwrap();
    let asks = Arc::new(InProcess::new(
        (rig.node.clone(), Some(store.clone())),
        rig.work.handle(),
        Duration::from_secs(30),
        Arc::new(|_| {}),
    ));
    rig.core = Arc::new(Core::new(
        rig.core.settings().clone(),
        asks,
        TreeTable::create(&runtime).unwrap(),
        &runtime,
    ));
    Placed { rig, store, ids }
}

/// The root of the placement at `location`, looked up.
fn placed_at(rig: &Placed, location: &str) -> Entry {
    match rig.core.lookup(ino::ROOT, location).unwrap() {
        Looked::Found(entry) => entry,
        other => panic!("{location}: {other:?}"),
    }
}

/// The number of the tree of the `at`-th placement at `location`.
fn placed_number(rig: &Placed, at: usize, location: &str) -> u64 {
    let key = key_of(&rig.ids[at].to_string(), location).unwrap();
    rig.core.table.find(&key).unwrap()
}

/// The runs of the mount that hold the `at`-th placement in the node's tree store.
fn holds(rig: &Placed, at: usize) -> usize {
    rig.store
        .placement(&rig.ids[at])
        .map_or(0, |placement| placement.attachments)
}

/// Asserts that a list released for the cap gives the node's hold on its placement back, and the
/// placement of the list that takes its room is held: of `a` and `b`, `a`, named first, is released
/// when `b` is looked up, which the store's tree keeps mapped (the store's two lists are over the
/// cap of one page, whichever the mount holds).
#[test]
fn a_list_released_for_the_cap_gives_the_hold_on_its_placement_back() {
    let rig = placed("tfs-lists-unplace", 1, &[&["a"], &["b"]]);
    let _ = placed_at(&rig, "a");
    assert_eq!(holds(&rig, 0), 1);
    later(&rig);
    let _ = placed_at(&rig, "b");
    assert!(rig.core.trees.get(placed_number(&rig, 0, "a")).is_none());
    assert_eq!(holds(&rig, 0), 0);
    assert_eq!(holds(&rig, 1), 1);
    assert_eq!(counted(&rig)[0], 1);
}

/// Asserts that a second location of a list mapped past the cap, which another tree of the mount
/// shows already, adds nothing: no list is released for it (not even one no request holds), and it
/// is not counted or said as mapped past the cap. The store keeps both lists mapped, two pages
/// over the cap of one, so each first lookup counts a list past the cap.
#[test]
fn a_second_location_of_a_list_the_mount_shows_releases_nothing_and_is_not_counted() {
    let rig = placed("tfs-lists-second", 1, &[&["a"], &["b", "c"]]);
    let _ = placed_at(&rig, "a");
    let held = rig.core.tree(placed_number(&rig, 0, "a")).unwrap();
    later(&rig);
    let _ = placed_at(&rig, "b");
    assert_eq!(counted(&rig), [0, 0, 2]);
    drop(held);
    later(&rig);
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::WARN);
    rig.clock.advance(Duration::from_millis(SAY_EVERY_MS));
    let _ = placed_at(&rig, "c");
    assert!(rig.core.trees.get(placed_number(&rig, 0, "a")).is_some());
    assert_eq!(counted(&rig), [0, 0, 2]);
    assert_eq!(rig.core.lists.mapped.mapped().lists, 2);
    assert_eq!(log.text(), "");
}

/// Asserts that a released tree of a placement that has ended since is `ENOENT`, as after the
/// sweep for idle trees, and stays out of memory.
#[test]
fn a_released_placement_tree_whose_placement_ended_is_enoent() {
    let rig = placed("tfs-lists-ended", 1, &[&["a"], &["b"]]);
    let a = placed_at(&rig, "a");
    later(&rig);
    let _ = placed_at(&rig, "b");
    assert_eq!(holds(&rig, 0), 0);
    rig.store.release(&rig.ids[0]).unwrap();
    let _ = rig.store.sweep();
    assert_eq!(rig.core.getattr(a.attr.ino), Err(Errno::NoEnt));
    assert!(rig.core.trees.get(placed_number(&rig, 0, "a")).is_none());
}
