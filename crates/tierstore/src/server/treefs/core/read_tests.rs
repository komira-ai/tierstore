//! The requests by inode of a frontend with no open, and the core that does not count lookups.

use super::super::Looked;
use super::{Core, Errno};
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Rig, sample};

/// A rig over the sample tree attached, whose core counts lookups as FUSE's does.
fn attached(name: &str) -> Rig {
    attach(Rig::new(name, sample()))
}

/// A rig over the sample tree attached, whose core does not count lookups.
fn attached_uncounted(name: &str) -> Rig {
    attach(Rig::uncounted(name, sample()))
}

fn attach(rig: Rig) -> Rig {
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.attach(&root);
    rig
}

fn bin_of(core: &Core) -> u64 {
    match core.lookup(ino::of(1, 0), "bin").unwrap() {
        Looked::Found(entry) => entry.attr.ino,
        other => panic!("{other:?}"),
    }
}

/// Asserts that a core that does not count lookups drops a tree at its detach however many lookups
/// were made, and reads it again, with the same inode numbers, when a request names it.
#[test]
fn no_forget_core_drops_a_tree_at_its_detach_with_lookups_outstanding() {
    let rig = attached_uncounted("tfs-read-nofgt-drop");
    let core = &rig.core;
    let bin = bin_of(core);
    core.count(bin);
    assert_eq!(core.trees_in_memory(), 1);
    core.detach_tree(1);
    assert_eq!(core.trees_in_memory(), 0);
    assert_eq!(core.getattr(bin).unwrap().attr.ino, bin);
    assert_eq!(core.trees_in_memory(), 1);
}

/// Asserts that lookups, a counted listing entry and a forget of a core that does not count change
/// nothing about what stays in memory: an attached tree stays, and a forget does not drop it.
#[test]
fn no_forget_core_does_not_count_lookups() {
    let rig = attached_uncounted("tfs-read-nofgt-count");
    let core = &rig.core;
    let bin = bin_of(core);
    core.count(bin);
    core.forget(bin, 1);
    assert_eq!(core.trees_in_memory(), 1);
    core.detach_tree(1);
    // A forget after the detach finds nothing counted and nothing in memory.
    core.forget(bin, 1);
    assert_eq!(core.trees_in_memory(), 0);
}

/// Asserts that a core that counts lookups, as FUSE's does, keeps a detached tree that is not idle
/// in memory until the last lookup is forgotten.
#[test]
fn forget_core_keeps_a_tree_until_forgotten_after_detach_unchanged() {
    let rig = attached("tfs-read-forget");
    let core = &rig.core;
    // The kernel's lookup of the tree's root, and of `bin`.
    core.count(ino::of(1, 0));
    let bin = bin_of(core);
    core.detach_tree(1);
    assert_eq!(core.trees_in_memory(), 1);
    core.forget(bin, 1);
    assert_eq!(core.trees_in_memory(), 1);
    core.forget(ino::of(1, 0), 1);
    assert_eq!(core.trees_in_memory(), 0);
}

/// Asserts the parent of an inode: the directory above an entry, `trees/` for the root of a tree,
/// the mount's root for `trees/` and for itself, and the refusals for an inode that is none.
#[test]
fn parent_is_the_directory_above() {
    let rig = attached_uncounted("tfs-parent");
    let core = &rig.core;
    assert_eq!(core.parent(ino::of(1, 4)).unwrap(), ino::of(1, 2));
    assert_eq!(core.parent(ino::of(1, 2)).unwrap(), ino::of(1, 0));
    assert_eq!(core.parent(ino::of(1, 0)).unwrap(), ino::TREES);
    assert_eq!(core.parent(ino::TREES).unwrap(), ino::ROOT);
    assert_eq!(core.parent(ino::ROOT).unwrap(), ino::ROOT);
    assert_eq!(core.parent(3).unwrap_err(), Errno::NoEnt);
    assert_eq!(core.parent(ino::of(1, 99)).unwrap_err(), Errno::NoEnt);
    assert_eq!(core.parent(ino::of(9, 0)).unwrap_err(), Errno::NoEnt);
}

/// Asserts a listing from the last inode seen: all entries after 0, in order and without `.` and
/// `..`; those above an inode that is or is not an entry; the end when the sink says stop; and
/// the refusals for the namespace, a file and a tree that is not there.
#[test]
fn readdir_after_lists_the_entries_above_an_inode() {
    let rig = attached_uncounted("tfs-readdir-after");
    let core = &rig.core;
    let list = |dir: u64, after: u64, most: usize| {
        let mut names = Vec::new();
        core.readdir_after(dir, after, &mut |item| {
            names.push(item.name);
            names.len() < most
        })
        .map(|()| names)
    };
    let root = ino::of(1, 0);
    assert_eq!(
        list(root, 0, 99).unwrap(),
        ["big.bin", "bin", "empty.h", "include", "lib"]
    );
    assert_eq!(
        list(root, ino::of(1, 2), 99).unwrap(),
        ["empty.h", "include", "lib"]
    );
    assert_eq!(
        list(root, ino::of(1, 3), 99).unwrap(),
        ["empty.h", "include", "lib"]
    );
    assert!(list(root, ino::of(1, 8), 99).unwrap().is_empty());
    assert_eq!(list(root, 0, 2).unwrap(), ["big.bin", "bin"]);
    assert_eq!(list(ino::of(1, 2), 0, 99).unwrap(), ["cc", "tool"]);
    assert_eq!(list(ino::ROOT, 0, 9), Err(Errno::Acces));
    assert_eq!(list(ino::of(1, 1), 0, 9), Err(Errno::NotDir));
    assert_eq!(list(ino::of(9, 0), 0, 9), Err(Errno::NoEnt));
}
