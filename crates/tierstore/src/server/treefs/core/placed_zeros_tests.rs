//! A file of a placed tree whose span the node's cache records as filled while the pack's file
//! holds zeros there, read through the core after a restart of the node: the job reads the file's
//! true bytes, never the zeros.

use crate::server::local_cache::trees::testing::{Bench, fs_at, zero};
use crate::server::treefs::core::{Core, Looked};
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::Live;
use crate::server::treefs::testing::open_cached;

/// The number of the file at `names` below the mount's root.
fn walk(core: &Core, names: &[&str]) -> u64 {
    let mut at = ino::ROOT;
    for name in names {
        match core.lookup(at, name).unwrap() {
            Looked::Found(entry) => at = entry.attr.ino,
            other => panic!("{name}: {other:?}"),
        }
    }
    at
}

/// The bytes of the file `ino`, read whole through an open of the core.
fn read_all(core: &Core, ino: u64) -> Vec<u8> {
    let fh = open_cached(core, ino, false).unwrap();
    let bytes = core.read(fh, 0, 10_000).unwrap().to_vec();
    core.release(fh);
    bytes
}

/// Asserts that a file of a tree placed at an fs location, whose span an earlier process of the
/// node filled and the drive then lost (zeros where the record says filled), reads through the
/// core of the restarted node as its member of the pack, at the first open and at the next; its
/// neighbour, which the earlier process never filled, reads as its own member too.
#[tokio::test(flavor = "multi_thread")]
async fn a_placed_file_whose_span_holds_zeros_reads_its_true_bytes_after_a_restart() {
    let name = "tfs-placed-zeros";
    let bench = Bench::new(name).await;
    let _ = bench
        .store
        .create(bench.request(vec![fs_at("jobs/1f3a/root")]))
        .expect("a placement");
    bench.fill(0).await;
    let (_, offset, size) = bench.pack.blobs[0];
    let span = bench.rig.cache.span_of(&bench.pack.key, offset, size);
    zero(&span.expect("the span is held"), size);
    let live = Live::over(bench.restarted(false).await, name).await;
    let want: Vec<Vec<u8>> = (0..2)
        .map(|i| live.bench.pack.content(i).to_vec())
        .collect();
    let read = live
        .on_core(|core| {
            let bin = walk(core, &["jobs", "1f3a", "root", "bin"]);
            let tool = walk_from(core, bin, "tool");
            let other = walk_from(core, bin, "other");
            (
                read_all(core, tool),
                read_all(core, tool),
                read_all(core, other),
            )
        })
        .await;
    assert_eq!(read, (want[0].clone(), want[0].clone(), want[1].clone()));
}

/// The number of `name` in the directory `dir`.
fn walk_from(core: &Core, dir: u64, name: &str) -> u64 {
    match core.lookup(dir, name).unwrap() {
        Looked::Found(entry) => entry.attr.ino,
        other => panic!("{name}: {other:?}"),
    }
}
