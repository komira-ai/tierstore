//! The files of a tree the read path knows whose session is not open (a tree a process before
//! this one placed, `core/served.rs`): the first open of one of its files opens the session, an
//! open answered with no request of the cache is parked for it instead, a handle the process
//! before gave out is made again as an open of the session, and an open of a file whose session
//! cannot be opened fails with `EIO`, the read path keeping the source.

use std::sync::Arc;

#[cfg(target_os = "linux")]
use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
#[cfg(target_os = "linux")]
use tierstore_fetch_api::ids::PackId;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_list::TreeListL2;

use super::Found;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::testing::fs_at;
use crate::server::provider::testing::sidecar_of;
#[cfg(target_os = "linux")]
use crate::server::treefs::core::{Errno, Opened};
#[cfg(target_os = "linux")]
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
    known_after(name, make, free, |_, _| {}).await
}

/// [`known`], with `before` done to the read path and the tree's L2 list before the read path is
/// told of the tree (and holds it by name).
async fn known_after(
    name: &str,
    make: fn(&str, u64, u64) -> Served,
    free: u64,
    before: impl FnOnce(&Served, &TreeListL2<Vec<u8>>),
) -> (Live, Served, Arc<TreeListL2<Vec<u8>>>) {
    let live = Live::new(name).await;
    let served = make(&format!("{name}-served"), 1 << 30, free);
    assert!(live.cache.serve_trees(served.trees.clone()));
    let request = live.bench.image_request(vec![fs_at(AT)]);
    let digest = request.digest;
    live.bench.store.create_image(request).expect("placed");
    let v2 = live.bench.image_bytes();
    let list = Arc::new(TreeListL2::open(sidecar_of(&live.bench.pack, &v2)).expect("a list"));
    before(&served, &list);
    assert!(served.trees.inherited((digest, AT), list.clone(), || true));
    assert!(served.trees.at(AT).is_none());
    (live, served, list)
}

/// The id of the first pack of `list`.
#[cfg(target_os = "linux")]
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

/// Asserts that an open of a file of a tree whose session the admission refuses fails with `EIO`,
/// rather than reading the file through the cache, and that the read path keeps the source, so a
/// later open asks again.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_of_a_tree_the_admission_refuses_is_eio_and_the_tree_stays_known() {
    // A cache of 1 byte, whose held limit (0.8 of it) holds no tree.
    let tiny = |name: &str, _: u64, free: u64| Served::new(name, 1, free);
    let (live, served, _) = known("core-served-refused", tiny, 1 << 40).await;
    let core = Arc::clone(&live.core);
    let opened = live
        .on_core(move |core_ref| {
            let tool = walk(&core, &[AT, "bin", "tool"]);
            core_ref.open(tool, false).err()
        })
        .await;
    assert_eq!(opened, Some(Errno::Io));
    assert!(served.trees.at(AT).is_none());
    assert!(served.trees.unopened(AT));
}

/// Asserts that an open of a file of a tree whose session cannot be opened for another reason
/// than the admission (an entry of its pack open with another size since before the read path
/// knew the tree, so that its hold by name is refused too) fails with `EIO` too, and that the read
/// path keeps the source.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_of_a_tree_whose_session_cannot_be_opened_is_eio() {
    let mut other = None;
    let (live, served, _) = known_after(
        "core-served-unopened",
        Served::in_process,
        1 << 40,
        |served, list| {
            let size = list.pack_record(0).unwrap().pack_size;
            other = Some(
                served
                    .store
                    .open(&EntrySpec {
                        pack: first_pack(list),
                        size: size + 1,
                    })
                    .unwrap(),
            );
        },
    )
    .await;
    assert!(other.is_some(), "the entry of another size is open");
    let core = Arc::clone(&live.core);
    let opened = live
        .on_core(move |core_ref| {
            let tool = walk(&core, &[AT, "bin", "tool"]);
            core_ref.open(tool, false).err()
        })
        .await;
    assert_eq!(opened, Some(Errno::Io));
    assert!(served.trees.unopened(AT));
}

/// Asserts the edges of opening a session by a source's path and of recording an inherited
/// tree: a path the read path does not know opens nothing, and a source it knows is not recorded
/// again with another tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_is_opened_only_for_a_known_source_which_is_not_recorded_again() {
    let (live, served, list) = known("core-served-edges", Served::in_process, 1 << 40).await;
    let core = Arc::clone(&live.core);
    let unknown = live
        .on_core(move |_| core.fills.open_served("nowhere").err())
        .await;
    assert_eq!(
        unknown.as_deref(),
        Some("the tree at nowhere is not served from the read path")
    );
    let digest = served.trees.tree_at(AT).expect("known");
    let other = crate::TreeDigest::from_bytes([7; 32]);
    assert!(!served.trees.inherited((other, AT), list, || true));
    assert_eq!(served.trees.tree_at(AT), Some(digest));
}

/// Asserts that a second source of a tree whose session is open, found by a later pass of
/// `resume`, is recorded with no hold by name: the session holds the tree's groups already, so
/// nothing more is held or charged. Catches a hold by name taken beside the session, which would
/// keep the tree held after its last source ends. The trees are served through the mount
/// protocol, which only Linux has.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_found_while_its_tree_has_a_session_takes_no_hold_by_name() {
    second_source_takes_no_hold_by_name("core-served-second", Served::new).await;
}

/// Asserts what `a_source_found_while_its_tree_has_a_session_takes_no_hold_by_name` asserts,
/// with the trees served in this process (the NFS front), as on every system, macOS included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_found_while_its_tree_has_a_session_in_process_takes_no_hold_by_name() {
    second_source_takes_no_hold_by_name("core-served-second-nfs", Served::in_process).await;
}

/// A second source of the tree at [`AT`], recorded while its session (opened through the read
/// path made by `make`) is open, changes neither the holds by holder nor the bytes held.
async fn second_source_takes_no_hold_by_name(name: &str, make: fn(&str, u64, u64) -> Served) {
    let (live, served, list) = known(name, make, 1 << 40).await;
    let core = Arc::clone(&live.core);
    let opened = live
        .on_core(move |_| core.fills.open_served(AT).is_ok())
        .await;
    assert!(opened);
    assert!(served.trees.at(AT).is_some());
    let holders = served.store.held_bytes_by_holder();
    let held = served.store.held_bytes();
    let digest = served.trees.tree_at(AT).expect("known");
    assert!(served.trees.inherited((digest, "again"), list, || true));
    assert_eq!(served.trees.tree_at("again"), Some(digest));
    assert_eq!(served.store.held_bytes_by_holder(), holders);
    assert_eq!(served.store.held_bytes(), held);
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
        assert!(matches!(core_ref.served_file(tool), Ok(Some(_))));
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
            assert!(matches!(core_ref.served_file(ino), Ok(None)), "{ino:#x}");
        }
    })
    .await;
    assert!(served.trees.at(AT).is_some());
}

/// Asserts that once the instance has handed its trees over, a file of a tree whose session is
/// not open is no longer one to open a session for: the open finds no served file and goes to the
/// cache, rather than failing with `EIO` on the refusal of a handed-over read path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_hand_over_a_file_of_a_tree_with_no_session_is_read_through_the_cache() {
    let (live, served, _) = known("core-served-handed", Served::in_process, 1 << 40).await;
    served.trees.hand_over();
    until("the trees are let go", || !served.trees.letting_go()).await;
    assert!(!served.trees.unopened(AT));
    let core = Arc::clone(&live.core);
    live.on_core(move |core_ref| {
        let tool = walk(&core, &[AT, "bin", "tool"]);
        assert!(matches!(core_ref.served_file_now(tool), Found::Not));
        assert!(matches!(core_ref.served_file(tool), Ok(None)));
    })
    .await;
    assert!(served.trees.at(AT).is_none());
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
