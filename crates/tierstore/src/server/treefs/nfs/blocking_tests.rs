//! The calls of the NFS front into the core that may wait for a read run on blocking threads, not
//! on the runtime's workers: requests that each wait for a folder record of a tree read lazily
//! hold up no other task of the runtime, however many there are of them; and requests about a
//! tree that is not in memory read it and are answered.

use std::sync::Arc;

use nfsserve::nfs::{ACCESS3_LOOKUP, ACCESS3_READ, fileid3, nfsstat3};
use nfsserve::vfs::NFSFileSystem as _;

use super::TreeNfs;
use crate::server::treefs::ino;
use crate::server::treefs::nfs::config::NfsSettings;
use crate::server::treefs::nfs::fixtures::{UID, attached, auth, endless, fs_of, fs_over, names};
use crate::server::treefs::testing::{Built, Rig};
use crate::server::treefs::testing_records::{self, asked_for};

fn name(text: &str) -> nfsserve::nfs::filename3 {
    text.as_bytes().into()
}

/// A request of the NFS front about a directory.
#[derive(Clone, Copy)]
enum Ask {
    /// READ of 100 bytes from 0.
    Read,
    /// ACCESS of read and lookup by a user who owns nothing.
    Access,
    /// LOOKUP of `.`.
    Dot,
    /// GETATTR.
    Getattr,
}

/// What the front answers `ask` of the directory `dir`: the count of the bytes read, the bits
/// granted, or the inode found or stated; or the code of the status it failed with.
async fn asked(fs: &TreeNfs, ask: Ask, dir: fileid3) -> Result<u64, u32> {
    let answer = match ask {
        Ask::Read => fs
            .read(dir, 0, 100)
            .await
            .map(|(bytes, _)| bytes.len() as u64),
        Ask::Access => {
            let user = auth(UID, UID, &[]);
            fs.access(dir, Some(&user), ACCESS3_READ | ACCESS3_LOOKUP)
                .await
                .map(u64::from)
        }
        Ask::Dot => fs.lookup(dir, &name(".")).await,
        Ask::Getattr => fs.getattr(dir).await.map(|attr| attr.fileid),
    };
    answer.map_err(|status| status as u32)
}

/// Asks `ask` of the directories `a` and `e` of the sample tree of folder records at once, on the
/// runtime of the test, while the upstream holds the asks of their records (a listing of the root
/// told of both and fetched neither): asserts that both requests ask for a record, that a task of
/// the runtime still runs while both wait for theirs, and that each is answered once the records
/// come. The two directories, and what each was answered.
async fn answered_while_records_wait(
    rig_name: &str,
    ask: Ask,
) -> ([fileid3; 2], Vec<Result<u64, u32>>) {
    let rig = Rig::reading(rig_name, Built::default());
    let tree = testing_records::sample(&rig);
    let fs = Arc::new(fs_of(&rig, &NfsSettings::default(), endless()));
    let root = fs
        .lookup(ino::TREES, &name(&tree.root.to_string()))
        .await
        .unwrap();
    let listing = fs.readdir(root, 0, 100).await.unwrap();
    assert_eq!(names(&listing), ["a", "e", "one.txt", "two.sh"]);
    let dirs = [listing.entries[0].fileid, listing.entries[1].fileid];
    assert_eq!(rig.upstream.records(), [asked_for(&tree.root)]);

    rig.upstream.gate_records();
    let requests: Vec<_> = dirs
        .iter()
        .map(|&dir| {
            let fs = Arc::clone(&fs);
            tokio::spawn(async move { asked(&fs, ask, dir).await })
        })
        .collect();
    // Both requests wait at the gate for their records now.
    rig.upstream.wait_for_records(2);
    // A task of the runtime runs meanwhile: no worker of the runtime waits for a record.
    tokio::spawn(async {}).await.unwrap();
    rig.upstream.permit_records(2);
    let mut answers = Vec::new();
    for request in requests {
        answers.push(request.await.unwrap());
    }
    let mut records = rig.upstream.records();
    records.sort();
    let mut fetched = [&tree.root, &tree.a, &tree.e].map(asked_for);
    fetched.sort();
    assert_eq!(records, fetched);
    (dirs, answers)
}

/// Asserts that READs of two directories of a tree of folder records whose records are not
/// fetched, on a runtime of two workers, leave a task of the runtime free to run while both wait
/// for their records, and are answered `NFS3ERR_ISDIR` once the records come.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_that_wait_for_folder_records_leave_the_workers_free() {
    let (_, answers) = answered_while_records_wait("nfs-wait-read", Ask::Read).await;
    let isdir = Err(nfsstat3::NFS3ERR_ISDIR as u32);
    assert_eq!(answers, [isdir, isdir]);
}

/// Asserts that ACCESS of two such directories leaves a task of the runtime free to run while
/// both wait for their records, and grants read and lookup on each to a user who is neither owner
/// nor in the group: `e` is 755, and `a`, stored 700, is presented 755.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn access_that_waits_for_folder_records_leaves_the_workers_free() {
    let (_, answers) = answered_while_records_wait("nfs-wait-access", Ask::Access).await;
    let granted = Ok(u64::from(ACCESS3_READ | ACCESS3_LOOKUP));
    assert_eq!(answers, [granted, granted]);
}

/// Asserts that LOOKUP of `.` in two such directories leaves a task of the runtime free to run
/// while both wait for their records, and finds each directory itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lookups_of_dot_that_wait_for_folder_records_leave_the_workers_free() {
    let (dirs, answers) = answered_while_records_wait("nfs-wait-dot", Ask::Dot).await;
    assert_eq!(answers, [Ok(dirs[0]), Ok(dirs[1])]);
}

/// Asserts that GETATTR of two such directories leaves a task of the runtime free to run while
/// both wait for their records, and states each directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn getattrs_that_wait_for_folder_records_leave_the_workers_free() {
    let (dirs, answers) = answered_while_records_wait("nfs-wait-getattr", Ask::Getattr).await;
    assert_eq!(answers, [Ok(dirs[0]), Ok(dirs[1])]);
}

/// Asserts that requests about the entries of a tree that is not in memory (the core of a restart,
/// over the table of the process before) read the tree first and are answered as before: a READ
/// of `bin/tool` its bytes, after which the tree is in memory, and, on the core of a second
/// restart, a LOOKUP of `..` in `bin` the root of the tree.
#[tokio::test]
async fn requests_about_a_tree_that_is_not_in_memory_read_it_and_are_answered() {
    let (rig, root) = attached("nfs-wait-unloaded");
    let first = fs_of(&rig, &NfsSettings::default(), endless());
    let tool = first
        .path_to_id(format!("/trees/{root}/bin/tool").as_bytes())
        .await
        .unwrap();
    let bin = first
        .path_to_id(format!("/trees/{root}/bin").as_bytes())
        .await
        .unwrap();

    let next = rig.successor();
    assert!(next.may_read(tool) && next.may_read(bin));
    let fs = fs_over(Arc::clone(&next), endless());
    let (bytes, end) = fs.read(tool, 0, 100).await.unwrap();
    assert_eq!((bytes.as_slice(), end), (&b"tool bytes"[..], true));
    assert!(!next.may_read(tool) && !next.may_read(bin));

    let after = rig.successor();
    assert!(after.may_read(bin));
    let fs = fs_over(after, endless());
    assert_eq!(fs.lookup(bin, &name("..")).await.unwrap(), ino::of(1, 0));
}
