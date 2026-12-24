//! The trees served in this process (`InProcTree`, through `ServedTrees::in_process`): a session
//! holds every pack of its tree until it goes, a tree whose bytes the admission refuses or whose
//! pack cannot be opened is not served and holds nothing, a read names what it cannot read, and
//! the hand-over lets go of the packs.

use std::future::Future as _;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Wake, Waker};

use tierstore_entry::inproc::{FDS_PER_ENTRY, InProcStore};
use tierstore_fetch_api::clock::MonotonicClock;
use tierstore_fetch_api::engine::Engine;
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::fake::FakeEngine;
use tierstore_fetch_api::ids::{CellRun, ClientId, HolderId, PackId};
use tierstore_fetch_api::list::{ListL2 as _, NodeIndex};
use tierstore_limits::{Blocking, BoxFuture, Charge, Manager, Resource};
use tierstore_list::TreeListL2;
use tierstore_testkit::dir::TestDir;
use tokio::sync::watch;

use super::{InProcTree, ReadFailure, TreeParts};
use crate::TreeDigest;
use crate::blocking::WorkLane;
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::served::ServeError;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::{until, wait_until};
use crate::server::provider::testing::{list_of, sidecar_of};
use crate::{BlobSource, ListEntry, ListKind, Mode};

/// The pack of the tests: three blobs, 6000 bytes, one cell.
fn pack() -> Pack {
    Pack::new("cas/pack/one", &[1000, 2000, 3000])
}

/// The L2 list of the provider's tree of `pack`, with `extra` files in packs of their own, and
/// the tree's digest.
fn list(pack: &Pack, extra: &[(&str, &str)]) -> (TreeDigest, Arc<TreeListL2<Vec<u8>>>) {
    let mut tree = list_of(pack);
    for (path, key) in extra {
        tree.entries.push(ListEntry {
            path: (*path).to_owned(),
            kind: ListKind::File {
                mode: Mode::new(0o644).unwrap(),
                size: 10,
                source: Some(BlobSource {
                    key: Arc::from(*key),
                    offset: 0,
                }),
                sha256: Some(TreeDigest::of(&[0u8; 10])),
            },
        });
    }
    let v2 = tree.encode_v2().unwrap();
    let list = TreeListL2::open(sidecar_of(pack, &v2)).unwrap();
    (TreeDigest::of(&v2), Arc::new(list))
}

/// Every pack of `list`, by number.
fn packs(list: &TreeListL2<Vec<u8>>) -> Vec<PackId> {
    (0..list.pack_count())
        .map(|pack| PackId {
            key: list.pack_record(pack).unwrap().key,
            root: list.pack_root(pack).unwrap(),
        })
        .collect()
}

/// The holders of the entry of `pack`, 0 for none.
fn holders(served: &Served, pack: &PackId) -> u32 {
    served.store.entry(pack).map_or(0, |entry| entry.holders())
}

/// The node at `path` (names joined by `/`) of `list`.
fn node(list: &TreeListL2<Vec<u8>>, path: &str) -> NodeIndex {
    path.split('/').fold(NodeIndex(0), |dir, name| {
        list.children(dir)
            .unwrap()
            .map(NodeIndex)
            .find(|child| list.node(*child).unwrap().name == name.as_bytes())
            .unwrap()
    })
}

/// Asserts that a session holds every pack of its tree once, that a second source of the tree
/// shares it with no second hold, and that the holds go once every source is released and the
/// session is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_holds_every_pack_once_until_it_goes() {
    let served = Served::in_process("served-inproc-holds", 1 << 30, 1 << 40);
    let pack = pack();
    let (digest, list) = list(&pack, &[("two/file", "cas/pack/two")]);
    served.trees.known(digest, "jobs/a", list.clone());
    served.trees.known(digest, "jobs/b", list.clone());
    let session = served.trees.open(&digest).await.unwrap();
    let again = served.trees.open(&digest).await.unwrap();
    assert!(Arc::ptr_eq(&session, &again));
    let ids = packs(&list);
    assert_eq!(ids.len(), 2);
    for id in &ids {
        assert_eq!(holders(&served, id), 1, "{id:?}");
    }
    assert!(served.trees.reserved() > 0);
    assert!(served.trees.release("jobs/a"));
    assert!(served.trees.release("jobs/b"));
    assert!(served.trees.at("jobs/a").is_none());
    drop((session, again));
    for id in &ids {
        assert_eq!(holders(&served, id), 0, "{id:?}");
    }
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that a tree whose bytes the admission refuses (a cache of 1 byte, whose held limit is
/// 0) is not served: the open is refused, no pack of it is held, and nothing is reserved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_the_admission_refuses_is_not_opened_and_holds_nothing() {
    let served = Served::in_process("served-inproc-refused", 1, 1 << 40);
    let pack = pack();
    let (digest, list) = list(&pack, &[]);
    served.trees.known(digest, "jobs", list.clone());
    let refused = served.trees.open(&digest).await.err().unwrap();
    assert!(matches!(refused, ServeError::Refused(_)), "{refused:?}");
    assert_eq!(holders(&served, &packs(&list)[0]), 0);
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that a tree with a pack whose entry cannot be opened (an entry of the same pack with
/// another size) is not served: the open fails naming the pack, the packs opened before it are
/// released, and the reservation is given back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pack_that_cannot_be_opened_fails_the_open_and_releases_the_packs_before_it() {
    let served = Served::in_process("served-inproc-unopened", 1 << 30, 1 << 40);
    let pack = pack();
    let (digest, list) = list(&pack, &[("two/file", "cas/pack/two")]);
    let ids = packs(&list);
    let size = list.pack_record(1).unwrap().pack_size;
    let _ = served
        .store
        .open(&EntrySpec {
            pack: ids[1].clone(),
            size: size + 1,
        })
        .unwrap();
    served.trees.known(digest, "jobs", list.clone());
    let failed = served.trees.open(&digest).await.err().unwrap();
    let ServeError::Open(why) = failed else {
        panic!("{failed:?}");
    };
    assert!(why.starts_with("pack 1: "), "{why}");
    assert_eq!(holders(&served, &ids[0]), 0);
    assert_eq!(holders(&served, &ids[1]), 0);
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that a read in this process of a node that is not a file with bytes (a directory, a
/// link, an empty file, a node past the list's end) is refused naming the node, that a read at or
/// past a file's end gives no bytes, and that none of them waits on the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_of_what_is_not_a_file_with_bytes_is_refused_and_one_past_the_end_is_empty() {
    let served = Served::in_process("served-inproc-unreadable", 1 << 30, 1 << 40);
    let pack = pack();
    let (digest, list) = list(&pack, &[]);
    served.trees.known(digest, "jobs", list.clone());
    let session = served.trees.open(&digest).await.unwrap();
    let past = NodeIndex(u64::from(u32::MAX));
    for unreadable in [
        node(&list, "bin"),
        node(&list, "link"),
        node(&list, "zero"),
        past,
    ] {
        let refused = session.read(unreadable, 0, 16).await.unwrap_err();
        assert!(
            matches!(refused, ReadFailure::Unreadable(n) if n == unreadable),
            "{refused:?}"
        );
        assert_eq!(
            refused.to_string(),
            format!("the node {unreadable:?} is not a file of the tree read in this process")
        );
    }
    let tool = node(&list, "bin/tool");
    assert_eq!(
        session.read(tool, 1000, 16).await.unwrap(),
        Vec::<u8>::new()
    );
    assert_eq!(
        session.read(tool, 5000, 16).await.unwrap(),
        Vec::<u8>::new()
    );
    assert!(served.engine.waits().is_empty());
}

/// Asserts that a tree opened directly holds every pack for its holder, that its loss is not
/// reported once it is dropped (the waiter stays pending), and that dropping it releases the
/// holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_dropped_before_it_is_lost_releases_its_holds_and_never_reports_a_loss() {
    let dir = TestDir::under(std::env::temp_dir(), "served-inproc-dropped");
    let store = Arc::new(InProcStore::new(dir.path(), None).unwrap());
    let pack = pack();
    let (_, list) = list(&pack, &[]);
    let holder = HolderId(7);
    let tree = InProcTree::open(TreeParts {
        list: list.clone(),
        store: store.clone(),
        engine: Arc::new(FakeEngine::new()) as Arc<dyn Engine>,
        clock: Arc::new(MonotonicClock::new()),
        holder,
        client: ClientId(9),
    })
    .unwrap();
    let id = &packs(&list)[0];
    assert_eq!(store.entry(id).unwrap().holders(), 1);
    assert!(!tree.is_lost());
    let mut lost = Box::pin(tree.lost());
    drop(tree);
    assert_eq!(store.entry(id).unwrap().holders(), 0);
    assert!(futures::poll!(lost.as_mut()).is_pending());
    assert!(!store.entry(id).unwrap().release(holder));
}

/// The waker of a request that waits for `charge` on `manager`: woken, it makes room for the
/// charge at once, before it returns to the one that woke it, and keeps the descriptors each
/// room-making freed: what the request's task, run on another thread the moment it is woken, finds
/// to let go of while the one that woke it has not yet returned.
struct MakesRoom {
    manager: Manager,
    charge: Charge,
    freed: Mutex<Vec<u64>>,
}

impl Wake for MakesRoom {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let room = self.manager.make_room(&self.charge);
        self.freed
            .lock()
            .expect("the room made")
            .push(room.freed.get(Resource::Descriptors));
    }
}

/// Asserts that a tree read in this process, dropped, tells the manager of the entries it released
/// only once it keeps no reference to them: with one entry's descriptors the budget, held by the
/// tree, a request for another entry's waits in the manager's queue; the tree's drop wakes it, and
/// the room it makes as it is woken, before the drop returns, lets go of the tree's entry. Catches a
/// drop that notes the entries unused while its packs still hold them, so that the room-making the
/// note wakes finds them in use, frees nothing, and no later note comes.
#[test]
fn the_room_making_a_dropped_trees_note_wakes_finds_its_entries_unused() {
    let dir = TestDir::under(std::env::temp_dir(), "served-inproc-drop-wakes");
    // Its room made on the thread that asks for it: the test polls the request by hand.
    let manager = Manager::builder()
        .budget(Resource::Descriptors, FDS_PER_ENTRY, "test")
        .build();
    let store = Arc::new(
        InProcStore::new(dir.path(), None)
            .expect("a store")
            .with_limits(manager.clone()),
    );
    let pack = pack();
    let (_, list) = list(&pack, &[]);
    let tree = InProcTree::open(TreeParts {
        list: list.clone(),
        store: store.clone(),
        engine: Arc::new(FakeEngine::new()) as Arc<dyn Engine>,
        clock: Arc::new(MonotonicClock::new()),
        holder: HolderId(7),
        client: ClientId(9),
    })
    .expect("the tree");
    let charge = Charge::of(Resource::Descriptors, FDS_PER_ENTRY);
    let woken = Arc::new(MakesRoom {
        manager: manager.clone(),
        charge,
        freed: Mutex::new(Vec::new()),
    });
    let waker = Waker::from(woken.clone());
    let mut cx = Context::from_waker(&waker);
    let mut admit = pin!(manager.admit(&charge, std::future::pending()));
    assert!(admit.as_mut().poll(&mut cx).is_pending());
    assert_eq!(manager.row(Resource::Descriptors).waits, 1);

    drop(tree);
    assert_eq!(*woken.freed.lock().expect("the room made"), [FDS_PER_ENTRY]);
    assert!(store.entry(&packs(&list)[0]).is_none());
}

/// Asserts that a cell present when the read begins is read with no wait and nothing counted as
/// parked, and one that is not is counted as parked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_is_counted_as_parked_only_when_its_cells_are_not_present() {
    let served = Served::in_process("served-inproc-parked", 1 << 30, 1 << 40);
    let pack = pack();
    let (digest, list) = list(&pack, &[]);
    served.trees.known(digest, "jobs", list.clone());
    let session = served.trees.open(&digest).await.unwrap();
    assert!(served.trees.prepare(&digest, &session) > 0);
    let tool = node(&list, "bin/tool");
    // The fake engine answers every wait ready: the read waits, and is refused once the cells
    // are gone again after every wait.
    let unsettled = session.read(tool, 0, 16).await.unwrap_err();
    assert!(matches!(unsettled, ReadFailure::Read(_)), "{unsettled:?}");
    assert_eq!(served.launched_before_ready(), 1);
    let entry = served.store.entry(&packs(&list)[0]).unwrap();
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry.publish(cell, pack.bytes()).unwrap();
    }
    let waits = served.engine.waits().len();
    assert_eq!(
        session.read(tool, 0, 16).await.unwrap(),
        pack.content(0)[..16].to_vec()
    );
    assert_eq!(served.engine.waits().len(), waits);
    assert_eq!(served.launched_before_ready(), 1);
}

/// Asserts that Prepare asks the engine once per session: nothing for a tree no source holds any
/// more, nothing again once it has asked, and nothing once every cell it asked is present; and that
/// a source placed again with another tree forgets the tree it held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepare_asks_once_per_session_and_a_source_placed_again_forgets_its_old_tree() {
    let served = Served::in_process("served-inproc-prepare", 1 << 30, 1 << 40);
    let pack = pack();
    let (digest, tree) = list(&pack, &[]);
    served.trees.known(digest, "jobs", tree.clone());
    let forgotten = served.trees.open(&digest).await.unwrap();
    assert!(served.trees.release("jobs"));
    assert_eq!(served.trees.prepare(&digest, &forgotten), 0);
    assert!(served.engine.ensures().is_empty());
    served.trees.known(digest, "jobs", tree.clone());
    let session = served.trees.open(&digest).await.unwrap();
    assert!(served.trees.prepare(&digest, &session) > 0);
    let asked = served.engine.ensures().len();
    assert_eq!(served.trees.prepare(&digest, &session), 0);
    let entry = served.store.entry(&packs(&tree)[0]).unwrap();
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry.publish(cell, pack.bytes()).unwrap();
    }
    session.parked();
    assert_eq!(served.launched_before_ready(), 0);
    assert_eq!(served.trees.prepare(&digest, &session), 0);
    assert_eq!(served.engine.ensures().len(), asked);
    let (other, other_list) = list(&pack, &[("two/file", "cas/pack/two")]);
    served.trees.known(other, "jobs", other_list);
    assert!(matches!(
        served.trees.open(&digest).await,
        Err(ServeError::Unknown(_))
    ));
    assert!(served.trees.holds("jobs"));
}

/// Asserts that a session served through the mount protocol (the FUSE front) is not read in
/// this process, and one read in this process has no tree of the mount protocol.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_session_is_read_only_through_its_own_reader() {
    let mounted = Served::new("served-inproc-mounted", 1 << 30, 1 << 40);
    let in_process = Served::in_process("served-inproc-own", 1 << 30, 1 << 40);
    let pack = pack();
    let (digest, list) = list(&pack, &[]);
    let tool = node(&list, "bin/tool");
    for served in [&mounted, &in_process] {
        served.trees.known(digest, "jobs", list.clone());
    }
    let through_mount = mounted.trees.open(&digest).await.unwrap();
    assert!(through_mount.tree().is_some());
    let refused = through_mount.read(tool, 0, 16).await.unwrap_err();
    assert!(matches!(refused, ReadFailure::Unreadable(n) if n == tool));
    let here = in_process.trees.open(&digest).await.unwrap();
    assert!(here.tree().is_none());
}

/// Asserts that trees read in this process (the NFS front) are handed over as those of the mount
/// protocol are: once the hand-over has let go, the session is forgotten, the store holds no entry
/// of the tree's packs, and an open of the tree is refused `Handed` and opens no pack. Catches an
/// instance whose in-process reads keep their packs locked after it is taken over from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trees_read_in_this_process_let_go_of_their_packs_at_the_hand_over() {
    let served = Served::in_process("served-inproc-handed", 1 << 30, 1 << 40);
    let pack = pack();
    let (digest, list) = list(&pack, &[]);
    served.trees.known(digest, "jobs", list.clone());
    drop(served.trees.open(&digest).await.unwrap());
    assert_eq!(served.store.packs(), packs(&list));
    served.trees.hand_over();
    wait_until("the hand-over lets go", || !served.trees.letting_go()).await;
    assert!(served.trees.at("jobs").is_none(), "no session is kept");
    assert!(served.store.packs().is_empty(), "every pack is let go");
    assert!(matches!(
        served.trees.open(&digest).await,
        Err(ServeError::Handed)
    ));
    assert!(served.store.packs().is_empty(), "nothing was opened again");
}

/// The data file of an entry of a pack of its own (`cas/left/<n>`) that `served` opens and fills
/// a cell of, and that nothing uses once this returns.
fn leftover(served: &Served, n: u64) -> std::path::PathBuf {
    let pack = Pack::new(&format!("cas/left/{n}"), &[1000, 2000, 3000]);
    let (_, list) = list(&pack, &[]);
    let spec = EntrySpec {
        pack: packs(&list)[0].clone(),
        size: list.pack_record(0).unwrap().pack_size,
    };
    let entry = served.store.open(&spec).unwrap();
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry.publish(cell, pack.bytes()).unwrap();
    }
    served
        .store
        .entry(&spec.pack)
        .unwrap()
        .path(tierstore_journal::FileKind::Data)
}

/// Asserts the hand-over of an update over a node whose packs take what the device has free:
/// the instance taken over from lets go of its entries at the hand-over and goes on running, and
/// the instance that took over (the evictor lock is still the other's) serves a tree at once,
/// once it took the cache's write role, and answers its read: its take counts the entries
/// nobody has open, whose room is the device's, and its admission admits the tree; none is
/// removed for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_instance_that_takes_over_serves_a_tree_over_the_entries_the_other_let_go() {
    let first = Served::in_process("served-inproc-leftovers", 1 << 30, 1 << 40);
    let left: Vec<_> = (0..4).map(|n| leftover(&first, n)).collect();
    first.trees.hand_over();
    wait_until("the hand-over lets go", || !first.trees.letting_go()).await;
    assert!(first.store.packs().is_empty(), "every entry is let go");
    let second = first.beside_in_process(1 << 30, 0);
    second.trees.took_over();
    second.trees.counted(1).await;
    let pack = pack();
    let (digest, list) = list(&pack, &[]);
    second.trees.known(digest, "jobs", list.clone());
    let session = second.trees.open(&digest).await.unwrap();
    assert!(second.trees.reserved() > 0);
    assert!(
        second.store.closed_bytes() > 0,
        "the entries let go of are counted"
    );
    assert!(left.iter().all(|data| data.exists()), "and none is removed");
    let entry = second.store.entry(&packs(&list)[0]).unwrap();
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry.publish(cell, pack.bytes()).unwrap();
    }
    let tool = node(&list, "bin/tool");
    assert_eq!(
        session.read(tool, 0, 16).await.unwrap(),
        pack.content(0)[..16].to_vec()
    );
}

/// A manager whose budget of descriptors holds `entries` open entries of the packs of these
/// tests, its room made on the work lane.
fn entries_budget(entries: u64) -> Manager {
    entries_budget_on(entries, Arc::new(WorkLane))
}

/// A manager whose budget of descriptors holds `entries` open entries of the packs of these
/// tests, its room made by `blocking`.
fn entries_budget_on(entries: u64, blocking: Arc<dyn Blocking>) -> Manager {
    Manager::builder()
        .budget(Resource::Descriptors, entries * FDS_PER_ENTRY, "test")
        .blocking(blocking)
        .build()
}

/// A runner of the manager's room-making that holds each job while its gate is shut and runs it
/// in the work lane once the gate is open (it starts open): a test decides with it when a request
/// that waits runs its room-making, so that the room is made once what the test let go of is
/// unused.
struct Gated {
    open: watch::Sender<bool>,
}

impl Gated {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: watch::Sender::new(true),
        })
    }

    /// Holds every job asked from now on until [`Gated::open`].
    fn shut(&self) {
        self.open.send_replace(false);
    }

    /// Runs the jobs held, and every job after, at once.
    fn open(&self) {
        self.open.send_replace(true);
    }
}

impl Blocking for Gated {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture {
        let mut open = self.open.subscribe();
        // A task of its own, so that a request that gives up does not cancel the job.
        let job = tokio::spawn(async move {
            open.wait_for(|open| *open).await.unwrap();
            WorkLane.run(job).await;
        });
        Box::pin(async move { job.await.unwrap() })
    }
}

/// The tree of a pack of its own, `cas/<name>/main`, and `extra` more packs of one file each,
/// with its source `<name>` recorded in `served`: its digest and its manifest.
fn tree_of(served: &Served, name: &str, extra: usize) -> (TreeDigest, Arc<TreeListL2<Vec<u8>>>) {
    let main = Pack::new(&format!("cas/{name}/main"), &[10, 20, 30]);
    let files: Vec<(String, String)> = (0..extra)
        .map(|i| (format!("f{i}"), format!("cas/{name}/{i}")))
        .collect();
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, key)| (path.as_str(), key.as_str()))
        .collect();
    let (digest, list) = list(&main, &files);
    served.trees.known(digest, name, list.clone());
    (digest, list)
}

/// Asserts that a tree read in this process whose packs need more descriptors than the budget
/// holds is refused at once, as a whole, with the manager's numbers (the budget, what is held and
/// what the tree needed), before any pack of it is opened, and that it holds nothing after.
/// Catches the open one pack at a time, which opened as many packs as fitted and then failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn macos_tree_open_admits_the_whole_tree_or_refuses_without_opening_a_pack() {
    let manager = entries_budget(3);
    let served = Served::in_process_on("served-inproc-whole", 1 << 30, 1 << 40, &manager);
    let (digest, list) = tree_of(&served, "four", 3);
    assert_eq!(list.pack_count(), 4);
    let refused = served.trees.open(&digest).await.err().unwrap();
    let ServeError::Admit(refusal) = refused else {
        panic!("not refused by the manager: {refused:?}");
    };
    assert_eq!(
        (
            refusal.resource,
            refusal.budget,
            refusal.held,
            refusal.needed
        ),
        (
            Resource::Descriptors,
            3 * FDS_PER_ENTRY,
            0,
            4 * FDS_PER_ENTRY
        ),
        "{refusal}"
    );
    assert_eq!(served.store.open_counts().open, 0, "no pack was opened");
    assert_eq!(served.trees.reserved(), 0);
    assert_eq!(manager.row(Resource::Descriptors).held, 0);
}

/// Asserts that a tree read in this process that does not fit while another tree's packs are in
/// use waits whole, holding nothing and opening no pack, and is opened once the other tree's
/// session ends and its packs are let go of; its opens draw on its admission (none beyond it), and
/// what the admission held past the opens goes back.
/// Catches the open one pack at a time, which failed part way through instead of waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_read_in_this_process_waits_whole_and_opens_once_another_ends() {
    let gate = Gated::new();
    let manager = entries_budget_on(4, gate.clone());
    let served = Served::in_process_on("served-inproc-waits", 1 << 30, 1 << 40, &manager);
    let (first, first_list) = tree_of(&served, "first", 2);
    let session = served.trees.open(&first).await.unwrap();
    assert_eq!(served.store.open_counts().open, 3);
    let (second, second_list) = tree_of(&served, "second", 1);
    let trees = served.trees.clone();
    let waiting = tokio::spawn(async move { trees.open(&second).await });
    until("the second tree waits", || {
        manager.row(Resource::Descriptors).waits == 1
    })
    .await;
    assert_eq!(
        served.store.open_counts().open,
        3,
        "the waiting tree opened none"
    );
    // The waiting tree makes room only once the session's drop has ended. The drop releases the
    // entries one by one and the first release wakes the waiter: room made then finds the entries
    // the drop still references in use, and keeps them open and charged (the test after this one).
    gate.shut();
    assert!(served.trees.release("first"));
    drop(session);
    gate.open();
    let opened = waiting.await.unwrap().unwrap();
    for id in packs(&second_list) {
        assert_eq!(holders(&served, &id), 1, "{id:?}");
    }
    for id in packs(&first_list) {
        assert_eq!(holders(&served, &id), 0, "{id:?}");
    }
    assert_eq!(served.store.opens_beyond_pool(), 0);
    assert_eq!(
        manager.row(Resource::Descriptors).held,
        2 * FDS_PER_ENTRY,
        "only the second tree's entries are charged"
    );
    drop(opened);
}

/// Asserts that a tree read in this process that waits for room is let in on the room the other
/// tree's unused entries give, and that an entry of the other tree still referenced when the room
/// is made (as the other session's drop references each entry until its end) is not let go of:
/// it stays open, unused and charged after the waiting tree opens, beside the waiting tree's own
/// entries.
/// Catches a room-making that let go of an entry in use, and an admission that waited for every
/// entry of the other tree to be let go of though the room it lacked was there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_tree_makes_room_of_the_unused_entries_and_keeps_one_still_referenced() {
    let gate = Gated::new();
    let manager = entries_budget_on(4, gate.clone());
    let served = Served::in_process_on("served-inproc-held-late", 1 << 30, 1 << 40, &manager);
    let (first, first_list) = tree_of(&served, "first", 2);
    let session = served.trees.open(&first).await.unwrap();
    let (second, second_list) = tree_of(&served, "second", 1);
    let trees = served.trees.clone();
    let waiting = tokio::spawn(async move { trees.open(&second).await });
    until("the second tree waits", || {
        manager.row(Resource::Descriptors).waits == 1
    })
    .await;
    gate.shut();
    assert!(served.trees.release("first"));
    let first_ids = packs(&first_list);
    let late = served.store.entry(&first_ids[2]).unwrap();
    drop(session);
    gate.open();
    let opened = waiting.await.unwrap().unwrap();
    for id in packs(&second_list) {
        assert_eq!(holders(&served, &id), 1, "{id:?}");
    }
    assert!(served.store.entry(&first_ids[0]).is_none(), "let go of");
    assert!(served.store.entry(&first_ids[1]).is_none(), "let go of");
    assert!(Arc::ptr_eq(
        &served.store.entry(&first_ids[2]).unwrap(),
        &late
    ));
    assert_eq!(late.holders(), 0);
    assert_eq!(served.store.opens_beyond_pool(), 0);
    assert_eq!(
        manager.row(Resource::Descriptors).held,
        3 * FDS_PER_ENTRY,
        "the second tree's entries and the one still referenced"
    );
    drop(late);
    assert_eq!(
        manager.row(Resource::Descriptors).held,
        3 * FDS_PER_ENTRY,
        "an unused entry stays open until room is needed"
    );
    drop(opened);
}
