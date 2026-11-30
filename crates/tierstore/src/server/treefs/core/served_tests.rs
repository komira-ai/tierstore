//! The files of a tree the read path knows whose session is not open (a tree a process before
//! this one placed, `core/served.rs`): the first open of one of its files opens the session, an
//! open answered with no request of the cache is parked for it instead, a handle the process
//! before gave out is made again as an open of the session, and a session that cannot be opened
//! leaves the file to the path of a tree with no L2 sidecar.

use std::sync::Arc;

use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_list::TreeListL2;

use super::Found;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::trees::testing::fs_at;
use crate::server::provider::testing::sidecar_of;
use crate::server::treefs::core::Opened;
use crate::server::treefs::handle;
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::{Live, walk};

/// Where the tests place the tree, under the mount.
const AT: &str = "jobs";

/// A live core with the bench's small tree placed at [`AT`], which the read path made by `make`
/// knows (as the provider of a process that took the node over records it) with no session open;
/// the tree's L2 list.
async fn known(
    name: &str,
    make: fn(&str, u64, u64) -> Served,
    free: u64,
) -> (Live, Served, Arc<TreeListL2<Vec<u8>>>) {
    let live = Live::new(name).await;
    let served = make(&format!("{name}-served"), 1 << 30, free);
    assert!(live.cache.serve_trees(served.trees.clone()));
    let request = live.bench.image_request(vec![fs_at(AT)]);
    let digest = request.digest;
    live.bench.store.create_image(request).expect("placed");
    let v2 = live.bench.image_bytes();
    let list = Arc::new(TreeListL2::open(sidecar_of(&live.bench.pack, &v2)).expect("a list"));
    assert!(served.trees.inherited((digest, AT), list.clone(), || true));
    assert!(served.trees.at(AT).is_none());
    (live, served, list)
}

/// The id of the first pack of `list`.
fn first_pack(list: &TreeListL2<Vec<u8>>) -> PackId {
    PackId {
        key: list.pack_record(0).unwrap().key,
        root: list.pack_root(0).unwrap(),
    }
}

/// Asserts that an open of a file of a tree whose session is not open is not answered at once but
/// parked, that the parked open opens the session (asking no ensure) and is answered with a handle
/// of it, and that the next open is answered at once.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_open_of_a_file_of_a_tree_with_no_session_is_parked_and_opens_it() {
    let (live, served, _) = known("core-served-first-open", Served::new, 1 << 40).await;
    let core = Arc::clone(&live.core);
    let (parked, opened, next) = live
        .on_core(move |core_ref| {
            let tool = walk(&core, &[AT, "bin", "tool"]);
            let parked = core_ref.open_now(tool, false).is_none();
            let Ok(Opened::Cached(fh)) = core_ref.open(tool, false) else {
                panic!("an open of a served file");
            };
            let opened = core_ref.served_open(fh).is_some();
            let next = matches!(
                core_ref.open_now(tool, false),
                Some(Ok(Opened::Cached(again))) if core_ref.served_open(again).is_some()
            );
            (parked, opened, next)
        })
        .await;
    assert!(parked, "the open was answered at once");
    assert!(opened, "the open is not one of the session");
    assert!(next, "the next open waited");
    assert!(served.trees.at(AT).is_some());
    assert!(served.engine.ensures().is_empty());
}

/// Asserts that a file of a tree whose session the admission refuses is opened as one of a tree
/// with no L2 sidecar, and that the read path keeps the tree, so a later open asks again.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_the_admission_refuses_is_opened_through_the_cache_and_stays_known() {
    let (live, served, _) = known("core-served-refused", Served::new, 0).await;
    let core = Arc::clone(&live.core);
    let served_handle = live
        .on_core(move |core_ref| {
            let tool = walk(&core, &[AT, "bin", "tool"]);
            let Ok(Opened::Cached(fh)) = core_ref.open(tool, false) else {
                panic!("an open of the file");
            };
            core_ref.served_open(fh).is_some()
        })
        .await;
    assert!(!served_handle);
    assert!(served.trees.at(AT).is_none());
    assert!(served.trees.holds(AT));
    assert!(served.trees.unopened(AT));
}

/// Asserts that a tree whose session cannot be opened for another reason than the admission (an
/// entry of its pack open with another size) is opened through the cache, and is left to that
/// path: the read path no longer knows it.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_whose_session_cannot_be_opened_is_left_to_the_path_with_no_session() {
    let (live, served, list) = known("core-served-unopened", Served::in_process, 1 << 40).await;
    let size = list.pack_record(0).unwrap().pack_size;
    let _ = served
        .store
        .open(&EntrySpec {
            pack: first_pack(&list),
            size: size + 1,
        })
        .unwrap();
    let core = Arc::clone(&live.core);
    let served_handle = live
        .on_core(move |core_ref| {
            let tool = walk(&core, &[AT, "bin", "tool"]);
            let Ok(Opened::Cached(fh)) = core_ref.open(tool, false) else {
                panic!("an open of the file");
            };
            core_ref.served_open(fh).is_some()
        })
        .await;
    assert!(!served_handle);
    assert!(!served.trees.holds(AT));
}

/// Asserts the edges of opening a session by a source's path: a path the read path does not know
/// opens nothing, and a failed open forgets the source only while it still holds the same tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_is_opened_only_for_a_known_source_and_forgotten_only_for_its_own_tree() {
    let (live, served, list) = known("core-served-edges", Served::in_process, 1 << 40).await;
    let core = Arc::clone(&live.core);
    let unknown = live
        .on_core(move |_| core.fills.open_served("nowhere").is_none())
        .await;
    assert!(unknown);
    let other = crate::TreeDigest::from_bytes([7; 32]);
    assert!(!served.trees.release_tree(AT, &other));
    assert!(served.trees.holds(AT));
    let digest = served.trees.tree_at(AT).expect("known");
    assert!(!served.trees.inherited((other, AT), list, || true));
    assert!(served.trees.release_tree(AT, &digest));
    assert!(!served.trees.holds(AT));
}

/// Asserts what the NFS front finds of a file, with no request of the cache: a file of a tree
/// whose session is not open is `Unopened` until [`Core::served_file`] opens it, and `Open` after;
/// an empty file, a directory, a node past the tree's end and a tree that is not there are `Not`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_nfs_front_finds_a_file_unopened_until_its_session_is_opened() {
    let (live, served, _) = known("core-served-nfs", Served::in_process, 1 << 40).await;
    let core = Arc::clone(&live.core);
    live.on_core(move |core_ref| {
        let tool = walk(&core, &[AT, "bin", "tool"]);
        assert!(matches!(core_ref.served_file_now(tool), Found::Unopened));
        assert!(core_ref.served_file(tool).is_some());
        assert!(matches!(core_ref.served_file_now(tool), Found::Open(_)));
        let zero = walk(&core, &[AT, "zero"]);
        let bin = walk(&core, &[AT, "bin"]);
        let (number, _) = ino::split(tool);
        let past = ino::of(number, u32::MAX - 1);
        let gone = ino::of(number + 1000, 1);
        for ino in [zero, bin, past, gone] {
            assert!(
                matches!(core_ref.served_file_now(ino), Found::Not),
                "{ino:#x}"
            );
            assert!(core_ref.served_file(ino).is_none(), "{ino:#x}");
        }
    })
    .await;
    assert!(served.trees.at(AT).is_some());
}

/// Asserts that a READ of a handle the process before this one gave out for a file of a tree the
/// read path knows makes the handle again as an open of the tree's session (opened by it), which
/// the core does not read itself, rather than as an open of the cache's copy.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handle_of_the_process_before_is_made_again_as_an_open_of_the_session() {
    let (live, served, _) = known("core-served-foreign", Served::new, 1 << 40).await;
    let next = live.successor();
    let earlier = handle::make(1, 3);
    let made = live
        .on_core(move |_| {
            let tool = walk(&next, &[AT, "bin", "tool"]);
            assert!(next.read_reopens(earlier));
            let read = next.read_open(tool, earlier, 0, 16);
            (read.is_err(), next.served_open(earlier).is_some())
        })
        .await;
    assert_eq!(made, (true, true));
    assert!(served.trees.at(AT).is_some());
}
