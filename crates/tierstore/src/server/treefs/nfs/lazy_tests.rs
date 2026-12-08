//! The NFS front over a tree of TSTR folder records mounted lazily (`core/lazy.rs`): its lookups,
//! stats and listings, which may fill folder records, run on a blocking thread of the wait lane.

use nfsserve::nfs::{ftype3, nfsstat3};
use nfsserve::vfs::NFSFileSystem as _;

use crate::server::treefs::ino;
use crate::server::treefs::nfs::config::NfsSettings;
use crate::server::treefs::nfs::fixtures::{endless, failed, fs_of, names};
use crate::server::treefs::testing::{Built, Rig};
use crate::server::treefs::testing_records::{self, C, asked_for};

fn name(text: &str) -> nfsserve::nfs::filename3 {
    text.as_bytes().into()
}

/// Asserts that the NFS front walks `trees/<digest>/a/b/c` of a tree of folder records, asking
/// for the records of the root, `a` and `a/b` alone; reads `c`'s bytes; lists the root by name;
/// leads `..` back up; reads a link; fetches the record of a directory that only a listing told
/// of (`a/b/d`) at its stat, on the wait lane, and not at the listing; and answers
/// `NFS3ERR_STALE` for the
/// number of an entry it was not told of, for a stat, a lookup in it and a listing of it.
#[tokio::test]
async fn the_nfs_front_walks_lists_and_reads_a_tree_of_folder_records() {
    let rig = Rig::reading("nfs-lazy", Built::default());
    let tree = testing_records::sample(&rig);
    let fs = fs_of(&rig, &NfsSettings::default(), endless());
    let root = fs
        .lookup(ino::TREES, &name(&tree.root.to_string()))
        .await
        .unwrap();
    assert_eq!(root, ino::of(1, 0));
    let a = fs.lookup(root, &name("a")).await.unwrap();
    let b = fs.lookup(a, &name("b")).await.unwrap();
    let c = fs.lookup(b, &name("c")).await.unwrap();
    let records: Vec<String> = [&tree.root, &tree.a, &tree.b].map(asked_for).into();
    assert_eq!(rig.upstream.records(), records);
    assert_eq!(fs.getattr(c).await.unwrap().size, C.len() as u64);
    assert_eq!(fs.read(c, 0, 100).await.unwrap(), (C.to_vec(), true));
    assert_eq!(fs.lookup(c, &name("..")).await.unwrap(), b);
    assert_eq!(fs.lookup(root, &name("..")).await.unwrap(), ino::TREES);

    let listing = fs.readdir(root, 0, 100).await.unwrap();
    assert_eq!(names(&listing), ["a", "e", "one.txt", "two.sh"]);
    let e = listing.entries[1].fileid;
    assert_eq!(listing.entries[0].fileid, a);
    let f = fs.lookup(e, &name("f")).await.unwrap();
    assert_eq!(fs.readlink(f).await.unwrap().as_ref(), b"../a");
    let in_b = fs.readdir(b, 0, 100).await.unwrap();
    assert_eq!(names(&in_b), ["c", "d"]);
    let d = in_b.entries[1].fileid;
    let records: Vec<String> = [&tree.root, &tree.a, &tree.b, &tree.e]
        .map(asked_for)
        .into();
    assert_eq!(rig.upstream.records(), records);
    let stat = fs.getattr(d).await.unwrap();
    assert_eq!(stat.ftype as u32, ftype3::NF3DIR as u32);
    let records: Vec<String> = [&tree.root, &tree.a, &tree.b, &tree.e, &tree.d]
        .map(asked_for)
        .into();
    assert_eq!(rig.upstream.records(), records);

    let stale = nfsstat3::NFS3ERR_STALE as u32;
    let unknown = ino::lazy(1, 7);
    assert_eq!(failed(fs.getattr(unknown).await), stale);
    assert_eq!(failed(fs.lookup(unknown, &name("x")).await), stale);
    assert_eq!(failed(fs.readdir(unknown, 0, 10).await), stale);
}
