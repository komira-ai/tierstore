//! A release of a source while its preparation opens the tree's session in the read path
//! (`serving.rs`): the release forgets the tree's list, which the mount protocol server reads at
//! each `open-pack`, so an open that went on after it would have every pack refused
//! `UnknownPack`, and the failed preparation would forget the source's record once more. The
//! open ends with the release instead, and gives back what it held.
//!
//! The tests run on one thread, so the lines the log writes are the test's (`set_default`), and a
//! condition seen true is seen after every step of the task that made it true up to its next
//! await.

use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use tierstore_fetch_api::entry::Entry as _;
use tracing::Level;
use tracing::subscriber::set_default;

use super::testing::{READ_ONLY, Rig, source};
use crate::server::build_info::stderr_log::LineLog;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::TreesConfig;

/// The lines a test's log writes.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Lines {
    /// The lines of a preparation that ended without its tree: "... not prepared: why".
    fn not_prepared(&self) -> Vec<String> {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|line| line.contains(" not prepared: "))
            .map(str::to_owned)
            .collect()
    }
}

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A provider over a cache that serves its trees from a read path with room for every tree.
async fn roomy(name: &str) -> (Rig, Served) {
    let rig = Rig::with(name, TreesConfig::default(), |_| {}).await;
    let served = Served::new(&format!("{name}-served"), 1 << 30, 1 << 40);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    (rig, served)
}

/// The holders of the pack of the tree the session of the source `index` of `run` serves.
fn pack_holders(served: &Served, run: &str, index: u32) -> u32 {
    let session = served
        .trees
        .at(&Rig::place_of(run, index))
        .unwrap_or_else(|| panic!("no session serves {run}/{index}"));
    let tree = session
        .tree()
        .unwrap_or_else(|| panic!("{run}/{index} is not mounted"));
    let pack = &tree.image().packs()[0].id;
    served.store.entry(pack).map_or(0, |entry| entry.holders())
}

/// The size of the rig's pack, the only pack of its tree.
fn pack_size(rig: &Rig) -> u64 {
    rig.bench.pack.bytes().len() as u64
}

/// Asserts that a source released while its preparation opens the tree's session (its mount
/// admitted, its holds taken, no pack opened yet) ends that open with the release: what the
/// session held is given back, and the log has no "not prepared" line, not "the tree could not be
/// opened: tree pack 0: the server refused open-pack of ...: UnknownPack" of an open that went on
/// after the release had forgotten the tree's list. The source prepared again then mounts, through
/// a session that holds the pack once. Catches a session open that outlives the release of its
/// source.
#[tokio::test(flavor = "current_thread")]
async fn a_source_released_while_its_session_opens_ends_the_open_with_no_pack_refused() {
    let lines = Lines::default();
    let _log = set_default(LineLog::new(lines.clone(), Level::INFO));
    let (rig, served) = roomy("prov-release-mid-open").await;
    let (asked, go) = served.paused();
    rig.prepared("js.1", 0);
    until("the session's mount is admitted", || {
        asked.load(Ordering::SeqCst)
    })
    .await;
    assert_eq!(
        served.trees.reserved(),
        pack_size(&rig),
        "its holds are taken"
    );

    rig.provider.release(source("js.1", 0)).expect("released");
    go.send(()).expect("the paused mount waits");
    until("what the session held is given back", || {
        served.trees.reserved() == 0
    })
    .await;
    served.trees.holders_ended().await;
    assert_eq!(lines.not_prepared(), Vec::<String>::new());

    drop(go);
    assert_eq!(rig.mounted("js.1", 0).await, Rig::path_of("js.1", 0));
    assert_eq!(pack_holders(&served, "js.1", 0), 1, "one hold of the pack");
    assert_eq!(served.trees.reserved(), pack_size(&rig));
    assert_eq!(lines.not_prepared(), Vec::<String>::new());
}

/// Asserts that when a source is released while its preparation opens the session of a tree that
/// another source's preparation waits to open, the other goes on and mounts the tree: the open the
/// release ended lets the opening go, and the waiting preparation opens the session itself, which
/// holds the pack once; nothing is logged "not prepared". Catches an opening the release leaves
/// held, and a release that forgets the list another source of the tree still needs.
#[tokio::test(flavor = "current_thread")]
async fn a_release_mid_open_lets_another_source_of_the_tree_open_and_mount_it() {
    let lines = Lines::default();
    let _log = set_default(LineLog::new(lines.clone(), Level::INFO));
    let (rig, served) = roomy("prov-release-mid-open-other").await;
    let (asked, go) = served.paused();
    rig.prepared("js.1", 0);
    until("the first session's mount is admitted", || {
        asked.load(Ordering::SeqCst)
    })
    .await;
    rig.prepared("js.2", 0);
    let sleeping = || served.waits.clock().sleepers() == 1;
    until("the second preparation waits for the opening", sleeping).await;

    rig.provider.release(source("js.1", 0)).expect("released");
    drop(go);
    assert_eq!(
        rig.provider.mount(source("js.2", 0)).await,
        Ok(Rig::path_of("js.2", 0))
    );
    assert_eq!(pack_holders(&served, "js.2", 0), 1, "one hold of the pack");
    assert_eq!(served.trees.reserved(), pack_size(&rig));
    assert!(served.trees.at(&Rig::place_of("js.1", 0)).is_none());
    assert_eq!(lines.not_prepared(), Vec::<String>::new());
}
