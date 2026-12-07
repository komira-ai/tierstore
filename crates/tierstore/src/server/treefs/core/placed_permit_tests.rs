//! The permits of the reads of trees, taken by the read of a placed tree of records (which the
//! node's tree store flattens and the core copies) and not by that of an image.

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use super::super::{Core, Looked, locked};
use crate::server::local_cache::trees::testing::fs_at;
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::Live;
use crate::server::treefs::testing::until;

/// Waits, off the runtime's threads, until `condition` holds of `core`.
async fn when(core: &Arc<Core>, condition: impl Fn(&Core) -> bool + Send + 'static) {
    let core = Arc::clone(core);
    tokio::task::spawn_blocking(move || until(|| condition(&core)))
        .await
        .expect("the wait ends");
}

/// Looks up `name` in the mount's root on a thread of its own; whether it was found.
fn looking(core: &Arc<Core>, name: &'static str) -> tokio::task::JoinHandle<Result<bool, ()>> {
    let core = Arc::clone(core);
    tokio::task::spawn_blocking(move || {
        core.lookup(ino::ROOT, name)
            .map(|looked| matches!(looked, Looked::Found(_)))
            .map_err(drop)
    })
}

/// Asserts that, with one permit, the read of a second placed tree of records waits (counted as
/// waiting, and the reads that run staying at the permit) while the first is flattened and copied,
/// is served when the first ends and gives the permit back, and that no permit is held after.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_read_of_a_placed_tree_of_records_waits_for_the_permit_of_the_first() {
    let live = Live::new("tfs-placed-permit").await;
    let _ = live.place(vec![fs_at("one")]);
    let _ = live.place(vec![fs_at("two")]);
    let core = Arc::clone(&live.core);
    core.tree_reads.limit_to(1);
    let (tokens, parked) = channel::<()>();
    let parked = Mutex::new(parked);
    *locked(&core.hooks.flattened) = Some(Box::new(move |_: &Core| {
        let _ = locked(&parked).recv();
    }));

    let first = looking(&core, "one");
    when(&core, |core| core.tree_reads.running() == 1).await;
    let second = looking(&core, "two");
    when(&core, |core| core.tree_reads.waiting() == 1).await;
    assert_eq!(core.tree_reads.running(), 1);

    // The first read ends and gives the permit back; the second takes it and parks in its turn.
    tokens.send(()).unwrap();
    assert_eq!(first.await.unwrap(), Ok(true));
    when(&core, |core| {
        core.tree_reads.running() == 1 && core.tree_reads.waiting() == 0
    })
    .await;
    tokens.send(()).unwrap();
    assert_eq!(second.await.unwrap(), Ok(true));
    assert_eq!(core.tree_reads.running(), 0);
    assert_eq!(core.tree_reads.waiting(), 0);
}

/// Asserts that the read of a placed tree that is an image takes no permit: with the permits held
/// by the test, so that a read that asked for one would wait for it, the lookup of the image is
/// answered, and the permit stays held by the test alone.
#[tokio::test(flavor = "multi_thread")]
async fn the_read_of_a_placed_image_takes_no_permit() {
    let live = Live::new("tfs-placed-image-permit").await;
    let _ = live
        .bench
        .store
        .create_image(live.bench.image_request(vec![fs_at("img")]))
        .unwrap();
    let core = Arc::clone(&live.core);
    core.tree_reads.limit_to(1);
    let held = core.tree_reads.enter();
    assert_eq!(looking(&core, "img").await.unwrap(), Ok(true));
    assert_eq!(core.tree_reads.running(), 1);
    assert_eq!(core.tree_reads.waiting(), 0);
    drop(held);
    assert_eq!(core.tree_reads.running(), 0);
}
