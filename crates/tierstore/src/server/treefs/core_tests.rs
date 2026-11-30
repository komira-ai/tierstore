//! The core over the node's cache, in process, and the sample tree attached with no run
//! (`testing::attach_tree`): the namespace, the lookups, listings and opens below a tree's root,
//! the failures an open records, the tree leaving memory when nothing holds it, and that no name
//! of `trees/` is found.

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{Attr, Core, DirItem, Entry, Errno, Kind, Looked, TREE_TTL};
use crate::TreeDigest;
use crate::server::local_cache::Blob;
use crate::server::treefs::attach::Failure;
use crate::server::treefs::ino;
use crate::server::treefs::table::TreeTable;
use crate::server::treefs::testing::{
    Logged, OWNER, Rig, attach_tree, file, logged, open_cached, sample, sha,
};

#[path = "core_pins_tests.rs"]
mod pins;

/// A rig over the sample tree, attached; the tree is number 1.
fn attached(name: &str) -> Rig {
    let rig = Rig::new(name, sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&root), 1);
    rig
}

fn root_ino() -> u64 {
    ino::of(1, 0)
}

fn found(core: &Core, parent: u64, name: &str) -> Entry {
    match core.lookup(parent, name).unwrap() {
        Looked::Found(entry) => entry,
        other => panic!("{name}: {other:?}"),
    }
}

/// The names of a listing from `offset`, with the position after each.
fn listed(core: &Core, dir: u64, offset: u64) -> Vec<(u64, String)> {
    let mut items = Vec::new();
    core.readdir(dir, offset, &mut |next, item: DirItem| {
        items.push((next, item.name));
        true
    })
    .unwrap();
    items
}

fn blob_of(rig: &Rig, content_len: usize) -> String {
    let built = rig.upstream.built.lock().unwrap();
    built
        .blobs
        .iter()
        .find(|(_, bytes)| bytes.len() == content_len)
        .map(|(sha, _)| sha.clone())
        .unwrap()
}

/// The digest of the blob of `content_len` bytes, and where the upstream's pack holds it, if it
/// is packed.
fn blob_at(rig: &Rig, content_len: usize) -> (String, Option<u64>) {
    let sha = blob_of(rig, content_len);
    let at = rig
        .upstream
        .built
        .lock()
        .unwrap()
        .offsets
        .get(&sha)
        .copied();
    (sha, at)
}

/// Puts the blob `sha` of the sample tree in the node's cache, as a fill of it does.
fn fill_blob(rig: &Rig, sha: &str) {
    let (size, at) = {
        let built = rig.upstream.built.lock().unwrap();
        (
            built.blobs[sha].len() as u64,
            built.offsets.get(sha).copied(),
        )
    };
    let from = at.map_or_else(|| format!("cas/l/{sha}"), |_| "packs/one".to_owned());
    let blob = Blob {
        sha256: sha,
        size,
        from: &from,
        offset: at.unwrap_or(0),
    };
    rig.work
        .handle()
        .block_on(rig.node.fill_blob(&blob))
        .unwrap();
}

/// A core of the rig's mount with its own table of tree numbers, whose cache files open with
/// `open`.
fn core_opening(
    rig: &Rig,
    open: impl Fn(&Path) -> io::Result<File> + Send + Sync + 'static,
) -> Arc<Core> {
    let runtime = rig.dir.path().join("run-opening");
    std::fs::create_dir_all(&runtime).unwrap();
    let core = Core::new(
        rig.core.settings().clone(),
        rig.asks(),
        TreeTable::create(&runtime).unwrap(),
    )
    .opening(Box::new(open));
    rig.reads(&core);
    Arc::new(core)
}

/// Asserts the namespace: the root and `trees/` are directories of mode 0711 with no timeout, owned
/// by root, with the links of a directory; only `trees` is in the root; nobody lists either.
#[test]
fn the_namespace_is_two_directories_nobody_lists() {
    let rig = attached("tfs-core-namespace");
    let core = &rig.core;
    let root = core.getattr(ino::ROOT).unwrap();
    let trees = core.getattr(ino::TREES).unwrap();
    for entry in [root, trees] {
        assert_eq!(entry.ttl, Duration::ZERO);
        assert_eq!(
            (
                entry.attr.kind,
                entry.attr.perm,
                entry.attr.uid,
                entry.attr.gid
            ),
            (Kind::Dir, 0o711, 0, 0)
        );
    }
    assert_eq!((root.attr.ino, root.attr.nlink), (ino::ROOT, 3));
    assert_eq!((trees.attr.ino, trees.attr.nlink), (ino::TREES, 2));
    assert_eq!(found(core, ino::ROOT, "trees"), trees);
    for name in ["views", "", "other"] {
        assert_eq!(core.lookup(ino::ROOT, name), Err(Errno::NoEnt), "{name}");
    }
    assert_eq!(core.lookup(3, "x"), Err(Errno::NoEnt));
    assert_eq!(core.getattr(3), Err(Errno::NoEnt));
    assert_eq!(core.getattr(0), Err(Errno::NoEnt));
    for dir in [ino::ROOT, ino::TREES, 3] {
        assert_eq!(core.opendir(dir), Err(Errno::Acces));
        assert_eq!(core.readdir(dir, 0, &mut |_, _| true), Err(Errno::Acces));
    }
}

/// Asserts that no name of `trees/` is found, whatever it is: the digest of a tree that is attached
/// with no run, one of a tree the upstream has (which a lookup used to read and attach), one it has
/// none of, upper-case hex, a name that is not a digest, and an empty name; and that such a lookup
/// asks the upstream for nothing, gives no tree a number and attaches nothing.
#[test]
fn no_name_of_trees_is_found_whatever_the_digest() {
    let mut built = sample();
    let second = built.add_tree(vec![("only", file(b"x"))]);
    let rig = Rig::new("tfs-core-trees", built);
    let first = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&first), 1);
    let core = &rig.core;
    let names = [
        first.clone(),
        first.to_uppercase(),
        second.clone(),
        sha(b"other"),
        "not-a-digest".to_owned(),
        String::new(),
    ];
    for name in names {
        assert_eq!(core.lookup(ino::TREES, &name), Err(Errno::NoEnt), "{name}");
    }
    assert!(rig.upstream.asked("fill").is_empty());
    assert_eq!(core.implicit(), vec![1]);
    let numbered = |digest: &str| core.table.find(&TreeDigest::from_hex(digest).unwrap());
    assert_eq!((numbered(&first), numbered(&second)), (Some(1), None));
}

/// Asserts the attributes below a tree's root: mode 0644, or 0755 for an executable or a
/// directory, 0777 for a link, the size of the contents or of the target, one link for a file, one
/// owner, and the longest timeout; and the inode number is the tree number and the index.
#[test]
fn the_entries_of_a_tree_report_their_modes_sizes_owner_and_timeout() {
    let rig = attached("tfs-core-attrs");
    let core = &rig.core;
    // Depth first in manifest order: root 0, big.bin 1, bin 2 (cc 3, tool 4), empty.h 5,
    // include 6 (a.h 7), lib 8.
    let cases = [
        ("big.bin", 1, Kind::File, 0o644, 300_000, 1),
        ("bin", 2, Kind::Dir, 0o755, 0, 2),
        ("empty.h", 5, Kind::File, 0o644, 0, 1),
        ("include", 6, Kind::Dir, 0o755, 0, 2),
        ("lib", 8, Kind::Symlink, 0o777, 3, 1),
    ];
    for (name, index, kind, perm, size, nlink) in cases {
        let entry = found(core, root_ino(), name);
        let want = Attr {
            ino: ino::of(1, index),
            kind,
            size,
            perm,
            nlink,
            uid: OWNER.0,
            gid: OWNER.1,
        };
        assert_eq!(
            entry,
            Entry {
                attr: want,
                ttl: TREE_TTL
            },
            "{name}"
        );
        assert_eq!(core.getattr(want.ino).unwrap(), entry);
    }
    let cc = found(core, ino::of(1, 2), "cc");
    assert_eq!(
        (cc.attr.ino, cc.attr.perm, cc.attr.size),
        (ino::of(1, 3), 0o755, 3000)
    );
    assert_eq!(found(core, ino::of(1, 2), "tool").attr.perm, 0o644);
    assert_eq!(found(core, ino::of(1, 6), "a.h").attr.size, 6);
}

/// Asserts that a name that is not below a tree is answered as absent with the longest timeout,
/// not as an error; that a file as parent is `ENOTDIR`; and that an inode of a tree or an entry that
/// does not exist is `ENOENT`.
#[test]
fn an_absent_name_is_a_cached_absence_and_a_bad_parent_is_an_error() {
    let rig = attached("tfs-core-absent");
    let core = &rig.core;
    assert_eq!(
        core.lookup(root_ino(), "nothing"),
        Ok(Looked::Absent(TREE_TTL))
    );
    assert_eq!(
        core.lookup(ino::of(1, 2), "nothing"),
        Ok(Looked::Absent(TREE_TTL))
    );
    assert_eq!(core.lookup(ino::of(1, 1), "x"), Err(Errno::NotDir));
    assert_eq!(core.lookup(ino::of(1, 8), "x"), Err(Errno::NotDir));
    assert_eq!(core.lookup(ino::of(1, 99), "x"), Err(Errno::NoEnt));
    assert_eq!(core.lookup(ino::of(9, 0), "x"), Err(Errno::NoEnt));
    assert_eq!(core.getattr(ino::of(1, 99)), Err(Errno::NoEnt));
    assert_eq!(core.getattr(ino::of(9, 0)), Err(Errno::NoEnt));
}

/// Asserts that a link says its target, and that anything else is not a link.
#[test]
fn a_link_says_its_target() {
    let rig = attached("tfs-core-readlink");
    let core = &rig.core;
    assert_eq!(&*core.readlink(ino::of(1, 8)).unwrap(), "bin");
    assert_eq!(core.readlink(ino::of(1, 1)), Err(Errno::Inval));
    assert_eq!(core.readlink(ino::of(1, 2)), Err(Errno::Inval));
    assert_eq!(core.readlink(ino::ROOT), Err(Errno::Inval));
    assert_eq!(core.readlink(ino::of(1, 99)), Err(Errno::NoEnt));
    assert_eq!(core.readlink(ino::of(9, 0)), Err(Errno::NoEnt));
}

/// Asserts a listing: `.` and `..` first, then the children in manifest order, each with the
/// position that follows it; a listing resumes from a position; the `..` of a tree's root is
/// `trees/`, and of a directory its parent; a sink that stops is not asked again; and what is not a
/// directory is not listed.
#[test]
fn a_listing_has_the_dots_then_the_children_and_resumes_from_a_position() {
    let rig = attached("tfs-core-readdir");
    let core = &rig.core;
    let names = |items: Vec<(u64, String)>| items.into_iter().map(|(_, n)| n).collect::<Vec<_>>();
    let all = listed(core, root_ino(), 0);
    assert_eq!(
        names(all.clone()),
        [".", "..", "big.bin", "bin", "empty.h", "include", "lib"]
    );
    assert_eq!(
        all.iter().map(|(next, _)| *next).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7]
    );
    assert_eq!(
        names(listed(core, root_ino(), 4)),
        ["empty.h", "include", "lib"]
    );
    assert!(listed(core, root_ino(), 7).is_empty());
    assert!(listed(core, root_ino(), u64::MAX).is_empty());
    let mut dots = Vec::new();
    core.readdir(ino::of(1, 2), 0, &mut |_, item| {
        dots.push((item.name, item.entry.attr.ino));
        true
    })
    .unwrap();
    assert_eq!(dots[0], (".".to_owned(), ino::of(1, 2)));
    assert_eq!(dots[1], ("..".to_owned(), root_ino()));
    let mut above = 0;
    core.readdir(root_ino(), 1, &mut |_, item| {
        above = item.entry.attr.ino;
        false
    })
    .unwrap();
    assert_eq!(above, ino::TREES);
    let mut asked = 0;
    core.readdir(root_ino(), 0, &mut |_, _| {
        asked += 1;
        asked < 3
    })
    .unwrap();
    assert_eq!(asked, 3);
    assert_eq!(
        core.readdir(ino::of(1, 1), 0, &mut |_, _| true),
        Err(Errno::NotDir)
    );
    assert_eq!(core.opendir(ino::of(1, 8)), Err(Errno::NotDir));
    assert_eq!(core.opendir(ino::of(1, 99)), Err(Errno::NoEnt));
    assert_eq!(core.opendir(root_ino()), Ok(()));
}

/// Asserts an open: the blob is filled through the cache from its source, or from the object
/// `cas/l/<sha256>` where the manifest names none; the file reads back whole and in parts; a read
/// at the end gives fewer bytes and past it none; a file of no bytes opens with no fill; and a
/// release closes the file.
#[test]
fn an_open_fills_the_blob_and_reads_its_bytes() {
    let rig = attached("tfs-core-open");
    let core = &rig.core;
    let built = rig.upstream.built.lock().unwrap().blobs.clone();
    let big = built[&blob_of(&rig, 300_000)].clone();
    let fh = open_cached(core, ino::of(1, 1), false).unwrap();
    let (blob, at) = blob_at(&rig, 300_000);
    assert_eq!(
        rig.upstream.asked("fill").last().unwrap(),
        &format!("fill {blob} 300000 from packs/one @ {}", at.unwrap())
    );
    assert_eq!(core.read(fh, 0, 300_000).unwrap(), big);
    assert_eq!(core.read(fh, 1000, 5).unwrap(), big[1000..1005]);
    assert_eq!(core.read(fh, 299_998, 100).unwrap(), big[299_998..]);
    assert!(core.read(fh, 300_000, 10).unwrap().is_empty());
    assert!(core.read(fh, 400_000, 10).unwrap().is_empty());
    assert!(core.read(fh, 0, 0).unwrap().is_empty());
    let tool = blob_of(&rig, 10);
    let fh2 = open_cached(core, ino::of(1, 4), false).unwrap();
    assert_eq!(
        rig.upstream.asked("fill").last().unwrap(),
        &format!("fill {tool} 10 from cas/l/{tool} @ 0")
    );
    assert_eq!(core.read(fh2, 0, 100).unwrap(), b"tool bytes");
    let fills = rig.upstream.asked("fill").len();
    let empty = open_cached(core, ino::of(1, 5), false).unwrap();
    assert!(core.read(empty, 0, 100).unwrap().is_empty());
    assert_eq!(rig.upstream.asked("fill").len(), fills);
    assert_eq!(core.open_files(), 3);
    for fh in [fh, fh2, empty] {
        core.release(fh);
    }
    assert_eq!(core.open_files(), 0);
    core.release(fh);
    assert_eq!(core.read(fh, 0, 1), Err(Errno::Inval));
}

/// Asserts that a blob already in the cache is not asked for again, by this open or the next, and
/// that it is pinned in the cache for the tree once however many times it is opened (the core asks
/// for the pin once: the cache's pinned bytes are the blob's, and the core's lock of the tree's pins
/// is asked for once), and again for another blob.
#[test]
fn a_blob_in_the_cache_is_not_filled_again_and_is_pinned_once_per_tree() {
    let rig = attached("tfs-core-pin");
    let core = &rig.core;
    let fills = |rig: &Rig| rig.upstream.asked("fill").len();
    assert_eq!(rig.node.pinned_bytes(), 0);
    let first = open_cached(core, ino::of(1, 3), false).unwrap();
    let after_first = fills(&rig);
    let second = open_cached(core, ino::of(1, 3), false).unwrap();
    assert_eq!(fills(&rig), after_first);
    assert_eq!(rig.node.pinned_bytes(), 3000);
    assert_eq!(core.pins.pins_asked(), 1);
    let third = open_cached(core, ino::of(1, 7), false).unwrap();
    assert_eq!(rig.node.pinned_bytes(), 3006);
    assert_eq!(core.pins.pins_asked(), 2);
    for fh in [first, second, third] {
        core.release(fh);
    }
}

/// Asserts the refusals of an open: for writing (`EROFS`), a directory and the namespace
/// (`EISDIR`), a link (`EINVAL`), an entry that is not there (`ENOENT`).
#[test]
fn an_open_is_refused_for_writing_and_for_what_is_not_a_file() {
    let rig = attached("tfs-core-open-refused");
    let core = &rig.core;
    assert_eq!(open_cached(core, ino::of(1, 1), true), Err(Errno::RoFs));
    assert_eq!(open_cached(core, ino::of(1, 2), false), Err(Errno::IsDir));
    assert_eq!(open_cached(core, ino::ROOT, false), Err(Errno::IsDir));
    assert_eq!(open_cached(core, ino::of(1, 8), false), Err(Errno::Inval));
    assert_eq!(open_cached(core, ino::of(1, 99), false), Err(Errno::NoEnt));
    assert_eq!(core.open_files(), 0);
    assert!(rig.upstream.asked("fill").is_empty());
    assert_eq!(rig.node.pinned_bytes(), 0);
}

/// Asserts that a fill that fails fails the open with `EIO`, records the path, the digest and the
/// words of the failure on the attachment of the tree, once for a path however often it is opened,
/// and gives them when the attachment ends, with nothing pinned; that the cache's words are the
/// record (`mismatch` for bytes that are not the digest's, `upstream 404` for a blob the upstream
/// does not have); and that the file opens once the upstream has it again.
#[test]
fn a_failed_fill_fails_the_open_and_is_recorded_on_the_attachment_of_the_tree() {
    let rig = attached("tfs-core-fail");
    let core = &rig.core;
    let cc = blob_of(&rig, 3000);
    let a = blob_of(&rig, 6);
    let _ = rig
        .upstream
        .failing
        .lock()
        .unwrap()
        .insert(cc.clone(), "mismatch".to_owned());
    let _ = rig
        .upstream
        .failing
        .lock()
        .unwrap()
        .insert(a.clone(), "upstream 404".to_owned());
    assert_eq!(open_cached(core, ino::of(1, 3), false), Err(Errno::Io));
    assert_eq!(open_cached(core, ino::of(1, 3), false), Err(Errno::Io));
    assert_eq!(open_cached(core, ino::of(1, 7), false), Err(Errno::Io));
    assert_eq!(core.open_files(), 0);
    assert_eq!(rig.node.pinned_bytes(), 0);
    let want = vec![
        Failure {
            path: "/bin/cc".into(),
            digest: cc.clone(),
            reason: "mismatch".into(),
        },
        Failure {
            path: "/include/a.h".into(),
            digest: a,
            reason: "upstream 404".into(),
        },
    ];
    rig.upstream.failing.lock().unwrap().clear();
    assert!(open_cached(core, ino::of(1, 3), false).is_ok());
    assert_eq!(core.detach_tree(1), want);
    assert!(core.detach_tree(1).is_empty());
}

/// Asserts that a fill the cache answered `ok` that left no file the core can open is a failure of
/// the open whose reason is `io: ` and what the system says of a file that is not there, recorded
/// on the tree like any other.
#[test]
fn a_fill_that_leaves_no_file_to_open_is_an_io_failure() {
    let rig = Rig::new("tfs-core-nofile", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let core = core_opening(&rig, |_| Err(io::Error::from_raw_os_error(2)));
    assert_eq!(attach_tree(&core, &root), 1);
    let tool = blob_of(&rig, 10);
    assert_eq!(open_cached(&core, ino::of(1, 4), false), Err(Errno::Io));
    assert_eq!(core.open_files(), 0);
    let failures = core.detach_tree(1);
    assert_eq!(
        failures,
        [Failure {
            path: "/bin/tool".into(),
            digest: tool,
            reason: "io: No such file or directory (os error 2)".into(),
        }]
    );
}

/// Asserts that an open file keeps being served after the cache file is removed (evicted), and
/// that a later open fills it again.
#[test]
fn an_evicted_blob_that_is_open_is_still_read_and_filled_again_on_the_next_open() {
    let rig = attached("tfs-core-evicted");
    let core = &rig.core;
    let cc = blob_of(&rig, 3000);
    let fh = open_cached(core, ino::of(1, 3), false).unwrap();
    let path = crate::server::local_cache::blob_path(&rig.cache, &cc);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(core.read(fh, 0, 3000).unwrap().len(), 3000);
    let fills = rig.upstream.asked("fill").len();
    let again = open_cached(core, ino::of(1, 3), false).unwrap();
    assert_eq!(rig.upstream.asked("fill").len(), fills + 1);
    assert!(path.exists());
    core.release(fh);
    core.release(again);
}

/// Asserts that a read that fails (the handle is a directory's file descriptor) is `EIO`.
#[test]
fn a_read_that_the_system_fails_is_an_io_error() {
    let rig = attached("tfs-core-readfail");
    let core = &rig.core;
    let handle = open_cached(core, ino::of(1, 3), false).unwrap();
    // Replace the open file with a directory: reading it fails.
    let directory = std::fs::File::open(&rig.cache).unwrap();
    core.handles.insert(
        handle,
        std::sync::Arc::new(super::Handle::Cached {
            bytes: super::FileBytes::whole(directory.into(), 10),
            ino: ino::of(1, 3),
        }),
    );
    assert_eq!(core.read(handle, 0, 10), Err(Errno::Io));
}

/// Asserts that `tell_live` names the trees attached now, once each, and none when there are none:
/// what the cache pins for the mount under any other tree is taken away (a blob the cache holds,
/// pinned under a tree nothing attaches, is let go), and what the attached tree pins stays; with
/// nothing attached, every pin of the mount goes.
#[test]
fn tell_live_names_the_trees_attached_now() {
    let rig = attached("tfs-core-live");
    let core = &rig.core;
    let a = blob_of(&rig, 6);
    fill_blob(&rig, &a);
    let stale = "cd".repeat(32);
    let open = open_cached(core, ino::of(1, 3), false).unwrap();
    assert_eq!(
        rig.node
            .pin("mount-1", &stale, std::slice::from_ref(&a))
            .unwrap()
            .pinned,
        1
    );
    assert_eq!(rig.node.pinned_bytes(), 3006);
    core.tell_live().unwrap();
    assert_eq!(rig.node.pinned_bytes(), 3000);
    core.release(open);
    let _ = core.detach_tree(1);
    assert_eq!(rig.node.pinned_bytes(), 0);
    assert_eq!(rig.node.pin("mount-1", &stale, &[a]).unwrap().pinned, 1);
    assert_eq!(rig.node.pinned_bytes(), 6);
    core.tell_live().unwrap();
    assert_eq!(rig.node.pinned_bytes(), 0);
}

/// Asserts that a tree that is not idle stays in memory while the kernel holds an inode of it,
/// however its attachment went, leaves memory at the last forget, and is read again, with the same
/// inode numbers, when a request names one of its inodes; that the forget of a lookup this process did not count (the
/// one that request stands for) keeps the tree, uncounted (`core/memory.rs`); and that a forget
/// of a tree not in memory, or of the namespace, changes nothing.
#[test]
fn a_tree_leaves_memory_when_unattached_and_forgotten_and_comes_back_on_a_request() {
    let rig = attached("tfs-core-memory");
    let core = &rig.core;
    let bin = found(core, root_ino(), "bin");
    assert_eq!(core.trees_in_memory(), 1);
    assert!(core.detach_tree(1).is_empty());
    assert_eq!(core.trees_in_memory(), 1);
    core.forget(bin.attr.ino, 1);
    assert_eq!(core.trees_in_memory(), 1);
    core.forget(root_ino(), 1);
    assert_eq!(core.trees_in_memory(), 0);
    // The kernel still has inodes of it: any request reads the tree again.
    let again = core.getattr(bin.attr.ino).unwrap();
    assert_eq!(again, bin);
    assert_eq!(core.trees_in_memory(), 1);
    // That lookup was not counted by the tree read again: its forget leaves the tree uncounted.
    core.forget(bin.attr.ino, 1);
    assert_eq!(core.trees_in_memory(), 1);
    core.forget(ino::of(9, 0), 1);
    core.forget(ino::ROOT, 1);
    assert_eq!(core.trees_in_memory(), 1);
}

/// Asserts that a tree attached is never dropped by a forget, and that counting the entries of a
/// listing (`READDIRPLUS`) is a lookup each.
#[test]
fn an_attached_tree_is_kept_and_a_counted_listing_entry_is_a_lookup() {
    let rig = attached("tfs-core-count");
    let core = &rig.core;
    core.count(root_ino());
    core.forget(root_ino(), 1);
    assert_eq!(core.trees_in_memory(), 1);
    core.count(ino::of(1, 2));
    core.count(ino::of(1, 3));
    assert!(core.detach_tree(1).is_empty());
    assert_eq!(core.trees_in_memory(), 1);
    core.forget(ino::of(1, 2), 1);
    assert_eq!(core.trees_in_memory(), 1);
    core.forget(ino::of(1, 3), 1);
    assert_eq!(core.trees_in_memory(), 0);
    core.count(ino::of(9, 0));
}

/// Asserts that a tree that is gone when it is read again is `ENOENT`, a tree number the table
/// does not know is `ENOENT`, and a table that cannot be read is `EIO`, said once at warn with the
/// tree number and what the table says.
#[test]
fn a_tree_that_is_gone_is_no_entry_and_a_table_that_cannot_be_read_is_an_io_error() {
    let rig = attached("tfs-core-reread");
    let core = &rig.core;
    assert!(core.detach_tree(1).is_empty());
    core.forget(root_ino(), 1);
    assert_eq!(core.trees_in_memory(), 0);
    // The tree is gone from where it is read.
    rig.upstream.built.lock().unwrap().manifests.clear();
    assert_eq!(core.getattr(root_ino()), Err(Errno::NoEnt));
    assert_eq!(core.getattr(ino::of(5, 0)), Err(Errno::NoEnt));
    // A table that cannot be read.
    let table = std::fs::OpenOptions::new()
        .write(true)
        .open(rig.runtime.join("trees"))
        .unwrap();
    table.set_len(16).unwrap();
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    assert_eq!(core.getattr(root_ino()), Err(Errno::Io));
    drop(guard);
    let text = log.text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert_eq!(
        lines[0],
        "tierstore fs: cannot read the tree number 1 from the table: the table of tree numbers: \
         failed to fill whole buffer",
        "{text}"
    );
}

/// Asserts the path of an entry in its tree: the root is `/`, a deep entry is its names from the
/// root.
#[test]
fn the_path_of_an_entry_is_its_names_from_the_root() {
    let rig = attached("tfs-core-path");
    let loaded = rig.core.tree(1).unwrap();
    assert_eq!(super::blob::path_of(&loaded.tree, 0), "/");
    assert_eq!(super::blob::path_of(&loaded.tree, 3), "/bin/cc");
    assert_eq!(super::blob::path_of(&loaded.tree, 7), "/include/a.h");
}

/// Asserts that a blob pinned for a tree is pinned again when the tree is attached again after its
/// detach (which unpinned it in the cache), even though the tree stayed in memory because the
/// kernel held an inode of it. Catches a pinned set that outlives the unpin.
#[test]
fn a_tree_attached_again_pins_the_blobs_it_opens_again() {
    let rig = attached("tfs-core-repin");
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let first = open_cached(core, ino::of(1, 3), false).unwrap();
    assert_eq!(rig.node.pinned_bytes(), 3000);
    assert!(core.detach_tree(1).is_empty());
    assert_eq!(core.trees_in_memory(), 1);
    assert_eq!(rig.node.pinned_bytes(), 0);
    assert_eq!(rig.attach(&root), 1);
    let second = open_cached(core, ino::of(1, 3), false).unwrap();
    assert_eq!(rig.node.pinned_bytes(), 3000);
    assert_eq!(core.pins.pins_asked(), 2);
    core.release(first);
    core.release(second);
}

/// Asserts that a pin the cache refuses is not recorded as done: a core whose mount id is the one
/// the cache reserves (`hold`, which no mount may name) has every pin refused, the opens
/// still succeed, and each open of the blob asks again, where one the cache accepts is asked once
/// (`a_blob_in_the_cache_is_not_filled_again_and_is_pinned_once_per_tree`).
#[test]
fn a_refused_pin_is_asked_again_by_the_next_open() {
    let rig = Rig::new("tfs-core-pin-refused", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let runtime = rig.dir.path().join("run-refused");
    std::fs::create_dir_all(&runtime).unwrap();
    let mut settings = rig.core.settings().clone();
    settings.mount_id = "hold".to_owned();
    let core = Core::new(settings, rig.asks(), TreeTable::create(&runtime).unwrap());
    rig.reads(&core);
    let core = Arc::new(core);
    assert_eq!(attach_tree(&core, &root), 1);
    let first = open_cached(&core, ino::of(1, 3), false).unwrap();
    let second = open_cached(&core, ino::of(1, 3), false).unwrap();
    let third = open_cached(&core, ino::of(1, 3), false).unwrap();
    assert_eq!(core.pins.pins_asked(), 3);
    assert_eq!(rig.node.pinned_bytes(), 0);
    for fh in [first, second, third] {
        core.release(fh);
    }
}
