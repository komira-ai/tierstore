//! Trees of TSTR folder records mounted lazily: what a lookup, a stat, a listing and a read ask
//! the upstream for, the order `trees/<digest>` is probed in, the failures, and the numbers a
//! successor gives.

use std::time::Duration;

use tierstore_fetch_api::entry::Entry as _;
use tierstore_fetch_api::ids::PackKey;

use super::super::{Core, DirItem, Entry, Errno, Kind, Looked, TREE_TTL};
use crate::server::treefs::ino;
use crate::server::treefs::testing::{
    Built, Logged, Rig, TREE_IDLE, logged, open_cached, sample, sha,
};
use crate::server::treefs::testing_records::{
    self, C, ONE, Sample, asked_for, file, folder, put, record,
};
use crate::tree_manifest::EntryKind;
use crate::{TreeDigest, tree_record_key};

/// The inode number of the root of the tree numbered 1.
const ROOT: u64 = 1 << 24;

/// A rig whose upstream holds the records of [`Sample`] and no tree of manifests, with a read path
/// the tree is read through.
fn rig(name: &str) -> (Rig, Sample) {
    let rig = Rig::reading(name, Built::default());
    let tree = testing_records::sample(&rig);
    (rig, tree)
}

/// The entry of `name` in the directory `parent`.
fn found(core: &Core, parent: u64, name: &str) -> Entry {
    match core.lookup(parent, name) {
        Ok(Looked::Found(entry)) => entry,
        other => panic!("{name}: {other:?}"),
    }
}

/// The inode of the root of the tree `digest`, looked up in `trees/`.
fn mounted(core: &Core, digest: &TreeDigest) -> u64 {
    found(core, ino::TREES, &digest.to_string()).attr.ino
}

/// The inode of the entry at `path` below the directory `from`.
fn walk(core: &Core, from: u64, path: &[&str]) -> u64 {
    path.iter()
        .fold(from, |dir, name| found(core, dir, name).attr.ino)
}

/// The reads of files' bytes the upstream was asked for: the parts of their objects the read
/// path read (`get <key> <offset> <len>`), and the fills of blobs of the node's cache (`fill <sha256>
/// <size> from <key> @ <offset>`, which a tree of folder records never asks).
fn blob_fills(rig: &Rig) -> Vec<String> {
    let fills = rig.upstream.asked("fill");
    let fills = fills.into_iter().filter(|line| line.contains(" from "));
    fills.chain(rig.upstream.gets()).collect()
}

/// The fills of manifests (and tree lists) the upstream was asked for.
fn manifest_fills(rig: &Rig) -> Vec<String> {
    let fills = rig.upstream.asked("fill");
    fills
        .into_iter()
        .filter(|line| !line.contains(" from "))
        .collect()
}

/// The words of the asks of `digests`, in order.
fn asked(digests: &[&TreeDigest]) -> Vec<String> {
    digests.iter().copied().map(asked_for).collect()
}

/// The listing of the directory `ino` from `offset`, while `wanted` entries are taken.
fn listed(core: &Core, ino: u64, offset: u64, wanted: usize) -> Vec<(u64, DirItem)> {
    let mut items = Vec::new();
    core.readdir(ino, offset, &mut |next, item| {
        items.push((next, item));
        items.len() < wanted
    })
    .unwrap();
    items
}

/// Asserts that a lookup of `trees/<digest>` of a tree of folder records is answered from the
/// root's record, with no ask for a manifest: the tree is attached with no run as tree 1, its root
/// has the record's mode (0750, where a tree of manifests shows 0755) and a link count of 1, and a
/// stat of the root asks nothing more. One record is asked for, and no file's bytes. Catches a
/// mount that reads a folder or a file before a request names it.
#[test]
fn mounting_a_tstr_tree_reads_no_file_and_no_other_folder() {
    let (rig, tree) = rig("tfs-lazy-mount");
    let root = found(&rig.core, ino::TREES, &tree.root.to_string());
    assert_eq!(
        (root.attr.ino, root.attr.kind, root.attr.perm, root.ttl),
        (ROOT, Kind::Dir, 0o750, Duration::ZERO)
    );
    let stat = rig.core.getattr(ROOT).unwrap();
    assert_eq!(
        (stat.attr.perm, stat.attr.nlink, stat.ttl),
        (0o750, 1, TREE_TTL)
    );
    assert!(manifest_fills(&rig).is_empty());
    assert_eq!(rig.upstream.records(), asked(&[&tree.root]));
    assert!(blob_fills(&rig).is_empty());
    assert_eq!(rig.core.implicit(), vec![1]);
}

/// Asserts that a lookup of `a/b/c` asks for the records of the root, `a` and `a/b` and no other
/// (`c` is a file, `a/b/d` and `e` are not looked into), with the modes the records store; that the
/// same lookups again ask nothing; that a name that is not there is absent for the tree's time; and
/// that a lookup below a file is `ENOTDIR` and asks nothing; and that a lookup of `a/b/d` then asks
/// for `d`'s record alone.
#[test]
fn a_lookup_of_a_b_c_fetches_the_records_of_the_root_a_and_a_b_only() {
    let (rig, tree) = rig("tfs-lazy-abc");
    let root = mounted(&rig.core, &tree.root);
    let a = found(&rig.core, root, "a");
    let b = found(&rig.core, a.attr.ino, "b");
    let c = found(&rig.core, b.attr.ino, "c");
    let records = asked(&[&tree.root, &tree.a, &tree.b]);
    assert_eq!(rig.upstream.records(), records);
    assert_eq!((a.attr.kind, a.attr.perm), (Kind::Dir, 0o700));
    assert_eq!((b.attr.perm, b.attr.nlink, b.ttl), (0o755, 1, TREE_TTL));
    assert_eq!(
        (c.attr.kind, c.attr.size, c.attr.perm),
        (Kind::File, C.len() as u64, 0o644)
    );
    assert!(ino::is_lazy(c.attr.ino));
    assert_eq!(walk(&rig.core, root, &["a", "b", "c"]), c.attr.ino);
    assert_eq!(
        rig.core.lookup(b.attr.ino, "nothing"),
        Ok(Looked::Absent(TREE_TTL))
    );
    assert_eq!(rig.core.lookup(c.attr.ino, "x"), Err(Errno::NotDir));
    assert_eq!(rig.upstream.records(), records);
    assert_eq!(found(&rig.core, b.attr.ino, "d").attr.perm, 0o711);
    let records = asked(&[&tree.root, &tree.a, &tree.b, &tree.d]);
    assert_eq!(rig.upstream.records(), records);
    assert!(blob_fills(&rig).is_empty());
}

/// Asserts that an open and a read of `a/b/c` fill that file's bytes alone, from the whole object
/// `cas/l/<sha256>`, and read them; that a second open asks nothing more; that a file whose
/// object the upstream does not have fails its open (`EIO`); and that the tree names its entries
/// by their paths, which its failures are said with.
#[test]
fn reading_a_file_fills_only_that_file() {
    let (rig, tree) = rig("tfs-lazy-read");
    let c = walk(&rig.core, mounted(&rig.core, &tree.root), &["a", "b", "c"]);
    let fh = open_cached(&rig.core, c, false).unwrap();
    assert_eq!(&*rig.core.read(fh, 0, 100).unwrap(), C);
    rig.core.release(fh);
    let blob = sha(C);
    let fills = [format!("get cas/l/{blob} 0 {}", C.len())];
    assert_eq!(blob_fills(&rig), fills);
    rig.core.release(open_cached(&rig.core, c, false).unwrap());
    assert_eq!(blob_fills(&rig), fills);

    let _ = rig.upstream.built.lock().unwrap().blobs.remove(&sha(ONE));
    let one = found(&rig.core, ROOT, "one.txt").attr.ino;
    assert_eq!(open_cached(&rig.core, one, false), Err(Errno::Io));
    let loaded = rig.core.trees.get(1).unwrap();
    let lazy = loaded.tree.lazily().unwrap();
    assert_eq!(lazy.path(one), "/one.txt");
    assert_eq!(lazy.path(c), "/a/b/c");
}

/// Asserts that a file whose object does not hash to the SHA-256 its record gives is `EIO` at its
/// open, and that its bytes are not kept: once the upstream has the right ones, the next open
/// fetches the object again and reads it.
#[test]
fn a_file_whose_bytes_do_not_hash_is_eio_and_the_next_open_reads_it_again() {
    let (rig, tree) = rig("tfs-lazy-file-bad");
    let root = mounted(&rig.core, &tree.root);
    let one = found(&rig.core, root, "one.txt").attr.ino;
    let wrong: Vec<u8> = ONE.iter().map(|byte| byte ^ 1).collect();
    let blobs = |bytes: Vec<u8>| {
        let mut built = rig.upstream.built.lock().unwrap();
        built.blobs.insert(sha(ONE), bytes).unwrap()
    };
    let right = blobs(wrong);
    assert_eq!(open_cached(&rig.core, one, false), Err(Errno::Io));
    let _ = blobs(right);
    let fh = open_cached(&rig.core, one, false).unwrap();
    assert_eq!(&*rig.core.read(fh, 0, 100).unwrap(), ONE);
    rig.core.release(fh);
    let get = format!("get cas/l/{} 0 {}", sha(ONE), ONE.len());
    assert_eq!(blob_fills(&rig), [get.clone(), get]);
}

/// Asserts that a node with no read path (its cold store not of kind `s3`) mounts no tree of
/// folder records: `trees/<digest>` is `ENOENT`, takes no tree number and asks for no record.
#[test]
fn a_node_with_no_read_path_mounts_no_tree_of_records() {
    let rig = Rig::new("tfs-lazy-no-read-path", Built::default());
    let tree = testing_records::sample(&rig);
    let looked = rig.core.lookup(ino::TREES, &tree.root.to_string());
    assert_eq!(looked, Err(Errno::NoEnt));
    assert!(rig.upstream.records().is_empty());
    assert!(rig.core.implicit().is_empty());
}

/// Asserts that a second tree holding a directory the first holds too (one record, `shared`)
/// asks the upstream for its own root alone: the shared record comes from the node's cache, which
/// the first tree's lookup filled. Each tree numbers the directory's entries under its own number.
#[test]
fn a_second_tree_sharing_a_subtree_reads_its_records_from_the_node_cache() {
    let rig = Rig::reading("tfs-lazy-shared", Built::default());
    let inner = folder(&rig, 0o755, vec![file(&rig, "f", 0o644, b"f")]);
    let first = folder(
        &rig,
        0o755,
        vec![dir_child("shared", inner), file(&rig, "one", 0o644, b"1")],
    );
    let second = folder(
        &rig,
        0o755,
        vec![dir_child("shared", inner), file(&rig, "two", 0o644, b"2")],
    );
    let one = walk(&rig.core, mounted(&rig.core, &first), &["shared", "f"]);
    let two = walk(&rig.core, mounted(&rig.core, &second), &["shared", "f"]);
    assert_eq!(rig.upstream.records(), asked(&[&first, &inner, &second]));
    assert_ne!(one, two);
    assert_eq!(mounted(&rig.core, &second), ino::of(2, 0));
}

/// Asserts that a lookup of the digest of a tree of manifests (the node reads no such tree any
/// more) is `ENOENT` and asks the upstream for no manifest: the only ask is the record
/// `trees/<digest>`, which the upstream has not, so no tree is numbered or attached.
#[test]
fn a_lookup_of_a_tree_of_manifests_is_enoent_and_asks_no_manifest() {
    let rig = Rig::reading("tfs-lazy-old", sample());
    let manifest = rig.upstream.built.lock().unwrap().root.clone();
    rig.core
        .hooks
        .plain
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(rig.core.lookup(ino::TREES, &manifest), Err(Errno::NoEnt));
    assert!(manifest_fills(&rig).is_empty());
    let digest = TreeDigest::from_hex(&manifest).unwrap();
    assert_eq!(rig.upstream.records(), vec![asked_for(&digest)]);
    assert!(rig.core.implicit().is_empty());
    assert!(
        !rig.node
            .metrics()
            .contains("tierstore_fs_manifest_fetch_total")
    );
}

/// Asserts that an attachments file an earlier release wrote with the digest of a tree of
/// manifests is restored as a tree that cannot be read: no manifest is asked, the tree is not
/// served or attached, and its line stays in the file until its run detaches, which drops it.
#[test]
fn a_restored_attachment_of_a_tree_of_manifests_is_kept_in_the_file_and_not_served() {
    let rig = Rig::reading("tfs-lazy-restore-old", sample());
    let manifest = rig.upstream.built.lock().unwrap().root.clone();
    rig.core
        .hooks
        .plain
        .store(true, std::sync::atomic::Ordering::Release);
    let digest = TreeDigest::from_hex(&manifest).unwrap();
    rig.core.restore(vec![(digest, "run-0".to_owned())], 4);
    assert!(manifest_fills(&rig).is_empty());
    assert_eq!(rig.upstream.records(), vec![asked_for(&digest)]);
    assert!(rig.core.attachments().is_empty());
    assert_eq!(rig.core.lookup(ino::TREES, &manifest), Err(Errno::NoEnt));
    let text = std::fs::read_to_string(rig.runtime.join("attachments")).unwrap();
    assert_eq!(text, format!("{manifest} run-0\n"));
    assert_eq!(
        rig.core.detach("run-0").map(|got| got.failures),
        Some(Vec::new())
    );
    let text = std::fs::read_to_string(rig.runtime.join("attachments")).unwrap();
    assert_eq!(text, "");
}

/// Asserts that a lookup of the digest of a tree of folder records asks the upstream for no
/// manifest first: no `cas/l/<digest>` is asked of it, the record `trees/<digest>` is the first
/// ask.
#[test]
fn a_lookup_of_a_lazy_tree_asks_no_manifest_first() {
    let (rig, tree) = rig("tfs-lazy-no-probe");
    assert_eq!(mounted(&rig.core, &tree.root), ROOT);
    assert!(manifest_fills(&rig).is_empty());
    assert_eq!(rig.upstream.records()[0], asked_for(&tree.root));
}

/// Asserts that a digest the upstream has no folder record of is `ENOENT`, takes no tree number
/// (the next tree attached is tree 1), and asks the upstream for its record `trees/<digest>`
/// alone, once at each lookup.
#[test]
fn unknown_digest_is_enoent() {
    let (rig, tree) = rig("tfs-lazy-unknown");
    let unknown = TreeDigest::of(b"a tree nobody wrote");
    for lookups in 1..=2 {
        let looked = rig.core.lookup(ino::TREES, &unknown.to_string());
        assert_eq!(looked, Err(Errno::NoEnt));
        assert_eq!(rig.upstream.records(), vec![asked_for(&unknown); lookups]);
    }
    assert!(rig.core.implicit().is_empty());
    assert_eq!(mounted(&rig.core, &tree.root), ROOT);
}

/// Asserts that a record whose bytes do not hash to its digest is `EIO`, for the root (no tree
/// attached, no number taken) and for a directory below it, whether it is looked up or listed (a
/// listing of its parent gives it with no fetch), and is not kept by the node's cache: once the
/// upstream has the right bytes, the next lookup asks again and answers.
#[test]
fn corrupt_record_is_eio_and_next_lookup_recovers() {
    let (rig, tree) = rig("tfs-lazy-corrupt");
    let (root_key, a_key) = (tree_record_key(&tree.root), tree_record_key(&tree.a));
    put(&rig, &root_key, b"TSTR not this record");
    let name = tree.root.to_string();
    assert_eq!(rig.core.lookup(ino::TREES, &name), Err(Errno::Io));
    assert!(rig.core.implicit().is_empty());
    put(&rig, &root_key, &record_of_root(&rig, &tree));
    let root = mounted(&rig.core, &tree.root);
    assert_eq!(root, ROOT);

    put(&rig, &a_key, b"not a's record");
    assert_eq!(rig.core.lookup(root, "a"), Err(Errno::Io));
    let a = listed(&rig.core, root, 2, 1)[0].1.entry.attr.ino;
    assert_eq!(rig.core.readdir(a, 0, &mut |_, _| true), Err(Errno::Io));
    assert_eq!(rig.core.readdir_after(a, 0, &mut |_| true), Err(Errno::Io));
    put(&rig, &a_key, &record(0o700, vec![dir_child("b", tree.b)]));
    assert_eq!(found(&rig.core, root, "a").attr.perm, 0o700);
    let twice = |digest| {
        let records = rig.upstream.records();
        records
            .iter()
            .filter(|line| **line == asked_for(digest))
            .count()
    };
    assert_eq!((twice(&tree.root), twice(&tree.a)), (2, 4));
}

/// The bytes of the root record of [`Sample`], made again.
fn record_of_root(rig: &Rig, tree: &Sample) -> Vec<u8> {
    record(
        0o750,
        vec![
            dir_child("a", tree.a),
            dir_child("e", tree.e),
            file(rig, "one.txt", 0o644, ONE),
            file(rig, "two.sh", 0o755, b"two"),
        ],
    )
}

/// The directory child `name` whose record is `digest`.
fn dir_child(name: &str, digest: TreeDigest) -> crate::RecordChild {
    crate::RecordChild::Dir {
        name: name.to_owned(),
        digest,
    }
}

/// Asserts that a record that hashes to its digest but is no record is `EIO`, as the root of a
/// tree and as a directory below it.
#[test]
fn a_record_that_does_not_read_is_eio() {
    let (rig, _) = rig("tfs-lazy-unreadable");
    let junk = b"hashes to its name, reads as nothing";
    let named = TreeDigest::of(junk);
    put(&rig, &tree_record_key(&named), junk);
    assert_eq!(
        rig.core.lookup(ino::TREES, &named.to_string()),
        Err(Errno::Io)
    );
    let holder = folder(&rig, 0o755, vec![dir_child("bad", named)]);
    let root = mounted(&rig.core, &holder);
    assert_eq!(rig.core.lookup(root, "bad"), Err(Errno::Io));
}

/// Asserts that the process that takes the mount over gives the root and every entry looked up
/// again the numbers its predecessor gave, so the kernel's inodes stay valid; that an inode it
/// was not told of yet is `ESTALE` (for a stat, a lookup in it, an open of it as a directory and
/// as a file), so the kernel looks its path up again and gets the number it holds.
#[test]
fn hand_over_keeps_a_lazy_trees_inode_numbers() {
    let (rig, tree) = rig("tfs-lazy-handover");
    let root = mounted(&rig.core, &tree.root);
    let before: Vec<u64> = [&["a"][..], &["a", "b"], &["a", "b", "c"], &["e", "f"]]
        .iter()
        .map(|path| walk(&rig.core, root, path))
        .collect();
    rig.core.hold(true);
    let next = rig.successor();
    let c = before[2];
    assert_eq!(next.getattr(c), Err(Errno::Stale));
    assert_eq!(next.lookup(before[1], "c"), Err(Errno::Stale));
    assert_eq!(next.opendir(before[1]), Err(Errno::Stale));
    assert_eq!(open_cached(&next, c, false), Err(Errno::Stale));
    assert_eq!(mounted(&next, &tree.root), root);
    let after: Vec<u64> = [&["a"][..], &["a", "b"], &["a", "b", "c"], &["e", "f"]]
        .iter()
        .map(|path| walk(&next, root, path))
        .collect();
    assert_eq!(after, before);
    assert_eq!(next.getattr(c).unwrap().attr.size, C.len() as u64);
    assert_eq!(&*next.readlink(before[3]).unwrap(), "../a");
}

/// Asserts a listing of a directory: `.` and `..` first (the root's parent is `trees/`), then the
/// children by name with the attributes of their records, a directory with mode 0755 and no time
/// to keep it, as its own record is not read; that it asks for the directory's record alone; that
/// it goes on from an offset and stops where the sink does; and that the entries it gave are
/// known by their numbers (their stats and parents answer).
#[test]
fn a_listing_reads_the_directory_record_alone() {
    let (rig, tree) = rig("tfs-lazy-list");
    let root = mounted(&rig.core, &tree.root);
    let all = listed(&rig.core, root, 0, usize::MAX);
    let names: Vec<&str> = all.iter().map(|(_, item)| item.name.as_str()).collect();
    assert_eq!(names, [".", "..", "a", "e", "one.txt", "two.sh"]);
    let next: Vec<u64> = all.iter().map(|(next, _)| *next).collect();
    assert_eq!(next, [1, 2, 3, 4, 5, 6]);
    assert_eq!(all[1].1.entry.attr.ino, ino::TREES);
    let a = &all[2].1.entry;
    assert_eq!(
        (a.attr.kind, a.attr.perm, a.ttl),
        (Kind::Dir, 0o755, Duration::ZERO)
    );
    let two = &all[5].1.entry;
    assert_eq!((two.attr.perm, two.ttl), (0o755, TREE_TTL));
    assert_eq!(rig.upstream.records(), asked(&[&tree.root]));
    let from_one = listed(&rig.core, root, 4, usize::MAX);
    let names: Vec<&str> = from_one
        .iter()
        .map(|(_, item)| item.name.as_str())
        .collect();
    assert_eq!(names, ["one.txt", "two.sh"]);
    assert_eq!(listed(&rig.core, root, 0, 1).len(), 1);
    assert_eq!(listed(&rig.core, root, 2, 1).len(), 1);
    let one = all[4].1.entry.attr.ino;
    assert_eq!(rig.core.getattr(one).unwrap().attr.size, ONE.len() as u64);
    assert_eq!(rig.core.parent(one), Ok(root));
    assert_eq!(rig.core.parent(root), Ok(ino::TREES));
    assert_eq!(rig.core.getattr(a.attr.ino).unwrap().attr.perm, 0o700);
    let below = listed(&rig.core, a.attr.ino, 0, usize::MAX);
    assert_eq!(below[1].1.entry.attr.ino, root);
    assert_eq!(
        rig.core.readdir(one, 0, &mut |_, _| true),
        Err(Errno::NotDir)
    );
}

/// Asserts the listing by the last number a client saw: every child after the one numbered
/// `after`, by name, all of them for 0 and for a number that is none of them, and none after the
/// sink stops.
#[test]
fn a_listing_after_a_number_goes_on_by_name() {
    let (rig, tree) = rig("tfs-lazy-after");
    let root = mounted(&rig.core, &tree.root);
    let after = |from: u64, wanted: usize| {
        let mut names = Vec::new();
        rig.core
            .readdir_after(root, from, &mut |item| {
                names.push((item.name, item.entry.attr.ino));
                names.len() < wanted
            })
            .unwrap();
        names
    };
    let all = after(0, usize::MAX);
    let names: Vec<&str> = all.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["a", "e", "one.txt", "two.sh"]);
    assert_eq!(after(all[1].1, usize::MAX), all[2..]);
    assert_eq!(after(ino::lazy(1, 7), usize::MAX), all);
    assert_eq!(after(0, 1), all[..1]);
}

/// Asserts the answers for what is not a file or not a directory: a link reads its target and
/// opens as `EINVAL`, a directory opens as `EISDIR` and reads no link, the root lists, a file
/// does not, and the bytes of a file are read by inode as the NFS front reads them.
#[test]
fn links_directories_and_files_answer_as_in_any_tree() {
    let (rig, tree) = rig("tfs-lazy-kinds");
    let root = mounted(&rig.core, &tree.root);
    let link = walk(&rig.core, root, &["e", "f"]);
    let e = walk(&rig.core, root, &["e"]);
    let one = walk(&rig.core, root, &["one.txt"]);
    assert_eq!(&*rig.core.readlink(link).unwrap(), "../a");
    assert_eq!(rig.core.getattr(link).unwrap().attr.kind, Kind::Symlink);
    assert_eq!(open_cached(&rig.core, link, false), Err(Errno::Inval));
    assert_eq!(open_cached(&rig.core, e, false), Err(Errno::IsDir));
    assert_eq!(open_cached(&rig.core, root, false), Err(Errno::IsDir));
    assert_eq!(rig.core.readlink(e), Err(Errno::Inval));
    assert_eq!(rig.core.readlink(root), Err(Errno::Inval));
    assert_eq!(rig.core.opendir(root), Ok(()));
    assert_eq!(rig.core.opendir(one), Err(Errno::NotDir));
    assert_eq!(rig.core.read_ino(one, 0, 100), Ok(ONE.to_vec()));
    assert_eq!(rig.core.read_ino(link, 0, 100), Err(Errno::Inval));
}

/// Asserts that the entries looked up are counted on their tree, and forgotten there, as those of
/// any tree; that a count or a forget of a number no tree knows does nothing; that the entries
/// told are counted in the tree's heap bytes; and that a number of a lazy entry that no tree in
/// memory was told of is `ESTALE`.
#[test]
fn lookups_of_lazy_entries_are_counted_on_their_tree() {
    let (rig, tree) = rig("tfs-lazy-count");
    let root = mounted(&rig.core, &tree.root);
    let loaded = rig.core.trees.get(1).unwrap();
    let empty = loaded.tree.heap_bytes();
    let one = walk(&rig.core, root, &["one.txt"]);
    assert!(loaded.tree.heap_bytes() > empty);
    let counted = loaded.lookups.count();
    rig.core.count(one);
    assert_eq!(loaded.lookups.count(), counted + 1);
    rig.core.forget(one, 1);
    assert_eq!(loaded.lookups.count(), counted);
    let unknown = ino::lazy(1, 12345);
    rig.core.count(unknown);
    rig.core.forget(unknown, 1);
    assert_eq!(loaded.lookups.count(), counted);
    assert_eq!(rig.core.getattr(unknown), Err(Errno::Stale));
    assert!(rig.core.reads_lazily(root) && rig.core.reads_lazily(one));
    assert!(!rig.core.reads_lazily(ino::TREES) && !rig.core.reads_lazily(ino::of(9, 0)));
}

/// Asserts which inodes an answer may read a tree for (`Core::may_read`): every inode of a tree
/// read lazily, and every inode of a tree that is not in memory; not an inode of a tree of
/// manifests in memory, nor a directory of the namespace, a directory above the fs locations or an
/// entry of the put directory.
#[test]
fn an_answer_may_read_a_tree_read_lazily_or_one_that_is_not_in_memory() {
    let (rig, tree) = rig("tfs-lazy-may-read");
    let root = mounted(&rig.core, &tree.root);
    let one = walk(&rig.core, root, &["one.txt"]);
    assert!(rig.core.may_read(root) && rig.core.may_read(one));
    assert!(rig.core.may_read(ino::of(9, 0)) && rig.core.may_read(ino::of(9, 3)));
    let namespace = [
        ino::ROOT,
        ino::TREES,
        ino::placed_dir(7),
        ino::put_dir(7),
        ino::put_file(7),
    ];
    for ino in namespace {
        assert!(!rig.core.may_read(ino), "{ino}");
    }

    let manifests = Rig::new("tfs-lazy-may-read-manifests", sample());
    let digest = manifests.upstream.built.lock().unwrap().root.clone();
    let _ = manifests.core.attach(&digest, "run-1").unwrap();
    let _ = manifests.core.getattr(ino::of(1, 2)).unwrap();
    assert!(!manifests.core.may_read(ino::of(1, 0)) && !manifests.core.may_read(ino::of(1, 2)));
    assert!(manifests.core.may_read(ino::of(2, 0)));
}

/// Asserts that two entries of one tree that would have one inode number are not mixed up: the
/// second is `EIO`, looked up or listed, and the first keeps its number.
#[test]
fn two_entries_with_one_number_are_eio_for_the_second() {
    let (rig, tree) = rig("tfs-lazy-clash");
    let root = mounted(&rig.core, &tree.root);
    let one = found(&rig.core, root, "one.txt");
    let loaded = rig.core.trees.get(1).unwrap();
    let lazy = loaded.tree.lazily().unwrap();
    let listing = futures::executor::block_on(lazy.tree.list(&lazy.tree.root())).unwrap();
    let (_, two) = listing.iter().find(|(name, _)| name == "two.sh").unwrap();
    let ino = ino::lazy(1, two.number().get());
    let known = lazy.known(one.attr.ino).unwrap();
    assert!(lazy.tell(ino, known));
    assert_eq!(rig.core.lookup(root, "two.sh"), Err(Errno::Io));
    assert_eq!(rig.core.readdir(root, 0, &mut |_, _| true), Err(Errno::Io));
    assert_eq!(
        rig.core.readdir_after(root, 0, &mut |_| true),
        Err(Errno::Io)
    );
    assert_eq!(found(&rig.core, root, "one.txt").attr.ino, one.attr.ino);
}

/// Asserts what a lazy tree in memory is as a tree (`tree.rs`): its root alone, at index 0, a
/// directory with no mode, children or link count of its own (the core answers those from the
/// records), and its debug form names its root and no record.
#[test]
fn a_lazy_tree_is_its_root_alone_as_a_tree() {
    let (rig, tree) = rig("tfs-lazy-tree");
    let _ = mounted(&rig.core, &tree.root);
    let loaded = rig.core.trees.get(1).unwrap();
    let body = &loaded.tree;
    let root = body.entry(0).unwrap();
    assert_eq!((root.index, root.parent), (0, None));
    assert!(matches!(root.kind, EntryKind::Dir { digest, .. } if digest == tree.root));
    assert!(body.entry(1).is_none());
    assert_eq!(
        (body.len(), body.mode(0), body.child(0, "a")),
        (1, None, None)
    );
    assert_eq!(body.children(0).from(0).count(), 0);
    assert_eq!(body.links(0), 2);
    assert!(body.list().is_none());
    let debug = format!("{body:?}");
    assert!(
        debug.contains(&format!("Lazy {{ root: {:?}", tree.root)),
        "{debug}"
    );
}

/// Asserts that a read of a handle the process before gave out, of a file of a lazy tree, is `EIO`
/// said on stderr while this process was not told of the file (the kernel looks no path up again
/// for an open file), and is answered once a lookup of its path told it; and that a read of a
/// told file that fails is said with the file's path, tree and blob.
#[test]
fn an_earlier_processs_handle_of_a_lazy_file_is_read_once_its_path_is_looked_up() {
    let (rig, tree) = rig("tfs-lazy-reopen");
    let root = mounted(&rig.core, &tree.root);
    let c = walk(&rig.core, root, &["a", "b", "c"]);
    let fh = open_cached(&rig.core, c, false).unwrap();
    let next = rig.successor();
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    assert_eq!(next.read_open(c, fh, 0, 100), Err(Errno::Io));
    let blob = sha(C);
    let told = format!(
        "tierstore fs: cannot read /a/b/c in the tree {} (number 1) at 5: the blob {blob} of {} \
         bytes from cas/l/{blob}: a test's reason",
        tree.root,
        C.len()
    );
    assert_eq!(walk(&next, mounted(&next, &tree.root), &["a", "b", "c"]), c);
    assert_eq!(&*next.read_open(c, fh, 0, 100).unwrap(), C);
    assert_eq!(next.unreadable(c, 5, "a test's reason"), Errno::Io);
    drop(guard);
    let stale = format!(
        "tierstore fs: cannot read the inode {c} at 0: the file was opened by the process before \
         this one, in a tree read lazily, and no lookup of its path has reached this process since"
    );
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(said, [stale, told], "{}", log.text());
}

/// The holds of the entries of the object `key` of the read path of `rig`, by any generation: one
/// for each session that holds one of them.
fn holds(rig: &Rig, key: &str) -> u32 {
    let reads = rig.reads.as_ref().unwrap();
    let entries = reads.store().entries_of(&PackKey(key.to_owned()));
    entries.iter().map(|entry| entry.holders()).sum()
}

/// The bytes the sessions of the read path of `rig` reserve from its admission now.
fn reserved(rig: &Rig) -> u64 {
    rig.reads.as_ref().unwrap().served().reserved()
}

/// Asserts that a tree of folder records attached by a run holds the entry of each file it read,
/// and reserves its bytes, once, while the file is open and after its close while the tree's
/// session keeps it; that its records are held only while they are read; that the detach of its
/// run leaves both to the tree, which a lookup of the kernel still counts, until it leaves memory
/// once no request has named it for `fs.tree_idle_secs`, and that this lets go of the hold and the
/// bytes of every file it kept; and that a file still open then is held until its close, and let
/// go at it. The holds of a file are read as its open returns: the fill of its entry let go of
/// it before the engine answered the open's read (`Engine::wait`). Catches a hold or a
/// reservation that outlives the tree, which would keep the file's entry from the evictor and its
/// bytes from the admission for as long as the process runs.
#[test]
fn a_lazy_tree_lets_go_of_the_holds_and_bytes_of_its_files_when_it_leaves_memory() {
    let (rig, tree) = rig("tfs-lazy-no-leak");
    let _ = rig.core.attach(&tree.root.to_string(), "run-1").unwrap();
    let (c, one) = (format!("cas/l/{}", sha(C)), format!("cas/l/{}", sha(ONE)));
    let c_ino = walk(&rig.core, ROOT, &["a", "b", "c"]);
    let one_ino = found(&rig.core, ROOT, "one.txt").attr.ino;
    assert_eq!(reserved(&rig), 0, "the records read hold nothing");

    let fh = open_cached(&rig.core, c_ino, false).unwrap();
    assert_eq!(&*rig.core.read(fh, 0, 100).unwrap(), C);
    let again = open_cached(&rig.core, c_ino, false).unwrap();
    assert_eq!((holds(&rig, &c), reserved(&rig)), (1, C.len() as u64));
    rig.core.release(fh);
    rig.core.release(again);
    assert_eq!(
        (holds(&rig, &c), reserved(&rig)),
        (1, C.len() as u64),
        "closed, and kept by the tree's session"
    );
    let open = open_cached(&rig.core, one_ino, false).unwrap();
    let both = (C.len() + ONE.len()) as u64;
    assert_eq!((holds(&rig, &one), reserved(&rig)), (1, both));

    assert!(rig.core.detach("run-1").is_some());
    assert_eq!(rig.core.trees_in_memory(), 1, "its lookups are counted");
    assert_eq!(
        (holds(&rig, &c), holds(&rig, &one), reserved(&rig)),
        (1, 1, both)
    );
    rig.clock.advance(TREE_IDLE);
    let _ = rig.core.detach_idle();
    assert_eq!(rig.core.trees_in_memory(), 0);
    assert_eq!(
        (holds(&rig, &c), holds(&rig, &one), reserved(&rig)),
        (0, 1, ONE.len() as u64),
        "the file kept closed let go, the open one held"
    );
    rig.core.release(open);
    assert_eq!((holds(&rig, &one), reserved(&rig)), (0, 0));
}
